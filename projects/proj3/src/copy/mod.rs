use std::{
    fs::{self, File},
    io::{self, BufReader},
    iter::Peekable,
    path::{Path, PathBuf},
};

use isbd_dbms::format::{
    footer::max_pages_per_column, serialize_to_file, Batch, ColumnBatch, Int64ColumnBatch,
    VarcharColumnBatch, PAGE_SIZE,
};

use crate::{
    catalog::{import_file_name, Column, LogicalColumnType, TableSnapshot},
    log_remove_error,
};

mod csv_reader;

use self::csv_reader::{CsvReader, CsvRecord};

// This soft target bounds buffered CSV values; one indivisible record may exceed it.
const TARGET_BATCH_BYTES: usize = 4 * 1024 * 1024;

pub(crate) struct CopyPlan {
    table: TableSnapshot,
    source: PathBuf,
    has_header: bool,
    allow_trailing_fields: bool,
    field_index_by_column: Vec<usize>,
}

impl CopyPlan {
    /// Validates the CSV mapping and rejects unsupported column types before query registration.
    pub fn new(
        table: TableSnapshot,
        source: PathBuf,
        has_header: bool,
        destination_columns: Option<&[String]>,
    ) -> Result<Self, String> {
        let schema = table.schema();
        let columns = &schema.columns;
        if let Some(column) = columns
            .iter()
            .find(|column| matches!(column.column_type, LogicalColumnType::Boolean))
        {
            return Err(format!(
                "COPY does not support BOOLEAN column {:?}",
                column.name
            ));
        }
        let allow_trailing_fields = destination_columns.is_some();
        let field_index_by_column = if let Some(mapping) = destination_columns {
            let column_indices = schema.column_indices();
            let mut field_index_by_column = vec![None; columns.len()];
            for (field_index, name) in mapping.iter().enumerate() {
                let &column_index = column_indices
                    .get(name.as_str())
                    .ok_or_else(|| format!("Unknown destination column {name:?}"))?;
                if field_index_by_column[column_index]
                    .replace(field_index)
                    .is_some()
                {
                    return Err(format!("Duplicate destination column {name:?}"));
                }
            }
            columns
                .iter()
                .zip(field_index_by_column)
                .map(|(column, index)| {
                    index.ok_or_else(|| {
                        format!(
                            "destinationColumns must name each table column once, missing {:?}",
                            column.name
                        )
                    })
                })
                .collect::<Result<_, _>>()?
        } else {
            (0..columns.len()).collect()
        };
        Ok(Self {
            table,
            source,
            has_header,
            allow_trailing_fields,
            field_index_by_column,
        })
    }

    /// Writes and syncs staged ISBD files; the caller publishes them with the catalog.
    pub fn execute(&self, query_id: &str) -> Result<StagedImport, String> {
        let mut import = StagedImport {
            table: self.table.clone(),
            files: Vec::new(),
            retain_files: false,
        };
        let file = open_csv_source(&self.source)
            .map_err(|err| format!("Opening CSV {:?}: {err}", self.source))?;
        let mut reader = CsvReader::new(
            BufReader::new(file),
            self.field_index_by_column.len(),
            self.has_header,
            self.allow_trailing_fields,
        );
        let columns = &self.table.schema().columns;
        let mut records = std::iter::from_fn(|| reader.read_record().transpose()).peekable();
        let batches = std::iter::from_fn(|| {
            next_batch(&mut records, columns, &self.field_index_by_column).transpose()
        });
        let max_batches = max_pages_per_column(columns.iter().map(|column| column.name.as_str()));
        import.write_batches(query_id, batches, max_batches)?;
        Ok(import)
    }
}

fn open_csv_source(path: &Path) -> io::Result<File> {
    let not_regular = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "CSV source is not a regular file",
        )
    };
    if !path.metadata()?.is_file() {
        return Err(not_regular());
    }

    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        // Avoid waiting on a FIFO if the path is replaced after the metadata check.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

