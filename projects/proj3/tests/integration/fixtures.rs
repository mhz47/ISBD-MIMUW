use std::{
    collections::HashSet,
    fmt::Write,
    path::{Path, PathBuf},
};

use axum::http::{Method, StatusCode};
use isbd_dbms::format::PAGE_SIZE;
use isbd_server::{
    catalog::{Column, LogicalColumnType, TableSchema},
    query::{Engine, QueryDefinition},
};
use serde_json::{json, Value};
use tokio::runtime::{Builder, Runtime};

use super::test_support::{decode_json, request, wait_for, TestDir};

pub(super) fn result_path(dir: &TestDir, query_id: &str) -> PathBuf {
    dir.0.join("db/results").join(format!("{query_id}.ndjson"))
}

pub(super) fn schema() -> TableSchema {
    TableSchema {
        name: "people".into(),
        columns: vec![
            Column {
                name: "id".into(),
                column_type: LogicalColumnType::Int64,
            },
            Column {
                name: "name".into(),
                column_type: LogicalColumnType::Varchar,
            },
        ],
    }
}

pub(super) fn copy(path: &Path, mapped: bool) -> QueryDefinition {
    let mut definition = json!({"sourceFilepath": path, "destinationTableName": "people"});
    if mapped {
        definition["destinationColumns"] = json!(["name", "id"]);
        definition["doesCsvContainHeader"] = json!(true);
    }
    serde_json::from_value(definition).unwrap()
}

pub(super) fn select() -> QueryDefinition {
    serde_json::from_value(json!({"tableName": "people"})).unwrap()
}

pub(super) fn query_info(engine: &Engine, id: &str) -> Value {
    serde_json::to_value(engine.query(id).unwrap()).unwrap()
}

pub(super) async fn completed(engine: &Engine, id: &str) -> String {
    wait_for(|| {
        let info = query_info(engine, id);
        let status = info["status"].as_str().unwrap();
        matches!(status, "COMPLETED" | "FAILED").then(|| status.to_owned())
    })
    .await
}

pub(super) async fn run_query(engine: &Engine, definition: QueryDefinition) -> String {
    let id = engine.submit(definition).unwrap();
    assert_eq!(completed(engine, &id).await, "COMPLETED");
    id
}

pub(super) async fn get_json(
    engine: &Engine,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = request(engine, Method::GET, path, body).await;
    let status = response.status();
    (status, decode_json(response, 1024 * 1024).await)
}

pub(super) async fn submit_json(engine: &Engine, definition: Value) -> String {
    let response = request(
        engine,
        Method::POST,
        "/query",
        Some(json!({"queryDefinition": definition})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "{definition}");
    decode_json(response, 1024).await
}

pub(super) async fn assert_query_rejected(engine: &Engine, definition: Value, problem: &str) {
    let response = request(
        engine,
        Method::POST,
        "/query",
        Some(json!({"queryDefinition": definition})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{definition}");
    let error: Value = decode_json(response, 1024).await;
    assert!(
        error["problems"][0]["error"]
            .as_str()
            .unwrap()
            .contains(problem),
        "{error}"
    );
}

pub(super) async fn result(engine: &Engine, id: &str, limit: Option<usize>, flush: bool) -> Value {
    let options = json!({"rowLimit": limit, "flushResult": flush});
    let (status, body) = get_json(engine, &format!("/result/{id}"), Some(options)).await;
    assert_eq!(status, StatusCode::OK);
    body
}

pub(super) fn runtime() -> Runtime {
    Builder::new_current_thread().enable_all().build().unwrap()
}

pub(super) const FIRST_IMPORT_ROWS: usize = PAGE_SIZE + 2;
pub(super) const TOTAL_IMPORTED_ROWS: usize = FIRST_IMPORT_ROWS + 2;

pub(super) async fn import_people_in_two_files(dir: &TestDir, engine: &Engine) -> String {
    let table_id = engine.create_table(schema()).await.unwrap();
    let mut csv = String::from("name,id,extra\n\"Jan, \"\"J.\"\"\nKowalski\",0,ignored\n");
    for id in 1..FIRST_IMPORT_ROWS {
        writeln!(csv, "Person {id},{id},ignored").unwrap();
    }
    run_query(engine, copy(&dir.csv("people.csv", &csv), true)).await;

    csv.clear();
    for id in FIRST_IMPORT_ROWS..TOTAL_IMPORTED_ROWS {
        writeln!(csv, "{id},Person {id}").unwrap();
    }
    run_query(engine, copy(&dir.csv("tail.csv", csv), false)).await;
    table_id
}

pub(super) fn assert_people_rows(ids: &[Value], names: &[Value], count: usize) {
    assert_eq!(ids.len(), count);
    assert_eq!(names.len(), count);
    let mut seen = HashSet::new();
    for (id, name) in ids.iter().zip(names) {
        let id = usize::try_from(id.as_u64().unwrap()).unwrap();
        assert!(id < TOTAL_IMPORTED_ROWS, "unexpected id {id}");
        assert!(seen.insert(id), "duplicate id {id}");
        if id == 0 {
            assert_eq!(name, "Jan, \"J.\"\nKowalski");
        } else {
            assert_eq!(name, &format!("Person {id}"));
        }
    }
}
