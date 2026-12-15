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
        tracing::error!("database error: {e}");
        Self::internal("internal error")
    }
}

/// Postgres aborted the transaction to break a deadlock or a serialization conflict: nothing
/// of that transaction was written. Only callers that know the whole operation was that one
/// transaction may retry on it.
pub fn is_transaction_conflict(e: &sqlx::Error) -> bool {
    let code = e.as_database_error().and_then(|d| d.code());
    matches!(code.as_deref(), Some("40P01") | Some("40001"))
}

/// An error from a step that may be a database error worth inspecting before it becomes an
/// API error (see `is_transaction_conflict`).
pub enum StepError {
    Db(sqlx::Error),
    Api(ApiError),
}

impl From<sqlx::Error> for StepError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl From<ApiError> for StepError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<StepError> for ApiError {
    fn from(e: StepError) -> Self {
        match e {
            StepError::Db(e) => e.into(),
            StepError::Api(e) => e,
        }
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!("io error: {e}");
        Self::internal("internal error")
    }
}
