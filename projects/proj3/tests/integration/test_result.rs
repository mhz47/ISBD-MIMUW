use std::fs;

use axum::{
    body::to_bytes,
    http::{header, Method, StatusCode},
};
use isbd_server::query::Engine;
use serde_json::{json, Value};

use super::{
    fixtures::{copy, get_json, query_info, result, result_path, run_query, schema, select},
    test_support::{request, TestDir},
};

async fn select_one_row(dir: &TestDir, engine: &Engine) -> String {
    engine.create_table(schema()).await.unwrap();
    let source = dir.csv("people.csv", "1,Jan\n");
    run_query(engine, copy(&source, false)).await;
    run_query(engine, select()).await
}

#[tokio::test(flavor = "current_thread")]
async fn wide_result_streams_in_chunks_and_preserves_the_clipped_value() {
    use std::{future::poll_fn, pin::Pin};

    use futures_core::Stream;

    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();
    let value = "🙂,\\\"\n".repeat(24_000);
    let escaped = value.replace('"', "\"\"");
    let source = dir.csv("people.csv", format!("1,\"{escaped}\"\r\n2,tail\r\n"));
    run_query(&engine, copy(&source, false)).await;
    let query = run_query(&engine, select()).await;

    let endpoint = format!("/result/{query}");
    for (options, expected) in [
        (
            None,
            json!([{"rowCount": 2, "columns": [[1, 2], [&value, "tail"]]}]),
        ),
        (
            Some(json!({"rowLimit": 1, "flushResult": true})),
            json!([{"rowCount": 1, "columns": [[1], [&value]]}]),
        ),
    ] {
        let response = request(&engine, Method::GET, &endpoint, options).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
            let chunk = chunk.unwrap();
            assert!(chunk.len() <= 64 * 1024, "received {} bytes", chunk.len());
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
    assert_eq!(
        get_json(&engine, &endpoint, None).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test(flavor = "current_thread")]
async fn selects_after_completion_materialize_and_flush_independently() {
    let dir = TestDir::new();
    let engine = dir.db();
    let first = select_one_row(&dir, &engine).await;
    let second = run_query(&engine, select()).await;
    assert!(result_path(&dir, &first).exists());
    assert!(result_path(&dir, &second).exists());

    let expected = json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}]);
    assert_eq!(result(&engine, &first, None, true).await, expected);
    assert_eq!(query_info(&engine, &first)["isResultAvailable"], false);
    assert_eq!(query_info(&engine, &second)["isResultAvailable"], true);
    assert!(!result_path(&dir, &first).exists());
    assert_eq!(result(&engine, &second, None, true).await, expected);
    assert!(!result_path(&dir, &second).exists());
}

#[tokio::test(flavor = "current_thread")]
async fn flush_result_can_retry_failed_open_and_is_claimed_once() {
    let dir = TestDir::new();
    let engine = dir.db();
    let query = select_one_row(&dir, &engine).await;
    let path = result_path(&dir, &query);
    let saved = path.with_extension("saved");
    fs::rename(&path, &saved).unwrap();
    let endpoint = format!("/result/{query}");
    let status_endpoint = format!("/query/{query}");
    let (status, info) = get_json(&engine, &status_endpoint, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["status"], "COMPLETED");
    assert_eq!(info["isResultAvailable"], true);

    let flush = || get_json(&engine, &endpoint, Some(json!({"flushResult": true})));
    let (status, error) = flush().await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(error["message"].is_string(), "{error}");
    assert_eq!(
        get_json(&engine, &status_endpoint, None).await,
        (StatusCode::OK, info)
    );

    fs::rename(saved, &path).unwrap();
    let (first, second) = tokio::join!(flush(), flush());
    let (success, rejected) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(
        success,
        (
            StatusCode::OK,
            json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}])
        )
    );
    assert_eq!(rejected.0, StatusCode::BAD_REQUEST);
    assert_eq!(query_info(&engine, &query)["isResultAvailable"], false);
    assert!(!path.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn result_allows_only_get() {
    let dir = TestDir::new();
    let engine = dir.db();
    let query = select_one_row(&dir, &engine).await;
    let endpoint = format!("/result/{query}");
    for method in [Method::HEAD, Method::POST] {
        let response = request(
            &engine,
            method,
            &endpoint,
            Some(json!({"flushResult": true})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET");
    }
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn get_body_remains_readable_while_another_request_flushes_result() {
    let dir = TestDir::new();
    let engine = dir.db();
    let query = select_one_row(&dir, &engine).await;
    let endpoint = format!("/result/{query}");
    let path = result_path(&dir, &query);

    let earlier = request(&engine, Method::GET, &endpoint, None).await;
    assert_eq!(earlier.status(), StatusCode::OK);
    let flushed = result(&engine, &query, None, true).await;
    assert_eq!(flushed, json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}]));
    assert_eq!(
        get_json(&engine, &endpoint, None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(path.exists());

    let bytes = to_bytes(earlier.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), flushed);
    assert!(!path.exists());
}
