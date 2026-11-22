//! API errors: an HTTP status plus `{"error": "..."}`.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use std::io;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn not_found(message: String) -> Self {
        ApiError { status: StatusCode::NOT_FOUND, message }
    }
    pub fn bad_request(message: String) -> Self {
        ApiError { status: StatusCode::BAD_REQUEST, message }
    }
    pub fn conflict(message: String) -> Self {
        ApiError { status: StatusCode::CONFLICT, message }
    }
    pub fn too_many(message: String) -> Self {
        ApiError { status: StatusCode::TOO_MANY_REQUESTS, message }
    }
    pub fn too_large(message: String) -> Self {
        ApiError { status: StatusCode::PAYLOAD_TOO_LARGE, message }
    }
    pub fn internal(message: String) -> Self {
        ApiError { status: StatusCode::INTERNAL_SERVER_ERROR, message }
    }
}

impl From<io::Error> for ApiError {
    fn from(e: io::Error) -> Self {
        ApiError::internal(e.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(serde_json::json!({"error": self.message}))).into_response()
    }
}
