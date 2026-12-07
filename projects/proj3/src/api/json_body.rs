use axum::{
    body::Bytes,
    extract::{FromRequest, Request},
    http::header,
};
use serde::de::DeserializeOwned;

use crate::json::JsonObject;

use super::ApiError;

pub(super) async fn read_json<T: DeserializeOwned>(request: Request) -> Result<T, ApiError> {
    let is_json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .is_some_and(|media_type| {
            media_type.type_() == mime::APPLICATION
                && (media_type.subtype() == mime::JSON || media_type.suffix() == Some(mime::JSON))
        });
    if !is_json {
        return Err(ApiError::bad_request(
            "Expected request with `Content-Type: application/json`".into(),
        ));
    }

    let body = Bytes::from_request(request, &())
        .await
        .map_err(ApiError::json_body_rejection)?;
    // from_slice checks that the entire body is a single JSON document.
    let JsonObject(value) =
        serde_json::from_slice(&body).map_err(|err| ApiError::bad_request(err.to_string()))?;
    Ok(value)
}
