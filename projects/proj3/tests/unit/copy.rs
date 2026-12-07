use isbd_dbms::format::BatchIterator;

use super::*;
use crate::{
    catalog::{new_id, CatalogStorage, TableSchema},
    test_support::TestDir,
};

fn batch(value: i64) -> Batch {
    Batch {
        columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
            name: "value".into(),
            values: vec![value],
        })],
        num_rows: 1,
    }
}

fn test_table(root: &Path, columns: Vec<Column>) -> TableSnapshot {
    let (storage, mut catalog) = CatalogStorage::open(root).unwrap();
    let table_id = catalog
        .create(
            TableSchema {
                name: "test_table".into(),
                columns,
            },
            &storage.tables_dir(),
        )
        .unwrap();
    catalog.get(&table_id).unwrap().clone()
}

#[test]
fn staged_import_splits_isbd_files_and_discards_every_file_on_error() {
    let dir = TestDir::new();
    let root = dir.0.join("db");
    let table = test_table(
        &root,
        vec![Column {
            name: "value".into(),
            column_type: LogicalColumnType::Int64,
        }],
    );

    {
        let mut import = StagedImport {
            table: table.clone(),
            files: Vec::new(),
            retain_files: false,
        };
        import
            .write_batches(&new_id(), (1..=3).map(|value| Ok(batch(value))), 2)
            .unwrap();
        assert_eq!(import.file_names().len(), 2);
        let mut files = import.file_names().iter().map(|name| {
            let path = table.path().join(name);
            BatchIterator::new(path)
                .unwrap()
                .map(|batch| batch.unwrap().num_rows)
                .sum::<usize>()
        });
        assert_eq!(files.next(), Some(2));
        assert_eq!(files.next(), Some(1));
    }
    assert_eq!(fs::read_dir(table.path()).unwrap().count(), 0);

    {
        let mut import = StagedImport {
            table: table.clone(),
            files: Vec::new(),
            retain_files: false,
        };
        let batches = [Ok(batch(1)), Ok(batch(2)), Err("invalid data".into())];
        let error = import
            .write_batches(&new_id(), batches.into_iter(), 1)
            .unwrap_err();
        assert_eq!(error, "invalid data");
        assert!(fs::read_dir(table.path()).unwrap().count() >= 2);
    }
    assert_eq!(fs::read_dir(table.path()).unwrap().count(), 0);
}
