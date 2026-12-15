use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }

    pub fn unauthorized() -> Self {
        Self(StatusCode::UNAUTHORIZED, "not signed in".into())
    }

    pub fn forbidden() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "you don't have access to that".into(),
        )
    }

    pub fn too_many_requests() -> Self {
        Self(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts, please try again later".into(),
        )
    }

    pub fn busy() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "the server is busy, please try again in a moment".into(),
        )
    }

    pub fn not_found() -> Self {
        Self(StatusCode::NOT_FOUND, "not found".into())
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        // Postgres aborted the transaction to break a deadlock or a serialization conflict:
        // nothing was written, and running it again normally succeeds.
        let code = e.as_database_error().and_then(|d| d.code()).map(|c| c.into_owned());
        if matches!(code.as_deref(), Some("40P01") | Some("40001")) {
            tracing::warn!("database conflict, retryable: {e}");
            return Self::busy();
        }
        tracing::error!("database error: {e}");
        Self::internal("internal error")
    }
}

impl ApiError {
    /// True for errors where repeating the whole request is safe and likely to work.
    pub fn is_retryable(&self) -> bool {
        self.0 == StatusCode::SERVICE_UNAVAILABLE
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!("io error: {e}");
        Self::internal("internal error")
    }
}
