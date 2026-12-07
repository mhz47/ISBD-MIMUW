use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;

use axum::http::{Method, StatusCode};
use isbd_dbms::format::{
    serialize_to_file, Batch, BooleanColumnBatch, ColumnBatch, Int64ColumnBatch, PAGE_SIZE,
};
use isbd_server::{
    catalog::new_id,
    query::{Engine, QueryAccessError, SubmitError},
};
use serde_json::json;

use super::{
    fixtures::{
        assert_people_rows, completed, copy, get_json, import_people_in_two_files, query_info,
        result, run_query, runtime, schema, select, TOTAL_IMPORTED_ROWS,
    },
    test_support::{request, TestDir},
};

#[test]
fn rejects_catalog_with_a_table_without_columns() {
    let dir = TestDir::new();
    let id = new_id();
    let root = dir.0.join("db");
    fs::create_dir(&root).unwrap();
    let catalog = json!({
        &id: {"schema": {"name": "people", "columns": []}, "files": []}
    });
    fs::write(root.join("catalog.json"), catalog.to_string()).unwrap();

    let Err(error) = Engine::open(root) else {
        panic!("expected the catalog to reject a table without columns");
    };
    assert_eq!(
        error,
        "Invalid schema for table \"people\": expected at least one column"
    );
}

#[test]
fn boolean_survives_restart_and_copy_rejects_boolean_columns() {
    let dir = TestDir::new();
    let schema = json!({
        "name": "people",
        "columns": [{"name": "id", "type": "INT64"}, {"name": "active", "type": "BOOLEAN"}],
    });
    let table_id = new_id();
    let file = format!("{}-0.isbd", new_id());
    let table_path = dir.table_path(&table_id);
    fs::create_dir_all(&table_path).unwrap();
    let batch = Batch {
        columns: vec![
            ColumnBatch::Int64(Int64ColumnBatch {
                name: "id".into(),
                values: vec![0],
            }),
            ColumnBatch::Boolean(BooleanColumnBatch {
                name: "active".into(),
                values: vec![false],
            }),
        ],
        num_rows: 1,
    };
    serialize_to_file(std::iter::once(Ok(batch)), table_path.join(&file)).unwrap();
    let catalog = json!({&table_id: {"schema": &schema, "files": [file]}});
    fs::write(dir.0.join("db/catalog.json"), catalog.to_string()).unwrap();

    runtime().block_on(async {
        let engine = dir.db();
        let source = dir.0.join("people.csv");
        assert!(matches!(
            engine.submit(copy(&source, false)),
            Err(SubmitError::InvalidQuery(reason))
                if reason.contains("COPY does not support BOOLEAN column \"active\"")
        ));
        assert!(engine.queries().is_empty());
    });

    runtime().block_on(async {
        let engine = dir.db();
        let table_endpoint = format!("/table/{table_id}");
        assert_eq!(
            get_json(&engine, &table_endpoint, None).await,
            (StatusCode::OK, schema)
        );
        let query = run_query(&engine, select()).await;
        let full = result(&engine, &query, None, false).await;
        assert_eq!(full[0]["rowCount"], 1);
        let ids = full[0]["columns"][0].as_array().unwrap();
        let flags = full[0]["columns"][1].as_array().unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(flags.len(), 1);
        let mut rows: Vec<_> = ids
            .iter()
            .zip(flags)
            .map(|(id, active)| (id.as_i64().unwrap(), active.as_bool().unwrap()))
            .collect();
        rows.sort_unstable();
        assert_eq!(rows, [(0, false)]);
        let limited = result(&engine, &query, Some(1), true).await;
        assert_eq!(limited[0]["rowCount"], 1);
        assert!(limited[0]["columns"][1][0].is_boolean());
        let response = request(&engine, Method::DELETE, &table_endpoint, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (status, _) = get_json(&engine, &table_endpoint, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn restart_retains_import_below_a_write_and_search_only_parent() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePermissions<'a>(&'a Path, fs::Permissions);

    impl Drop for RestorePermissions<'_> {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, self.1.clone());
        }
    }

    let dir = TestDir::new();
    let source = dir.csv("people.csv", "42,Jan\n");
    let _permissions = RestorePermissions(&dir.0, fs::metadata(&dir.0).unwrap().permissions());
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o300)).unwrap();

    runtime().block_on(async {
        let engine = dir.db();
        engine.create_table(schema()).await.unwrap();
        run_query(&engine, copy(&source, false)).await;
    });
    runtime().block_on(async {
        let engine = dir.db();
        let query = run_query(&engine, select()).await;
        assert_eq!(
            result(&engine, &query, None, true).await,
            json!([{"rowCount": 1, "columns": [[42], ["Jan"]]}])
        );
    });
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn copy_and_select_work_in_data_directory_with_non_utf8_path() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let dir = TestDir::new();
    let data_dir = dir.0.join(OsString::from_vec(b"db-\xff".to_vec()));
    let source = dir.csv("people.csv", "42,Jan\n");

    let engine = Engine::open(data_dir).unwrap();
    engine.create_table(schema()).await.unwrap();
    run_query(&engine, copy(&source, false)).await;

    let query = run_query(&engine, select()).await;
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 1, "columns": [[42], ["Jan"]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn reads_a_catalog_and_isbd_file_written_before_imports_were_split() {
    let dir = TestDir::new();
    let table_id = new_id();
    let file = format!("{}.isbd", new_id());
    let table_path = dir.table_path(&table_id);
    fs::create_dir_all(&table_path).unwrap();
    let path = table_path.join(&file);
    let batch = Batch {
        columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
            name: "id".into(),
            values: vec![i64::MIN, i64::MAX],
        })],
        num_rows: 2,
    };
    serialize_to_file(std::iter::once(Ok(batch)), path).unwrap();
    let catalog = json!({
        &table_id: {
            "schema": {"name": "people", "columns": [{"name": "id", "type": "INT64"}]},
            "files": [file],
        }
    });
    fs::write(dir.0.join("db/catalog.json"), catalog.to_string()).unwrap();

    let engine = dir.db();
    let query = run_query(&engine, select()).await;
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 2, "columns": [[i64::MIN, i64::MAX]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn catalog_write_failure_before_rename_discards_copy_and_allows_retry() {
    let dir = TestDir::new();
    let engine = dir.db();
    let table_id = engine.create_table(schema()).await.unwrap();
    let source = dir.csv("people.csv", "1,Jan\n");
    run_query(&engine, copy(&source, false)).await;
    let catalog = dir.0.join("db/catalog.json");
    let baseline_catalog = fs::read(&catalog).unwrap();

    let temp = catalog.with_extension("json.tmp");
    let saved = catalog.with_extension("saved");
    fs::write(&source, "2,Ala\n").unwrap();
    for fail_on_create in [true, false] {
        if fail_on_create {
            fs::write(&temp, b"existing temporary file").unwrap();
        } else {
            // A directory at the destination makes rename fail after syncing the temp file.
            fs::rename(&catalog, &saved).unwrap();
            fs::create_dir(&catalog).unwrap();
        }

        let import = engine.submit(copy(&source, false)).unwrap();
        assert_eq!(completed(&engine, &import).await, "FAILED");
        let (status, error) = get_json(&engine, &format!("/error/{import}"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(error["problems"][0]["error"]
            .as_str()
            .unwrap()
            .contains("Writing catalog"));
        assert_eq!(fs::read_dir(dir.table_path(&table_id)).unwrap().count(), 1);
        let query = run_query(&engine, select()).await;
        assert_eq!(
            result(&engine, &query, None, true).await,
            json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}])
        );

        if fail_on_create {
            assert_eq!(fs::read(&temp).unwrap(), b"existing temporary file");
            fs::remove_file(&temp).unwrap();
        } else {
            assert!(!temp.exists());
            fs::remove_dir(&catalog).unwrap();
            fs::rename(&saved, &catalog).unwrap();
        }
        assert_eq!(fs::read(&catalog).unwrap(), baseline_catalog);
    }

    run_query(&engine, copy(&source, false)).await;
    let query = run_query(&engine, select()).await;
    assert_eq!(result(&engine, &query, None, true).await[0]["rowCount"], 2);
}

