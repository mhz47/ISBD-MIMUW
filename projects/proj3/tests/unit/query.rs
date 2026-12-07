use std::{
    fs, io,
    path::Path,
    sync::{mpsc, Arc},
};

use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use tokio::{
    sync::{oneshot, Semaphore},
    time::timeout,
};

use super::{
    CopyQuery, Engine, QueryDefinition, QueryStatus, SelectPlan, SelectQuery, SubmitError,
    QUERY_WORKERS,
};
use crate::{
    catalog::TableSchema,
    test_support::{decode_json, request, wait_for, TestDir, TEST_TIMEOUT},
};

async fn create_table(engine: &Engine) -> String {
    engine
        .create_table(
            serde_json::from_value::<TableSchema>(json!({
                "name": "numbers",
                "columns": [{"name": "value", "type": "INT64"}],
            }))
            .unwrap(),
        )
        .await
        .unwrap()
}

fn submit_copy(engine: &Engine, source: &Path) -> String {
    engine
        .submit(QueryDefinition::Copy(CopyQuery {
            source_filepath: source.to_str().unwrap().to_owned(),
            destination_table_name: "numbers".into(),
            destination_columns: None,
            does_csv_contain_header: None,
        }))
        .unwrap()
}

async fn finish(engine: &Engine, id: &str) -> QueryStatus {
    wait_for(|| {
        let status = engine.query(id).unwrap().summary.status;
        matches!(status, QueryStatus::Completed | QueryStatus::Failed).then_some(status)
    })
    .await
}

