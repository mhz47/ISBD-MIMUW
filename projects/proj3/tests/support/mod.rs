use std::{fs, path::PathBuf, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{Method, Request},
    response::Response,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::time::{sleep, timeout};
use tower::ServiceExt;

use crate::{api::router, catalog::new_id, query::Engine};

pub(super) const TEST_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct TestDir(pub PathBuf);

impl TestDir {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("isbd-test-{}", new_id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub(super) fn db(&self) -> Engine {
        Engine::open(self.0.join("db")).unwrap()
    }

    pub(super) fn table_path(&self, id: &str) -> PathBuf {
        self.0.join("db/tables").join(id)
    }

    pub(super) fn csv(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn wait_for<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    timeout(TEST_TIMEOUT, async {
        loop {
            if let Some(value) = ready() {
                return value;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("query or cleanup did not finish")
}

pub(super) async fn request(
    engine: &Engine,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Response {
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    request_with_body(engine, method, path, body).await
}

pub(super) async fn request_with_body(
    engine: &Engine,
    method: Method,
    path: &str,
    body: Body,
) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    router(engine.clone()).oneshot(request).await.unwrap()
}

pub(super) async fn decode_json<T: DeserializeOwned>(response: Response, limit: usize) -> T {
    let bytes = to_bytes(response.into_body(), limit).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