#[test]
fn restart_preserves_imports_and_row_limit_crosses_pages_and_files() {
    let dir = TestDir::new();
    let table_id = runtime().block_on(import_people_in_two_files(&dir, &dir.db()));

    runtime().block_on(async {
        let engine = dir.db();
        assert_eq!(engine.table(&table_id).unwrap().name, "people");
        assert!(engine.queries().is_empty());
        assert_eq!(fs::read_dir(dir.table_path(&table_id)).unwrap().count(), 2);
        let query = run_query(&engine, select()).await;
        let full = result(&engine, &query, None, false).await;
        assert_eq!(full[0]["rowCount"], TOTAL_IMPORTED_ROWS);
        let ids = full[0]["columns"][0].as_array().unwrap();
        let names = full[0]["columns"][1].as_array().unwrap();
        assert_people_rows(ids, names, TOTAL_IMPORTED_ROWS);

        // The first limit crosses a page. The second exceeds either file's row count.
        for (limit, flush) in [(PAGE_SIZE + 1, false), (TOTAL_IMPORTED_ROWS - 1, true)] {
            assert_eq!(
                result(&engine, &query, Some(limit), flush).await,
                json!([{"rowCount": limit, "columns": [&ids[..limit], &names[..limit]]}])
            );
        }
        assert!(matches!(
            engine.get_result(&query),
            Err(QueryAccessError::Unavailable)
        ));
        assert_eq!(query_info(&engine, &query)["isResultAvailable"], false);
    });
}
