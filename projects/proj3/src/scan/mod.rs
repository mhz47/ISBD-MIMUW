use std::path::Path;

use isbd_dbms::format::{Batch, BatchIterator, ColumnType};

use crate::catalog::{Column, LogicalColumnType, TableSnapshot};

/// Lazily scans table files and stops after the first incompatible or corrupt page.
pub(crate) fn scan_table<'a>(
    table: &'a TableSnapshot,
) -> impl Iterator<Item = Result<(Batch, usize), String>> + 'a {
    let columns = &table.schema().columns;
    let mut files = table.files().iter();
    let mut batches = None;
    let mut failed = false;

    std::iter::from_fn(move || {
        if failed {
            return None;
        }
        let batch = loop {
            if let Some(batch) = batches.as_mut().and_then(Iterator::next) {
                break batch;
            }
            let path = table.path().join(files.next()?);
            match open_table_file(&path, columns) {
                Ok(reader) => batches = Some(reader),
                Err(err) => break Err(err),
            }
        };
        failed = batch.is_err();
        Some(batch.map(|batch| {
            let row_count = batch.num_rows;
            (batch, row_count)
        }))
    })
}

fn open_table_file(path: &Path, columns: &[Column]) -> Result<BatchIterator, String> {
    let reader = BatchIterator::new(path)?;
    let stored_columns = reader.columns();
    if stored_columns.len() != columns.len() {
        return Err("ISBD file has a different number of columns than the table".into());
    }
    for (index, (stored, column)) in stored_columns.iter().zip(columns).enumerate() {
        if stored.name != column.name {
            return Err(format!(
                "ISBD column {} is named {:?}, expected {:?}",
                index + 1,
                stored.name,
                column.name
            ));
        }
        let expected_type = match column.column_type {
            LogicalColumnType::Int64 => ColumnType::Int64,
            LogicalColumnType::Boolean => ColumnType::Boolean,
            LogicalColumnType::Varchar => ColumnType::Varchar,
        };
        if stored.column_type != expected_type {
            return Err(format!(
                "ISBD column {:?} has type {:?}, expected {expected_type:?}",
                stored.name, stored.column_type
            ));
        }
    }
    Ok(reader)
}
