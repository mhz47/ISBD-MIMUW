use isbd_dbms::format::{Batch, BooleanColumnBatch, ColumnBatch, Int64ColumnBatch};
use isbd_dbms::metrics::{calculate_entropy_from_counts, calculate_int64_average, calculate_metrics_stream, calculate_varchar_char_count};

#[test]
fn test_int64_average() {
    let values = vec![1i64, 2, 3, 4, 5];
    let avg = calculate_int64_average(&values);
    assert!((avg - 3.0).abs() < 1e-10);
}

#[test]
fn test_int64_average_empty() {
    let values: Vec<i64> = vec![];
    let avg = calculate_int64_average(&values);
    assert!((avg - 0.0).abs() < 1e-10);
}

#[test]
fn test_boolean_entropy_all_true() {
    let entropy = calculate_entropy_from_counts(3, 3);
    assert!((entropy - 0.0).abs() < 1e-10);
}

#[test]
fn test_boolean_entropy_all_false() {
    let entropy = calculate_entropy_from_counts(0, 3);
    assert!((entropy - 0.0).abs() < 1e-10);
}

#[test]
fn test_boolean_entropy_half() {
    // p=0.5, entropy should be 1.0 (maximum)
    let entropy = calculate_entropy_from_counts(2, 4);
    assert!((entropy - 1.0).abs() < 1e-10);
}

#[test]
fn test_boolean_entropy_75_percent() {
    // p=0.75, entropy ≈ 0.811
    let entropy = calculate_entropy_from_counts(3, 4);
    assert!((entropy - 0.811).abs() < 0.01);
}

#[test]
fn test_boolean_entropy_empty() {
    let entropy = calculate_entropy_from_counts(0, 0);
    assert!((entropy - 0.0).abs() < 1e-10);
}

#[test]
fn test_varchar_char_count() {
    let values = ["abc", "de"].into_iter().collect();
    let count = calculate_varchar_char_count(&values);
    assert_eq!(count, 5);
}

#[test]
fn test_varchar_char_count_empty() {
    let values = std::iter::empty::<&str>().collect();
    let count = calculate_varchar_char_count(&values);
    assert_eq!(count, 0);
}

#[test]
fn test_varchar_char_count_empty_strings() {
    let values = ["", ""].into_iter().collect();
    let count = calculate_varchar_char_count(&values);
    assert_eq!(count, 0);
}

#[test]
fn test_streaming_metrics_error_propagation() {
    let iter = std::iter::once(Err::<isbd_dbms::format::Batch, String>(
        "simulated deserialization error".to_string(),
    ));
    let result = calculate_metrics_stream(iter);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("simulated deserialization error"));
}

#[test]
fn test_streaming_metrics_rejects_schema_changes() {
    let int_column = |name: &str| {
        ColumnBatch::Int64(Int64ColumnBatch {
            name: name.into(),
            values: vec![1],
        })
    };
    let first_batch = Batch {
        columns: vec![int_column("a"), int_column("b")],
        num_rows: 1,
    };
    let boolean_column = ColumnBatch::Boolean(BooleanColumnBatch {
        name: "a".into(),
        values: vec![true],
    });
    for (columns, expected_error) in [
        (vec![int_column("a")], "has 1 columns, expected 2"),
        (vec![int_column("b"), int_column("a")], "has name \"b\""),
        (vec![boolean_column, int_column("b")], "and type Boolean"),
    ] {
        let second_batch = Batch {
            columns,
            num_rows: 1,
        };
        let batches = [Ok(first_batch.clone()), Ok(second_batch)];
        let err = calculate_metrics_stream(batches.into_iter()).unwrap_err();
        assert!(err.contains(expected_error), "{err}");
    }
}