async fn request_json(engine: &Engine, method: Method, path: &str, body: Option<Value>) -> Value {
    let response = request(engine, method, path, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    decode_json(response, 1024 * 1024).await
}

async fn select_values(engine: &Engine) -> Vec<i64> {
    let id = request_json(
        engine,
        Method::POST,
        "/query",
        Some(json!({"queryDefinition": {"tableName": "numbers"}})),
    )
    .await;
    read_select_values(engine, id.as_str().unwrap(), 1).await
}

async fn read_select_values(engine: &Engine, id: &str, column_count: usize) -> Vec<i64> {
    assert_eq!(finish(engine, id).await, QueryStatus::Completed);
    let result = request_json(
        engine,
        Method::GET,
        &format!("/result/{id}"),
        Some(json!({"flushResult": true})),
    )
    .await;
    let columns = result[0]["columns"].as_array().unwrap();
    assert_eq!(columns.len(), column_count);
    let mut values: Vec<i64> = serde_json::from_value(columns[0].clone()).unwrap();
    assert_eq!(result[0]["rowCount"], values.len());
    values.sort_unstable();
    values
}

#[tokio::test(flavor = "current_thread")]
async fn copy_holds_the_last_shared_slot_through_catalog_sync() {
    let dir = TestDir::new();
    let engine = dir.db();
    let _reserved = engine
        .workers
        .acquire_many((QUERY_WORKERS - 1) as u32)
        .await
        .unwrap();
    let table = create_table(&engine).await;
    let baseline = submit_copy(&engine, &dir.csv("baseline.csv", "1\n"));
    assert_eq!(finish(&engine, &baseline).await, QueryStatus::Completed);

    let (renamed, wait_for_rename) = oneshot::channel();
    let (resume, wait_for_resume) = mpsc::channel();
    engine.storage.lock().await.after_rename = Some(Box::new(move || {
        renamed.send(()).unwrap();
        wait_for_resume.recv_timeout(TEST_TIMEOUT * 2).unwrap();
        Ok(())
    }));
    let source = dir.csv("extra.csv", "2\n");
    let active = submit_copy(&engine, &source);
    timeout(TEST_TIMEOUT, wait_for_rename)
        .await
        .unwrap()
        .unwrap();

    // Staging has finished, and COPY still owns the last slot during sync.
    assert_eq!(engine.workers.available_permits(), 0);
    let queued = submit_copy(&engine, &source);
    let select = engine
        .submit(serde_json::from_value(json!({"tableName": "numbers"})).unwrap())
        .unwrap();
    wait_for(|| {
        let status = engine.query(&select).unwrap().summary.status;
        (status != QueryStatus::Created).then_some(status)
    })
    .await;

    let queries = request_json(&engine, Method::GET, "/queries", None).await;
    let queries = queries.as_array().unwrap();
    for (id, status) in [
        (&active, "RUNNING"),
        (&queued, "CREATED"),
        (&select, "PLANNING"),
    ] {
        assert!(queries
            .iter()
            .any(|query| query["queryId"] == *id && query["status"] == status));
    }
    assert_eq!(engine.catalog().get(&table).unwrap().files().len(), 1);
    assert!(dir
        .table_path(&table)
        .join(format!("{active}-0.isbd"))
        .is_file());
    assert_eq!(fs::read_dir(dir.table_path(&table)).unwrap().count(), 2);

    resume.send(()).unwrap();
    assert_eq!(finish(&engine, &active).await, QueryStatus::Completed);
    assert_eq!(finish(&engine, &queued).await, QueryStatus::Completed);
    assert_eq!(read_select_values(&engine, &select, 1).await, [1]);
    {
        let state = engine.lock();
        assert_eq!(
            state.queries[&active].state.status(),
            QueryStatus::Completed
        );
        assert_eq!(
            state.queries[&queued].state.status(),
            QueryStatus::Completed
        );
        assert_eq!(state.catalog.get(&table).unwrap().files().len(), 3);
    }
    assert_eq!(select_values(&engine).await, [1, 2, 2]);
}

#[tokio::test(flavor = "current_thread")]
async fn empty_copy_completes_without_publishing_a_catalog_change() {
    let dir = TestDir::new();
    let engine = dir.db();
    let table = create_table(&engine).await;
    let confirmed = engine.catalog();
    // A real catalog write would fail to create its temporary file.
    fs::create_dir(dir.0.join("db/catalog.json.tmp")).unwrap();

    for (input, has_header) in [("", false), ("", true), ("value,ignored\r\n", true)] {
        let source = dir.csv("empty.csv", input);
        let definition = QueryDefinition::Copy(CopyQuery {
            source_filepath: source.to_str().unwrap().to_owned(),
            destination_table_name: "numbers".into(),
            destination_columns: has_header.then(|| vec!["value".into()]),
            does_csv_contain_header: has_header.then_some(true),
        });
        let copy = engine.submit(definition).unwrap();
        assert_eq!(
            finish(&engine, &copy).await,
            QueryStatus::Completed,
            "{input:?}"
        );
        let current = engine.catalog();
        assert!(Arc::ptr_eq(&confirmed, &current));
        assert!(!dir.table_path(&table).exists());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn delete_preserves_files_until_the_last_snapshot_is_released() {
    let dir = TestDir::new();
    let engine = dir.db();
    let schema: TableSchema = serde_json::from_value(json!({
        "name": "numbers",
        "columns": [{"name": "value", "type": "INT64"}, {"name": "other", "type": "INT64"}],
    }))
    .unwrap();
    let table = engine.create_table(schema.clone()).await.unwrap();
    let initial = submit_copy(&engine, &dir.csv("baseline.csv", "1,10\n"));
    assert_eq!(finish(&engine, &initial).await, QueryStatus::Completed);
    let previous = engine.catalog().get(&table).unwrap().clone();
    let source = dir.csv("extra.csv", "2,20\n");
    let extra = submit_copy(&engine, &source);
    assert_eq!(finish(&engine, &extra).await, QueryStatus::Completed);

    let permits = engine
        .workers
        .acquire_many(QUERY_WORKERS as u32)
        .await
        .unwrap();
    let select: QueryDefinition = serde_json::from_value(json!({"tableName": "numbers"})).unwrap();
    let queued_read = engine.submit(select.clone()).unwrap();
    let queued_second_read = engine.submit(select.clone()).unwrap();
    let queued_copies = [
        submit_copy(&engine, &source),
        submit_copy(&engine, &dir.csv("empty.csv", "")),
    ];

    assert!(engine.delete_table(&table).await.unwrap());
    assert!(engine.table(&table).is_none());
    assert!(matches!(
        engine.submit(select.clone()),
        Err(SubmitError::InvalidQuery(reason)) if reason == "Unknown table \"numbers\""
    ));
    let path = dir.table_path(&table);
    assert_eq!(fs::read_dir(&path).unwrap().count(), 2);
    let replacement = engine.create_table(schema).await.unwrap();
    assert_ne!(replacement, table);

    drop(previous);
    assert_eq!(fs::read_dir(&path).unwrap().count(), 2);
    drop(permits);
    for query in queued_copies {
        assert_eq!(finish(&engine, &query).await, QueryStatus::Failed);
        assert_eq!(
            engine.error(&query).unwrap(),
            "Destination table was deleted"
        );
    }
    assert_eq!(read_select_values(&engine, &queued_read, 2).await, [1, 2]);
    assert_eq!(
        read_select_values(&engine, &queued_second_read, 2).await,
        [1, 2]
    );
    assert!(!path.exists());
    assert!(!dir.table_path(&replacement).exists());

    let query = engine.submit(select).unwrap();
    assert_eq!(finish(&engine, &query).await, QueryStatus::Completed);
    assert_eq!(
        request_json(&engine, Method::GET, &format!("/result/{query}"), None).await,
        json!([])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn select_waiting_for_a_worker_has_not_started_running() {
    let dir = TestDir::new();
    let engine = dir.db();
    let active = engine
        .workers
        .acquire_many(QUERY_WORKERS as u32)
        .await
        .unwrap();
    create_table(&engine).await;

    let query = engine
        .submit(QueryDefinition::Select(SelectQuery {
            table_name: "numbers".into(),
        }))
        .unwrap();
    assert_eq!(
        engine.query(&query).unwrap().summary.status,
        QueryStatus::Created
    );
    let first_status = wait_for(|| {
        let status = engine.query(&query).unwrap().summary.status;
        (status != QueryStatus::Created).then_some(status)
    })
    .await;
    assert_eq!(first_status, QueryStatus::Planning);

    drop(active);
    assert_eq!(finish(&engine, &query).await, QueryStatus::Completed);
}

#[tokio::test(flavor = "current_thread")]
async fn select_plan_resolves_a_table_snapshot_without_files() {
    let dir = TestDir::new();
    let engine = dir.db();
    let schema = serde_json::from_value(json!({
        "name": "numbers",
        "columns": [{"name": "value", "type": "INT64"}, {"name": "label", "type": "VARCHAR"}],
    }))
    .unwrap();
    engine.create_table(schema).await.unwrap();
    let QueryDefinition::Select(query) =
        serde_json::from_value(json!({"tableName": "numbers"})).unwrap()
    else {
        panic!("expected SELECT");
    };
    let plan = SelectPlan::new(&query, &engine.catalog()).unwrap();
    assert!(plan.table.files().is_empty());
    assert_eq!(plan.table.schema().name, "numbers");
}

#[tokio::test(flavor = "current_thread")]
async fn queued_selects_run_independently_with_worker_limit() {
    let dir = TestDir::new();
    let mut engine = dir.db();
    create_table(&engine).await;
    let import = submit_copy(&engine, &dir.csv("numbers.csv", "7\n"));
    assert_eq!(finish(&engine, &import).await, QueryStatus::Completed);

    let workers = Arc::new(Semaphore::new(1));
    engine.workers = workers.clone();
    let permit = workers.acquire().await.unwrap();
    let select: QueryDefinition = serde_json::from_value(json!({"tableName": "numbers"})).unwrap();
    let queries = [
        engine.submit(select.clone()).unwrap(),
        engine.submit(select).unwrap(),
    ];

    wait_for(|| {
        queries
            .iter()
            .all(|id| engine.query(id).unwrap().summary.status == QueryStatus::Planning)
            .then_some(())
    })
    .await;
    assert_eq!(workers.available_permits(), 0);
    drop(permit);

    let mut results = Vec::new();
    for query in &queries {
        assert_eq!(finish(&engine, query).await, QueryStatus::Completed);
        results.push(engine.get_result(query).unwrap());
    }
    assert!(!Arc::ptr_eq(&results[0], &results[1]));
    for query in &queries {
        assert_eq!(
            request_json(&engine, Method::GET, &format!("/result/{query}"), None,).await,
            json!([{"rowCount": 1, "columns": [[7]]}])
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn copy_sync_failure_keeps_files_for_catalog_recovery() {
    for recover_previous in [false, true] {
        let dir = TestDir::new();
        let engine = dir.db();
        let table = create_table(&engine).await;
        let baseline = submit_copy(&engine, &dir.csv("baseline.csv", "1\n"));
        assert_eq!(finish(&engine, &baseline).await, QueryStatus::Completed);
        let catalog_path = dir.0.join("db/catalog.json");
        let confirmed = fs::read(&catalog_path).unwrap();

        engine.storage.lock().await.after_rename = Some(Box::new(|| {
            Err(io::Error::other("injected directory sync failure"))
        }));
        let source = dir.csv("extra.csv", "2\n");
        let copy = submit_copy(&engine, &source);
        assert_eq!(finish(&engine, &copy).await, QueryStatus::Failed);
        let error = engine.error(&copy).unwrap();
        assert!(error.contains("outcome is uncertain"));
        assert_eq!(select_values(&engine).await, [1]);
        assert_eq!(engine.delete_table(&table).await.unwrap_err(), error);
        let retry = submit_copy(&engine, &source);
        assert_eq!(finish(&engine, &retry).await, QueryStatus::Failed);
        assert_eq!(engine.error(&retry).unwrap(), error);
        assert_eq!(fs::read_dir(dir.table_path(&table)).unwrap().count(), 2);
        let staged = dir.table_path(&table).join(format!("{copy}-0.isbd"));
        assert!(staged.is_file());
        assert_ne!(fs::read(&catalog_path).unwrap(), confirmed);
        drop(engine);

        if recover_previous {
            // Model a crash after rename where the old directory entry survived.
            fs::write(&catalog_path, confirmed).unwrap();
        }
        let reopened = dir.db();
        let expected: &[i64] = if recover_previous { &[1] } else { &[1, 2] };
        assert_eq!(select_values(&reopened).await, expected);
        assert_eq!(staged.exists(), !recover_previous);
        assert!(reopened.delete_table(&table).await.unwrap());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn delete_sync_failure_keeps_the_previous_table_readable() {
    let dir = TestDir::new();
    let engine = dir.db();
    let table = create_table(&engine).await;
    let initial = submit_copy(&engine, &dir.csv("baseline.csv", "1\n"));
    assert_eq!(finish(&engine, &initial).await, QueryStatus::Completed);

    engine.storage.lock().await.after_rename = Some(Box::new(|| {
        Err(io::Error::other("injected directory sync failure"))
    }));
    let error = engine.delete_table(&table).await.unwrap_err();
    assert!(error.contains("outcome is uncertain"));
    assert_eq!(select_values(&engine).await, [1]);
    assert!(dir.table_path(&table).exists());
    drop(engine);

    let reopened = dir.db();
    assert!(reopened.table(&table).is_none());
    assert!(!dir.table_path(&table).exists());
}
