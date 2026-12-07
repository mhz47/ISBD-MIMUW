use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use serde_json::{json, Value};

use super::{
    fixtures::{
        assert_query_rejected, completed, get_json, query_info, result, run_query, schema, select,
        submit_json,
    },
    test_support::{decode_json, request, request_with_body, TestDir},
};

fn padded_json(value: Value, size: usize) -> Body {
    let mut body = serde_json::to_vec(&value).unwrap();
    assert!(body.len() <= size);
    body.resize(size, b' ');
    Body::from(body)
}

#[tokio::test(flavor = "current_thread")]
async fn table_and_query_accept_exactly_eight_mib() {
    const LIMIT: usize = 8 * 1024 * 1024;
    let dir = TestDir::new();
    let engine = dir.db();
    let column = "x".repeat(2 * 1024 * 1024);
    let schema = json!({"name": "people", "columns": [{"name": column, "type": "INT64"}]});
    let response =
        request_with_body(&engine, Method::PUT, "/table", padded_json(schema, LIMIT)).await;
    assert_eq!(response.status(), StatusCode::OK);

    let source = dir.csv("people.csv", "42\n");
    let copy = json!({"queryDefinition": {
        "sourceFilepath": source,
        "destinationTableName": "people",
        "destinationColumns": [column],
    }});
    let response =
        request_with_body(&engine, Method::POST, "/query", padded_json(copy, LIMIT)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let import: String = decode_json(response, 1024).await;
    assert_eq!(completed(&engine, &import).await, "COMPLETED");

    let query = run_query(&engine, select()).await;
    let options = padded_json(json!({"rowLimit": 1}), 2 * 1024 * 1024 + 1);
    let response =
        request_with_body(&engine, Method::GET, &format!("/result/{query}"), options).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 1, "columns": [[42]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn table_and_query_reject_requests_over_eight_mib() {
    let dir = TestDir::new();
    let engine = dir.db();

    for (method, path, request_body) in [
        (
            Method::PUT,
            "/table",
            serde_json::to_value(schema()).unwrap(),
        ),
        (
            Method::POST,
            "/query",
            json!({"queryDefinition": {"tableName": "people"}}),
        ),
    ] {
        let body = padded_json(request_body, 8 * 1024 * 1024 + 1);
        let response = request_with_body(&engine, method, path, body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        let error: Value = decode_json(response, 1024).await;
        assert_eq!(
            error,
            json!({"problems": [{"error": "Request body exceeds 8388608 bytes"}]})
        );
    }
    assert!(engine.tables().is_empty());
    assert!(engine.queries().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn table_and_query_report_bad_request_for_invalid_json_or_schema() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();

    for (method, path, body) in [
        (Method::PUT, "/table", "{"),
        (Method::PUT, "/table", "{}"),
        (
            Method::PUT,
            "/table",
            r#"{"name":"other","columns":[{"name":"id","type":"INT64"}]} {}"#,
        ),
        (
            Method::PUT,
            "/table",
            r#"["other",[{"name":"id","type":"INT64"}]]"#,
        ),
        (
            Method::PUT,
            "/table",
            r#"{"name":"other","columns":[["id","INT64"]]}"#,
        ),
        (Method::POST, "/query", "{"),
        (Method::POST, "/query", "{}"),
        (
            Method::POST,
            "/query",
            r#"{"queryDefinition":{"tableName":"people"}} x"#,
        ),
        (Method::POST, "/query", r#"[{"tableName":"people"}]"#),
    ] {
        let response = request_with_body(&engine, method, path, Body::from(body)).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "{path} {body:?}"
        );
        let error: Value = decode_json(response, 1024).await;
        assert!(error["problems"][0]["error"].is_string(), "{error}");
    }
    assert_eq!(engine.tables().len(), 1);
    assert!(engine.queries().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn put_accepts_additional_properties() {
    let dir = TestDir::new();
    let engine = dir.db();
    let schema = json!({"name":"people", "columns":[{"name":"value", "type":"VARCHAR"}]});
    let mut body = schema.clone();
    body["description"] = json!("table comment");
    body["columns"][0]["description"] = json!("column comment");

    let response = request(&engine, Method::PUT, "/table", Some(body)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let id: String = decode_json(response, 1024).await;
    assert_eq!(
        get_json(&engine, &format!("/table/{id}"), None).await,
        (StatusCode::OK, schema)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn put_accepts_only_openapi_column_types() {
    let dir = TestDir::new();
    let engine = dir.db();

    for (column_type, problem) in [
        (json!("BOOLEAN"), "active"),
        (json!("INT32"), "INT32"),
        (json!({"INT64": null}), "expected a string"),
    ] {
        let schema = json!({
            "name": "people",
            "columns": [{"name": "id", "type": "INT64"}, {"name": "active", "type": column_type}],
        });
        let response = request(&engine, Method::PUT, "/table", Some(schema)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{column_type}");
        let body: Value = decode_json(response, 1024).await;
        let error = body["problems"][0]["error"].as_str().unwrap();
        assert!(error.contains(problem), "{error}");
    }
    assert_eq!(
        get_json(&engine, "/tables", None).await,
        (StatusCode::OK, json!([]))
    );
    assert!(!dir.0.join("db/catalog.json").exists());

    let schema = json!({
        "name": "people",
        "columns": [{"name": "id", "type": "INT64"}, {"name": "", "type": "VARCHAR"}],
    });
    let response = request(&engine, Method::PUT, "/table", Some(schema.clone())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let id: String = decode_json(response, 1024).await;
    assert_eq!(
        get_json(&engine, &format!("/table/{id}"), None).await,
        (StatusCode::OK, schema)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn query_and_result_requests_accept_additional_properties() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();
    let source = dir.csv("people.csv", "1,Jan\n");
    let copy_definition = json!({"sourceFilepath": source, "destinationTableName": "people"});
    let mut copy_with_context = copy_definition.clone();
    copy_with_context["tableName"] = json!("other_table");
    copy_with_context["columnClauses"] = Value::Null;
    copy_with_context["limitClause"] = json!({"limit": -1});
    copy_with_context["clientContext"] = json!({"traceId": "review"});
    let response = request(
        &engine,
        Method::POST,
        "/query",
        Some(json!({"queryDefinition": copy_with_context})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let import: String = decode_json(response, 1024).await;
    assert_eq!(completed(&engine, &import).await, "COMPLETED");
    assert_eq!(
        query_info(&engine, &import)["queryDefinition"],
        copy_definition
    );

    let response = request(
        &engine,
        Method::POST,
        "/query",
        Some(json!({
            "queryDefinition": {"tableName": "people", "clientContext": {"traceId": "review"}},
            "clientContext": "review",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let query: String = decode_json(response, 1024).await;
    assert_eq!(completed(&engine, &query).await, "COMPLETED");
    assert_eq!(
        query_info(&engine, &query)["queryDefinition"],
        json!({"tableName": "people"})
    );
    assert_eq!(
        result(&engine, &query, None, false).await,
        json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}])
    );

    let endpoint = format!("/result/{query}");
    for options in [None, Some(json!({})), Some(Value::Null)] {
        assert_eq!(
            get_json(&engine, &endpoint, options).await,
            (
                StatusCode::OK,
                json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}])
            )
        );
    }
    for options in [
        json!([0, true]),
        json!({"rowLimit": -1, "flushResult": true}),
    ] {
        let (status, error) = get_json(&engine, &endpoint, Some(options)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["message"].is_string(), "{error}");
    }
    for flush in [false, true] {
        assert_eq!(
            get_json(
                &engine,
                &endpoint,
                Some(json!({"rowLimit": 0, "flushResult": flush, "clientContext": "review"})),
            )
            .await,
            (StatusCode::OK, json!([{"rowCount": 0, "columns": []}]))
        );
    }
    assert_eq!(
        get_json(&engine, &endpoint, None).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test(flavor = "current_thread")]
async fn query_definition_requires_fields_for_one_variant() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();
    let source = dir.0.join("people.csv");

    for (definition, problem) in [
        (json!({"clientContext": "review"}), "requires COPY"),
        (
            json!({"tableName": null, "clientContext": "review"}),
            "expected a string",
        ),
        (
            json!({"sourceFilepath": source, "clientContext": "review"}),
            "destinationTableName",
        ),
        (
            json!({"destinationTableName": "people", "clientContext": "review"}),
            "sourceFilepath",
        ),
        (
            json!({"sourceFilepath": 42, "destinationTableName": "people"}),
            "expected a string",
        ),
        (
            json!({
                "sourceFilepath": source, "destinationTableName": "people",
                "destinationColumns": null,
            }),
            "expected a sequence",
        ),
        (
            json!({
                "sourceFilepath": source, "destinationTableName": "people",
                "destinationColumns": ["id", null, "name"],
            }),
            "expected a string",
        ),
        (
            json!({"tableName": "people", "limitClause": {"limit": 1}}),
            "limitClause is unsupported",
        ),
        (
            json!({
                "sourceFilepath": source, "destinationTableName": "people",
                "columnClauses": [{"tableName": "people", "columnName": "id"}],
            }),
            "both COPY and SELECT",
        ),
        (
            json!({
                "sourceFilepath": source, "destinationTableName": "people",
                "columnClauses": [],
            }),
            "both COPY and SELECT",
        ),
        (
            json!({
                "sourceFilepath": source, "destinationTableName": "people",
                "tableName": "people", "doesCsvContainHeader": "true",
            }),
            "expected a boolean",
        ),
        (
            json!({
                "sourceFilepath": source, "destinationTableName": "people",
                "doesCsvContainHeader": null,
            }),
            "expected a boolean",
        ),
    ] {
        assert_query_rejected(&engine, definition, problem).await;
    }
    assert!(engine.queries().is_empty());

    for (definition, expected) in [
        (
            json!({"tableName": "people", "sourceFilepath": source}),
            json!({"tableName": "people"}),
        ),
        (
            json!({"tableName": "people", "sourceFilepath": null}),
            json!({"tableName": "people"}),
        ),
        (
            json!({"tableName": "people", "destinationTableName": "other_table"}),
            json!({"tableName": "people"}),
        ),
    ] {
        let id = submit_json(&engine, definition).await;
        assert_eq!(completed(&engine, &id).await, "COMPLETED");
        let (status, query) = get_json(&engine, &format!("/query/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(query["queryDefinition"], expected);
    }
}
