use isbd_dbms::format::{
    Batch, BatchIterator, BooleanColumnBatch, ColumnBatch, ColumnType, Int64ColumnBatch,
    VarcharColumnBatch,
};
use isbd_dbms::metrics;

use std::path::Path;

fn main() -> Result<(), String> {
    let file_path = std::env::args_os()
        .nth(1)
        .ok_or("Usage: isbd-viewer <file_path>")?;
    let file_path = Path::new(&file_path);
    println!("Loading file: {}", file_path.display());

    let mut batch_iter = BatchIterator::new(file_path)?;
    let first_batch = batch_iter.next().unwrap_or_else(|| {
        let columns = batch_iter
            .columns()
            .iter()
            .map(|column| {
                let name = column.name.clone();
                match column.column_type {
                    ColumnType::Int64 => ColumnBatch::Int64(Int64ColumnBatch {
                        name,
                        values: Vec::new(),
                    }),
                    ColumnType::Boolean => ColumnBatch::Boolean(BooleanColumnBatch {
                        name,
                        values: Vec::new(),
                    }),
                    ColumnType::Varchar => ColumnBatch::Varchar(VarcharColumnBatch {
                        name,
                        values: Default::default(),
                    }),
                }
            })
            .collect();
        Ok(Batch {
            columns,
            num_rows: 0,
        })
    });

    let (int64_metrics, boolean_metrics, varchar_metrics) =
        metrics::calculate_metrics_stream(std::iter::once(first_batch).chain(batch_iter))?;

    println!("\n--- INT64 Metrics ---");
    for m in &int64_metrics {
        println!("Column '{}': average = {:.4}", m.name, m.average);
    }

    println!("\n--- BOOLEAN Metrics ---");
    for m in &boolean_metrics {
        println!("Column '{}': binary entropy = {:.4}", m.name, m.entropy);
    }

    println!("\n--- VARCHAR Metrics ---");
    for m in &varchar_metrics {
        println!(
            "Column '{}': ASCII character count = {}",
            m.name, m.char_count
        );
    }
    Ok(())
}