fn next_batch(
    records: &mut Peekable<impl Iterator<Item = Result<CsvRecord, String>>>,
    columns: &[Column],
    field_index_by_column: &[usize],
) -> Result<Option<Batch>, String> {
    if records.peek().is_none() {
        return Ok(None);
    }
    let mut buffers: Vec<_> = columns
        .iter()
        .map(|column| -> Result<_, String> {
            let name = column.name.clone();
            Ok(match column.column_type {
                LogicalColumnType::Int64 => ColumnBatch::Int64(Int64ColumnBatch {
                    name,
                    values: Vec::new(),
                }),
                LogicalColumnType::Boolean => {
                    return Err("COPY does not support BOOLEAN columns".into());
                }
                LogicalColumnType::Varchar => ColumnBatch::Varchar(VarcharColumnBatch {
                    name,
                    values: Default::default(),
                }),
            })
        })
        .collect::<Result<_, _>>()?;
    let mut num_rows = 0;
    let mut bytes = 0;
    while num_rows < PAGE_SIZE {
        let Some(next) = records.peek() else {
            break;
        };
        let batch_bytes = bytes + next.as_ref().map_or(0, CsvRecord::estimated_size);
        // Admit a large record into an empty batch and keep it in its own page.
        if num_rows > 0 && batch_bytes > TARGET_BATCH_BYTES {
            break;
        }
        let row = records.next().expect("peeked CSV record")?;
        for (column, &field_index) in buffers.iter_mut().zip(field_index_by_column) {
            push_csv_value(column, &row.fields[field_index]).map_err(|expected| {
                format!(
                    "CSV record {}, column {:?}: expected {expected}",
                    row.number,
                    column.name()
                )
            })?;
        }
        num_rows += 1;
        bytes = batch_bytes;
        if bytes >= TARGET_BATCH_BYTES {
            break;
        }
    }
    Ok(Some(Batch {
        columns: buffers,
        num_rows,
    }))
}

fn push_csv_value(column: &mut ColumnBatch, value: &str) -> Result<(), &'static str> {
    match column {
        ColumnBatch::Int64(column) => column.values.push(value.parse().map_err(|_| "INT64")?),
        ColumnBatch::Boolean(_) => return Err("COPY does not support BOOLEAN"),
        ColumnBatch::Varchar(column) => column.values.push(value),
    }
    Ok(())
}

pub(crate) struct StagedImport {
    table: TableSnapshot,
    files: Vec<String>,
    retain_files: bool,
}

impl StagedImport {
    /// Splits batches across footer-safe files and syncs them before catalog publication.
    fn write_batches(
        &mut self,
        query_id: &str,
        batches: impl Iterator<Item = Result<Batch, String>>,
        max_batches: usize,
    ) -> Result<(), String> {
        let mut batches = batches.peekable();
        let Some(first) = batches.peek() else {
            return Ok(());
        };
        first.as_ref().map_err(Clone::clone)?;
        if max_batches == 0 {
            return Err("Table schema and one page per column exceed the ISBD footer limit".into());
        }
        let directory = self.table.path();
        fs::create_dir_all(directory).map_err(|err| format!("Creating table directory: {err}"))?;
        while batches.peek().is_some() {
            let name = import_file_name(query_id, self.files.len());
            let path = directory.join(&name);
            File::create_new(&path)
                .map_err(|err| format!("Creating COPY output file {path:?}: {err}"))?;
            self.files.push(name);
            serialize_to_file(batches.by_ref().take(max_batches), &path)?;
            File::open(&path)
                .and_then(|file| file.sync_all())
                .map_err(|err| format!("Syncing imported file {path:?}: {err}"))?;
        }
        File::open(directory)
            .and_then(|dir| dir.sync_all())
            .and_then(|()| File::open(directory.join(".."))?.sync_all())
            .map_err(|err| format!("Syncing table directory: {err}"))
    }

    pub fn file_names(&self) -> &[String] {
        &self.files
    }

    pub fn retain_files(&mut self) {
        self.retain_files = true;
    }
}

impl Drop for StagedImport {
    fn drop(&mut self) {
        if !self.retain_files {
            for name in &self.files {
                let path = self.table.path().join(name);
                log_remove_error(fs::remove_file(&path), &path);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/copy.rs"]
mod tests;
