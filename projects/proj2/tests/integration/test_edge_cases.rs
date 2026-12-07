use isbd_dbms::format::{serialize_to_file, Batch, BatchIterator, ColumnBatch, ColumnType, Int64ColumnBatch, BooleanColumnBatch, VarcharColumnBatch, PAGE_SIZE};
use super::utils::{deserialize_file, serialize_batches};

#[test]
fn test_roundtrip_mixed_strings() {
    let batch = Batch {
        columns: vec![
            ColumnBatch::Varchar(VarcharColumnBatch::from_values(
                "mixed", ["", "a", " ", "hello\nworld", "tab\there"],
            )),
        ],
        num_rows: 5,
    };

    let batches = vec![batch];
    let path = "/tmp/test_roundtrip_mixed.isbd";
    serialize_batches(batches, path).expect("Serialization failed");

    let deserialized = deserialize_file(path).expect("Deserialization failed");

    assert_eq!(deserialized.len(), 1);
    match &deserialized[0].columns[0] {
        ColumnBatch::Varchar(col) => {
            assert_eq!(col.values.iter().collect::<Vec<_>>(), ["", "a", " ", "hello\nworld", "tab\there"]);
        }
        _ => panic!("Expected Varchar column"),
    }

    std::fs::remove_file(path).ok();
}

#[test]
fn test_roundtrip_int64_extremes() {
    let batch = Batch {
        columns: vec![
            ColumnBatch::Int64(Int64ColumnBatch {
                name: "extremes".to_string(),
                values: vec![i64::MAX, i64::MIN, 0, -1, 1],
            }),
        ],
        num_rows: 5,
    };

    let batches = vec![batch];
    let path = "/tmp/test_roundtrip_extremes.isbd";
    serialize_batches(batches, path).expect("Serialization failed");

    let deserialized = deserialize_file(path).expect("Deserialization failed");

    assert_eq!(deserialized.len(), 1);
    match &deserialized[0].columns[0] {
        ColumnBatch::Int64(col) => {
            assert_eq!(col.values, vec![i64::MAX, i64::MIN, 0, -1, 1]);
        }
        _ => panic!("Expected Int64 column"),
    }

    std::fs::remove_file(path).ok();
}

#[test]
fn test_roundtrip_empty_table() {
    let batch = Batch {
        columns: vec![
            ColumnBatch::Int64(Int64ColumnBatch {
                name: "id".to_string(),
                values: vec![],
            }),
            ColumnBatch::Boolean(BooleanColumnBatch {
                name: "active".to_string(),
                values: vec![],
            }),
            ColumnBatch::Varchar(VarcharColumnBatch::from_values("text", std::iter::empty::<&str>())),
        ],
        num_rows: 0,
    };

    let batches = vec![batch];
    let path = "/tmp/test_roundtrip_empty.isbd";
    serialize_batches(batches, path).expect("Serialization failed");

    let deserialized = deserialize_file(path).expect("Deserialization failed");

    assert_eq!(deserialized.len(), 0);

    std::fs::remove_file(path).ok();
}

#[test]
fn test_roundtrip_rows_without_columns() {
    let path = std::env::temp_dir().join(format!(
        "isbd-zero-columns-{:032x}.isbd",
        rand::random::<u128>()
    ));
    let batch = Batch {
        columns: Vec::new(),
        num_rows: PAGE_SIZE + 1,
    };
    serialize_to_file(std::iter::once(Ok(batch)), &path).unwrap();

    let batches = BatchIterator::new(&path).unwrap();
    let row_counts = batches
        .map(|batch| {
            let batch = batch.unwrap();
            assert!(batch.columns.is_empty());
            batch.num_rows
        })
        .collect::<Vec<_>>();
    std::fs::remove_file(path).unwrap();

    assert_eq!(row_counts, [PAGE_SIZE, 1]);
}

#[test]
fn test_checked_in_sample_matches_current_format() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/data/sample.isbd");
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.starts_with(b"ISBD2"));
    assert!(bytes.ends_with(b"2DBSI"));

    let mut batches = BatchIterator::new(path).unwrap();
    let types: Vec<_> = batches
        .columns()
        .iter()
        .map(|column| &column.column_type)
        .collect();
    assert_eq!(
        types,
        [
            &ColumnType::Int64,
            &ColumnType::Boolean,
            &ColumnType::Varchar,
            &ColumnType::Varchar,
        ]
    );
    assert_eq!(batches.next().unwrap().unwrap().num_rows, 10);
    assert!(batches.next().is_none());
}
