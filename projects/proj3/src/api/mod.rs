use std::time::Instant;

use axum::{
    body::{Body, Bytes},
    extract::{rejection::BytesRejection, DefaultBodyLimit, Path, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::{de::IntoDeserializer, Deserialize, Deserializer, Serialize};

use crate::{
    catalog::{Column, CreateError, LogicalColumnType, TableSchema, TableSummary},
    json::JsonObject,
    query::{Engine, QueryAccessError, QueryDefinition, QueryInfo, QuerySummary, SubmitError},
};

mod json_body;

use self::json_body::read_json;

const MAX_REQUEST_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
struct ApiState {
    engine: Engine,
    started_at: Instant,
}

pub fn router(engine: Engine) -> Router {
    Router::new()
        .route("/tables", get(get_tables))
        .route("/table", put(create_table).layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES)))
        .route("/table/:id", get(get_table).delete(delete_table))
        .route("/queries", get(get_queries))
        .route("/query", post(submit_query).layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES)))
        .route("/query/:id", get(get_query))
        .route("/result/:id", {
            let method_not_allowed =
                || async { (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]) };
            // Axum routes HEAD to GET by default.
            get(get_result)
                .head(method_not_allowed)
                .fallback(method_not_allowed)
        })
        .route("/error/:id", get(get_error))
        .route("/system/info", get(system_info))
        .with_state(ApiState { engine, started_at: Instant::now() })
}

async fn get_tables(State(state): State<ApiState>) -> Json<Vec<TableSummary>> {
    Json(state.engine.tables())
}

async fn get_table(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<TableSchema>, ApiError> {
    state
        .engine
        .table(&id)
        .map(Json)
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, "Unknown table ID"))
}

#[derive(Deserialize)]
struct CreateTableRequest {
    name: String,
    columns: Vec<JsonObject<CreateColumnRequest>>,
}

#[derive(Deserialize)]
struct CreateColumnRequest {
    name: String,
    #[serde(rename = "type", deserialize_with = "deserialize_column_type")]
    column_type: LogicalColumnType,
}

fn deserialize_column_type<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<LogicalColumnType, D::Error> {
    let name = String::deserialize(deserializer)?;
    LogicalColumnType::deserialize(name.into_deserializer())
}

async fn create_table(
    State(state): State<ApiState>,
    request: Request,
) -> Result<Json<String>, ApiError> {
    let CreateTableRequest { name, columns } = read_json(request).await?;
    let schema = TableSchema {
        name,
        columns: columns
            .into_iter()
            .map(
                |JsonObject(CreateColumnRequest { name, column_type })| Column {
                    name,
                    column_type,
                },
            )
            .collect(),
    };
    match state.engine.create_table(schema).await {
        Ok(id) => Ok(Json(id)),
        Err(CreateError::InvalidSchema(reason)) => Err(ApiError::bad_request(reason)),
        Err(CreateError::Storage(reason)) => Err(ApiError::internal(reason)),
    }
}

async fn delete_table(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let deleted = state
        .engine
        .delete_table(&id)
        .await
        .map_err(ApiError::internal)?;
    if deleted {
        Ok(StatusCode::OK)
    } else {
        Err(ApiError::message(StatusCode::NOT_FOUND, "Unknown table ID"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueryRequest {
    query_definition: QueryDefinition,
}

async fn submit_query(
    State(state): State<ApiState>,
    request: Request,
) -> Result<Json<String>, ApiError> {
    let QueryRequest { query_definition } = read_json(request).await?;
    match state.engine.submit(query_definition) {
        Ok(id) => Ok(Json(id)),
        Err(SubmitError::InvalidQuery(reason)) => Err(ApiError::bad_request(reason)),
        Err(SubmitError::IdCollision) => Err(ApiError::internal("Query ID collision")),
    }
}

async fn get_queries(State(state): State<ApiState>) -> Json<Vec<QuerySummary>> {
    Json(state.engine.queries())
}

async fn get_query(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<QueryInfo>, ApiError> {
    state
        .engine
        .query(&id)
        .map(Json)
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, "Unknown query ID"))
}

async fn get_error(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Problems>, ApiError> {
    let reason = state
        .engine
        .error(&id)
        .map_err(|err| ApiError::query_access(err, "Query error is unavailable"))?;
    Ok(Json(Problems::from_reason(reason)))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResultOptions {
    row_limit: Option<i32>,
    #[serde(default)]
    flush_result: bool,
}

async fn get_result(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let body = body.map_err(|err| ApiError::message(StatusCode::BAD_REQUEST, err.body_text()))?;
    let options = if body.is_empty() {
        ResultOptions::default()
    } else {
        serde_json::from_slice::<Option<JsonObject<ResultOptions>>>(&body)
            .map_err(|err| ApiError::message(StatusCode::BAD_REQUEST, err.to_string()))?
            .map(|JsonObject(options)| options)
            .unwrap_or_default()
    };
    let row_limit = options
        .row_limit
        .map(usize::try_from)
        .transpose()
        .map_err(|_| ApiError::message(StatusCode::BAD_REQUEST, "rowLimit must be nonnegative"))?;
    let unavailable = |err| ApiError::query_access(err, "Query result is unavailable");
    let result = state.engine.get_result(&id).map_err(unavailable)?;
    // Open before claiming the flush so an open failure leaves the result retryable.
    let stream = result
        .stream_json(row_limit)
        .await
        .map_err(ApiError::internal)?;
    if options.flush_result {
        state.engine.take_result(&id).map_err(unavailable)?;
    }
    Ok((
        [(header::CONTENT_TYPE, "application/json")],
        Body::from_stream(stream),
    ).into_response())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SystemInfo {
    version: &'static str,
    author: &'static str,
    interface_version: &'static str,
    uptime: u64,
}

async fn system_info(State(state): State<ApiState>) -> Json<SystemInfo> {
    Json(SystemInfo {
        version: env!("CARGO_PKG_VERSION"),
        author: env!("CARGO_PKG_AUTHORS"),
        interface_version: "1.0.0",
        uptime: state.started_at.elapsed().as_secs(),
    })
}

#[derive(Serialize)]
struct Problems {
    problems: [Problem; 1],
}

impl Problems {
    fn from_reason(error: String) -> Self {
        Self { problems: [Problem { error }] }
    }
}

#[derive(Serialize)]
struct Problem {
    error: String,
}

#[derive(Serialize)]
struct Message {
    message: String,
}

enum ApiError {
    Problems(StatusCode, Problems),
    Message(StatusCode, Message),
}

impl ApiError {
    fn bad_request(reason: String) -> Self {
        Self::Problems(StatusCode::BAD_REQUEST, Problems::from_reason(reason))
    }

    fn json_body_rejection(err: BytesRejection) -> Self {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Self::Problems(
                StatusCode::BAD_REQUEST,
                Problems::from_reason(format!(
                    "Request body exceeds {MAX_REQUEST_BODY_BYTES} bytes"
                )),
            )
        } else {
            Self::bad_request(err.body_text())
        }
    }

    fn message(status: StatusCode, message: impl Into<String>) -> Self {
        Self::Message(
            status,
            Message { message: message.into() },
        )
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        Self::message(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
    }

    fn query_access(err: QueryAccessError, unavailable: &str) -> Self {
        match err {
            QueryAccessError::NotFound => Self::message(StatusCode::NOT_FOUND, "Unknown query ID"),
            QueryAccessError::Unavailable => Self::message(StatusCode::BAD_REQUEST, unavailable),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Problems(status, problems) => (status, Json(problems)).into_response(),
            Self::Message(status, message) => (status, Json(message)).into_response(),
        }
    }
}
