use crate::format::{Batch, ColumnBatch, VarcharValues};

#[derive(Debug)]
pub struct Int64Metrics {
    pub name: String,
    pub average: f64,
}

#[derive(Debug)]
pub struct BooleanMetrics {
    pub name: String,
    pub entropy: f64,
}

#[derive(Debug)]
pub struct VarcharMetrics {
    pub name: String,
    pub char_count: usize,
}

/// Calculate the average of INT64 values.
pub fn calculate_int64_average(values: &[i64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let sum: i128 = values.iter().map(|&v| v as i128).sum();
    sum as f64 / values.len() as f64
}

/// Count the total number of ASCII characters in a VARCHAR column.
pub fn calculate_varchar_char_count(values: &VarcharValues) -> usize {
    values.as_bytes().iter().filter(|byte| byte.is_ascii()).count()
}

/// Calculate binary entropy:
/// H(p) = -p*log2(p) - (1-p)*log2(1-p)
/// where p = true_count / total_count.
pub fn calculate_entropy_from_counts(true_count: usize, total_count: usize) -> f64 {
    if total_count == 0 {
        return 0.0;
    }
    let p = true_count as f64 / total_count as f64;
    if p == 0.0 || p == 1.0 {
        return 0.0;
    }
    -p * p.log2() - (1.0 - p) * (1.0 - p).log2()
}

/// Calculate metrics by streaming over batches.
/// All batches must have the same column names and types in the same order.
pub fn calculate_metrics_stream<I>(batch_iter: I) -> Result<(Vec<Int64Metrics>, Vec<BooleanMetrics>, Vec<VarcharMetrics>), String>
where
    I: Iterator<Item = Result<Batch, String>>,
{
    let mut int64_columns = Vec::new();
    let mut boolean_columns = Vec::new();
    let mut varchar_columns = Vec::new();
    let mut schema = None;

    for (batch_idx, batch_result) in batch_iter.enumerate() {
        let batch = batch_result?;
        let schema = schema.get_or_insert_with(|| {
            batch
                .columns
                .iter()
                .map(|col| (col.name().to_owned(), col.column_type()))
                .collect::<Vec<_>>()
        });
        if batch.columns.len() != schema.len() {
            return Err(format!(
                "Batch {batch_idx} has {} columns, expected {}",
                batch.columns.len(),
                schema.len(),
            ));
        }

        for (col_idx, (col, (name, column_type))) in
            batch.columns.iter().zip(schema.iter()).enumerate()
        {
            let actual_type = col.column_type();
            if col.name() != name || actual_type != *column_type {
                return Err(format!(
                    "Batch {batch_idx} column {col_idx} has name {:?} and type {actual_type:?}, expected {name:?} and {column_type:?}",
                    col.name()
                ));
            }
            match col {
                ColumnBatch::Int64(c) => {
                    let (_, sum, count) = get_or_insert_column(&mut int64_columns, col_idx, || {
                        (c.name.clone(), 0i128, 0usize)
                    });
                    *sum += c.values.iter().map(|&v| v as i128).sum::<i128>();
                    *count += c.values.len();
                }
                ColumnBatch::Boolean(c) => {
                    let (_, true_count, total_count) =
                        get_or_insert_column(&mut boolean_columns, col_idx, || {
                            (c.name.clone(), 0usize, 0usize)
                        });
                    *true_count += c.values.iter().filter(|&&v| v).count();
                    *total_count += c.values.len();
                }
                ColumnBatch::Varchar(c) => {
                    let (_, char_count) =
                        get_or_insert_column(&mut varchar_columns, col_idx, || {
                            (c.name.clone(), 0usize)
                        });
                    *char_count += calculate_varchar_char_count(&c.values);
                }
            }
        }
    }

    fn get_or_insert_column<T>(columns: &mut Vec<Option<T>>, col_idx: usize, init: impl FnOnce() -> T) -> &mut T {
        if col_idx >= columns.len() {
            columns.resize_with(col_idx + 1, || None);
        }
        columns[col_idx].get_or_insert_with(init)
    }

    let int64_metrics = int64_columns
        .into_iter()
        .flatten()
        .map(|(name, sum, count)| {
            let average = if count == 0 {
                0.0
            } else {
                sum as f64 / count as f64
            };
            Int64Metrics { name, average }
        })
        .collect();

    let boolean_metrics = boolean_columns
        .into_iter()
        .flatten()
        .map(|(name, true_count, total_count)| {
            let entropy = calculate_entropy_from_counts(true_count, total_count);
            BooleanMetrics { name, entropy }
        })
        .collect();

    let varchar_metrics = varchar_columns
        .into_iter()
        .flatten()
        .map(|(name, char_count)| VarcharMetrics { name, char_count })
        .collect();

    Ok((int64_metrics, boolean_metrics, varchar_metrics))
}
