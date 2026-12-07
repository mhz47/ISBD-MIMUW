use std::{
    fs::{self, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

use isbd_dbms::format::{Batch, ColumnBatch};
use serde::Serialize;

use crate::{is_id, log_remove_error};

mod stream;

const FILE_SUFFIX: &str = ".ndjson";

pub(crate) fn result_path(directory: &Path, query_id: &str) -> PathBuf {
    directory.join(format!("{query_id}{FILE_SUFFIX}"))
}

pub(crate) fn is_result_file_name(name: &str) -> bool {
    name.strip_suffix(FILE_SUFFIX).is_some_and(is_id)
}

pub struct ResultFile {
    path: PathBuf,
    batches: Vec<StoredBatch>,
}

struct StoredBatch {
    row_count: usize,
    columns: Vec<StoredColumn>,
}

struct StoredColumn {
    offset: u64,
    length: u64,
}

impl ResultFile {
    /// Writes column-contiguous JSON values so row-limited reads can stream prefixes from disk.
    pub(crate) fn write(
        batches: impl Iterator<Item = Result<(Batch, usize), String>>,
        path: PathBuf,
    ) -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| format!("Creating query result: {err}"))?;
        let mut result = Self {
            path,
            batches: Vec::new(),
        };
        let mut output = CountingWriter {
            inner: BufWriter::new(file),
            position: 0,
        };
        for batch in batches {
            let (batch, row_count) = batch?;
            if row_count > 0 {
                let stored = StoredBatch::write(&mut output, &batch, row_count)?;
                result.batches.push(stored);
            }
        }
        output.flush().map_err(|err| err.to_string())?;
        Ok(result)
    }
}

impl Drop for ResultFile {
    fn drop(&mut self) {
        log_remove_error(fs::remove_file(&self.path), &self.path);
    }
}

struct CountingWriter<W> {
    inner: W,
    position: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.position += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_values<T: Serialize>(
    output: &mut impl Write,
    values: impl IntoIterator<Item = T>,
) -> io::Result<()> {
    for value in values {
        serde_json::to_writer(&mut *output, &value)?;
        output.write_all(b"\n")?;
    }
    Ok(())
}

impl StoredBatch {
    fn write(
        output: &mut CountingWriter<impl Write>,
        batch: &Batch,
        row_count: usize,
    ) -> Result<Self, String> {
        // Each column occupies a contiguous range with one JSON value per line.
        let mut columns = Vec::with_capacity(batch.columns.len());
        for column in &batch.columns {
            let offset = output.position;
            match column {
                ColumnBatch::Int64(col) => write_values(output, &col.values[..row_count]),
                ColumnBatch::Boolean(col) => write_values(output, &col.values[..row_count]),
                ColumnBatch::Varchar(col) => {
                    write_values(output, col.values.iter().take(row_count))
                }
            }
            .map_err(|err| err.to_string())?;
            let length = output.position - offset;
            columns.push(StoredColumn { offset, length });
        }
        Ok(Self { row_count, columns })
    }
}
