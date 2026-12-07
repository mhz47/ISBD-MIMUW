use std::{fs, os::unix::fs::PermissionsExt};

use serde_json::json;

use super::{import_file_name, new_id, CatalogStorage};
use crate::{result::result_path, test_support::TestDir};

#[cfg(target_os = "linux")]
#[test]
fn creates_database_below_a_search_only_ancestor() {
    let dir = TestDir::new();
    let ancestor = dir.0.join("shared");
    let writable = ancestor.join("writable");
    let root = writable.join("db");
    fs::create_dir_all(&writable).unwrap();
    let permissions = fs::metadata(&ancestor).unwrap().permissions();
    fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o111)).unwrap();

    let storage = CatalogStorage::open(&root);
    fs::set_permissions(&ancestor, permissions).unwrap();

    drop(storage.unwrap());
    assert!(root.join("catalog.lock").is_file());
}

#[test]
fn reopens_an_initialized_database_below_a_search_only_ancestor() {
    let dir = TestDir::new();
    let ancestor = dir.0.join("shared");
    let root = ancestor.join("writable/db");
    drop(CatalogStorage::open(&root).unwrap());
    let permissions = fs::metadata(&ancestor).unwrap().permissions();
    fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o111)).unwrap();
    let reopened = CatalogStorage::open(&root);
    fs::set_permissions(&ancestor, permissions).unwrap();

    drop(reopened.unwrap());
}

#[test]
fn recovery_cleans_only_known_orphans_after_acquiring_the_catalog_lock() {
    let dir = TestDir::new();
    let root = dir.0.join("db");
    let (storage, _) = CatalogStorage::open(&root).unwrap();
    let table_id = new_id();
    let table = storage.tables_dir().join(&table_id);
    let orphan_table = storage.tables_dir().join(new_id());
    fs::create_dir(&table).unwrap();
    fs::create_dir(&orphan_table).unwrap();

    let legacy = format!("{}.isbd", new_id());
    let current = import_file_name(&new_id(), 0);
    let orphan_part = import_file_name(&new_id(), 1);
    let kept = [
        table.join(&legacy),
        table.join(&current),
        table.join("notes.isbd"),
    ];
    let orphan_files = [
        table.join(&orphan_part),
        table.join(format!("{orphan_part}.tmp")),
        result_path(&storage.results_dir(), &new_id()),
        root.join("catalog.json.tmp"),
    ];
    for path in kept.iter().chain(&orphan_files) {
        fs::write(path, b"fixture").unwrap();
    }
    let catalog = json!({
        &table_id: {
            "schema": {"name": "numbers", "columns": [{"name": "value", "type": "INT64"}]},
            "files": [&legacy, &current],
        },
    });
    fs::write(root.join("catalog.json"), catalog.to_string()).unwrap();

    assert!(CatalogStorage::open(&root).is_err());
    assert!(orphan_files.iter().all(|path| path.exists()));
    assert!(orphan_table.is_dir());
    drop(storage);

    let (storage, catalog) = CatalogStorage::open(&root).unwrap();
    assert_eq!(catalog.get(&table_id).unwrap().files(), [legacy, current]);
    assert!(kept.iter().all(|path| path.is_file()));
    assert!(orphan_files.iter().all(|path| !path.exists()));
    assert!(!orphan_table.exists());
    drop(storage);
}
