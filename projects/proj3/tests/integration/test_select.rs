use std::fs;

use axum::http::{Method, StatusCode};
use isbd_dbms::format::{
    serialize_to_file, Batch, ColumnBatch, Int64ColumnBatch, VarcharColumnBatch,
};
use isbd_server::query::QueryAccessError;
use serde_json::json;

use super::{
    fixtures::{
        assert_query_rejected, completed, copy, get_json, result, result_path, run_query, schema,
        select, submit_json,
    },
    test_support::{request, TestDir},
};

#[tokio::test(flavor = "current_thread")]
async fn select_rejects_extended_clauses_before_registration() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();

    for (definition, problem) in [
        (
            json!({"tableName": "people", "columnClauses": null}),
            "columnClauses is unsupported",
        ),
        (
            json!({"tableName": "people", "columnClauses": [{"columnName": "id"}]}),
            "columnClauses is unsupported",
        ),
        (
            json!({"tableName": "people", "whereClause": null}),
            "whereClause is unsupported",
        ),
        (
            json!({"tableName": "people", "orderByClause": []}),
            "orderByClause is unsupported",
        ),
        (
            json!({"tableName": "people", "limitClause": {"limit": 1}}),
            "limitClause is unsupported",
        ),
        (
            json!({"columnClauses": [{"columnName": "id"}]}),
            "queryDefinition requires COPY sourceFilepath and destinationTableName or SELECT tableName",
        ),
        (
            json!({"tableName": "missing"}),
            "Unknown table \"missing\"",
        ),
    ] {
        assert_query_rejected(&engine, definition, problem).await;
    }
    assert!(engine.queries().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn select_discards_partial_result_and_can_retry_the_same_snapshot() {
    let dir = TestDir::new();
    let engine = dir.db();
    let table_id = engine.create_table(schema()).await.unwrap();
    let source = dir.csv("people.csv", "1,Jan\n");
    run_query(&engine, copy(&source, false)).await;
    let second = run_query(&engine, copy(&source, false)).await;
    let path = dir.table_path(&table_id).join(format!("{second}-0.isbd"));
    let saved = path.with_extension("saved");
    fs::rename(&path, &saved).unwrap();

    let query = engine.submit(select()).unwrap();
    assert_eq!(completed(&engine, &query).await, "FAILED");
    assert!(engine
        .error(&query)
        .unwrap()
        .contains("Failed to open file"));
    assert!(matches!(
        engine.get_result(&query),
        Err(QueryAccessError::Unavailable)
    ));
    assert!(!result_path(&dir, &query).exists());

    fs::rename(saved, path).unwrap();
    let retry = run_query(&engine, select()).await;
    assert_eq!(
        result(&engine, &retry, None, true).await,
        json!([{"rowCount": 2, "columns": [[1, 1], ["Jan", "Jan"]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn select_rejects_mismatched_isbd_column_types_and_names() {
    let dir = TestDir::new();
    let engine = dir.db();
    let table_id = engine.create_table(schema()).await.unwrap();
    let source = dir.csv("people.csv", "1,Jan\n");
    let import = run_query(&engine, copy(&source, false)).await;
    let path = dir.table_path(&table_id).join(format!("{import}-0.isbd"));

    let wrong_type = Batch {
        columns: vec![
            ColumnBatch::Varchar(VarcharColumnBatch::from_values("id", ["text"])),
            ColumnBatch::Varchar(VarcharColumnBatch::from_values("name", ["Jan"])),
        ],
        num_rows: 1,
    };
    let wrong_name = Batch {
        columns: vec![
            ColumnBatch::Int64(Int64ColumnBatch {
                name: "other".into(),
                values: Vec::new(),
            }),
            ColumnBatch::Varchar(VarcharColumnBatch::from_values(
                "name",
                std::iter::empty::<&str>(),
            )),
        ],
        num_rows: 0,
    };
    for (batch, expected) in [
        (wrong_type, "has type Varchar, expected Int64"),
        (wrong_name, "is named \"other\", expected \"id\""),
    ] {
        serialize_to_file(std::iter::once(Ok(batch)), &path).unwrap();
        let query = submit_json(&engine, json!({"tableName": "people"})).await;
        assert_eq!(completed(&engine, &query).await, "FAILED");
        let (status, error) = get_json(&engine, &format!("/error/{query}"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(error["problems"][0]["error"]
            .as_str()
            .unwrap()
            .contains(expected));
        let response = request(&engine, Method::GET, &format!("/result/{query}"), None).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!result_path(&dir, &query).exists());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn selects_from_different_tables_keep_distinct_results() {
    let dir = TestDir::new();
    let engine = dir.db();
    let mut queries = Vec::new();

    for (table, id, name) in [("people", 1, "Jan"), ("other_people", 2, "Ala")] {
        let mut table_schema = schema();
        table_schema.name = table.into();
        engine.create_table(table_schema).await.unwrap();
        let source = dir.0.join(format!("{table}.csv"));
        fs::write(&source, format!("{id},{name}\n")).unwrap();
        let import = serde_json::from_value(json!({
            "sourceFilepath": source,
            "destinationTableName": table,
        }))
        .unwrap();
        run_query(&engine, import).await;

        let select = serde_json::from_value(json!({"tableName": table})).unwrap();
        let query = run_query(&engine, select).await;
        queries.push((query, id, name));
    }

    for (query, id, name) in queries {
        assert_eq!(
            result(&engine, &query, None, true).await,
            json!([{"rowCount": 1, "columns": [[id], [name]]}])
        );
    }
}
