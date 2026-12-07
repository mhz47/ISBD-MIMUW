use isbd_dbms::format::{Batch, ColumnBatch, Int64ColumnBatch, BooleanColumnBatch, VarcharColumnBatch, serializer::serialize_to_file};
use isbd_dbms::format::footer::MAX_FOOTER_SIZE;

/// Test that serializing inconsistent batches returns an error.
#[test]
fn test_serialize_inconsistent_batch_count() {
    let batches = vec![
        Batch {
            columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
                name: "v".to_string(),
                values: vec![1, 2, 3],
            })],
            num_rows: 3,
        },
        Batch {
            columns: vec![
                ColumnBatch::Int64(Int64ColumnBatch {
                    name: "v".to_string(),
                    values: vec![4, 5, 6],
                }),
                ColumnBatch::Boolean(BooleanColumnBatch {
                    name: "f".to_string(),
                    values: vec![true, false, true],
                }),
            ],
            num_rows: 3,
        },
    ];

    let iter = batches.into_iter().map(Ok);
    let result = serialize_to_file(iter, "/tmp/test_inconsistent_count.isbd");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("columns"));
}

/// Test that serializing batches with mismatched column types returns an error.
#[test]
fn test_serialize_inconsistent_column_types() {
    let batches = vec![
        Batch {
            columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
                name: "v".to_string(),
                values: vec![1, 2, 3],
            })],
            num_rows: 3,
        },
        Batch {
            columns: vec![ColumnBatch::Boolean(BooleanColumnBatch {
                name: "v".to_string(),
                values: vec![true, false, true],
            })],
            num_rows: 3,
        },
    ];

    let iter = batches.into_iter().map(Ok);
    let result = serialize_to_file(iter, "/tmp/test_inconsistent_types.isbd");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("type"));
}

#[test]
fn test_serialize_inconsistent_column_names() {
    let batches = [
        Batch {
            columns: vec![
                ColumnBatch::Varchar(VarcharColumnBatch::from_values("x", ["X1"])),
                ColumnBatch::Varchar(VarcharColumnBatch::from_values("y", ["Y1"])),
            ],
            num_rows: 1,
        },
        Batch {
            columns: vec![
                ColumnBatch::Varchar(VarcharColumnBatch::from_values("y", ["Y2"])),
                ColumnBatch::Varchar(VarcharColumnBatch::from_values("x", ["X2"])),
            ],
            num_rows: 1,
        },
    ];

    let result = serialize_to_file(batches.into_iter().map(Ok), "/tmp/test_inconsistent_names.isbd");
    assert!(result.unwrap_err().contains("name"));
}

#[test]
fn test_serialize_inconsistent_column_lengths() {
    for batch in [
        Batch {
            columns: vec![ColumnBatch::Varchar(VarcharColumnBatch::from_values("text", ["a", "b"]))],
            num_rows: 1,
        },
        Batch {
            columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
                name: "id".to_string(),
                values: vec![1],
            })],
            num_rows: 2,
        },
    ] {
        let iter = std::iter::once(Ok(batch));
        let result = serialize_to_file(iter, "/tmp/test_inconsistent_lengths.isbd");
        assert!(result.unwrap_err().contains("values, expected"));
    }
}

#[test]
fn test_serialize_oversized_footer() {
    let batch = Batch {
        columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
            name: "a".repeat(MAX_FOOTER_SIZE as usize),
            values: vec![],
        })],
        num_rows: 0,
    };

    let result = serialize_to_file(std::iter::once(Ok(batch)), "/tmp/test_oversized_write_footer.isbd");
    assert!(result.unwrap_err().contains("Footer size"));
}

#[test]
fn test_serialize_removes_temporary_file_when_rename_fails() {
    let root = std::env::temp_dir().join(format!("isbd-rename-{:032x}", rand::random::<u128>()));
    let destination = root.join("table.isbd");
    std::fs::create_dir_all(&destination).unwrap();

    let batch = Batch {
        columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
            name: "id".into(),
            values: vec![42],
        })],
        num_rows: 1,
    };
    let result = serialize_to_file(std::iter::once(Ok(batch)), &destination);
    let temporary_file_remains = root.join("table.isbd.tmp").exists();
    std::fs::remove_dir_all(root).unwrap();

    assert!(result.unwrap_err().contains("Failed to rename"));
    assert!(!temporary_file_remains);
}
