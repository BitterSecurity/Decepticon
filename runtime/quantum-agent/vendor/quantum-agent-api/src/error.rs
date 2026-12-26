//! API errors: an HTTP status and a `{"detail": …}` body, as the reference server answers.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::meta::DbError;

/// An error answered as `{"detail": message}` with `status`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub detail: String,
    /// Extra response headers (an auth handler's `HTTPException(headers=…)`).
    pub headers: Vec<(String, String)>,
    /// The body is `detail` as plain text (Starlette's answer to an unhandled exception).
    pub plain: bool,
    pub db: bool,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        ApiError { status, detail: detail.into(), headers: Vec::new(), plain: false, db: false }
    }

    /// 404 with the given detail.
    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    /// 404 `"Not Found"` (the reference's generic answer).
    pub fn not_found_generic() -> Self {
        Self::not_found("Not Found")
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, detail)
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, detail)
    }

    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "Forbidden")
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, detail)
    }

    /// An exception no handler of the reference's takes: Starlette's plain-text 500.
    pub fn unhandled() -> Self {
        ApiError { plain: true, ..Self::internal("Internal Server Error") }
    }

    /// A database failure (not a pool timeout) inside an operation the reference does in one
    /// step, without the read that failed here, answered with that operation's error; any other
    /// error as it is.
    pub fn as_failure_of(self, detail: impl FnOnce() -> String) -> Self {
        if self.db && self.status == StatusCode::INTERNAL_SERVER_ERROR { ApiError { db: true, ..Self::internal(detail()) } } else { self }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = if self.plain {
            (self.status, self.detail).into_response()
        } else {
            (self.status, axum::Json(json!({ "detail": self.detail }))).into_response()
        };
        for (k, v) in &self.headers {
            if let (Ok(k), Ok(v)) = (axum::http::HeaderName::try_from(k.as_str()), axum::http::HeaderValue::from_str(v)) {
                r.headers_mut().insert(k, v);
            }
        }
        r
    }
}

/// A graph or storage failure as upstream's exception handlers answer it
/// (`errors.app_exception_handlers`): `ValueError` (pydantic's `ValidationError` is one),
/// `InvalidUpdateError` and `EmptyInputError` 400; a checkpointer or store failure as the
/// database error it is ([`DbError`]: 500, 503 with no connection in time); anything else 500.
impl From<quantum_agent::errors::Fail> for ApiError {
    fn from(e: quantum_agent::errors::Fail) -> Self {
        match e.kind() {
            "ValueError" | "ValidationError" | "InvalidUpdateError" | "EmptyInputError" => ApiError::bad_request(e.str_py()),
            "CheckpointSaverError" | "OperationalError" | "PgError" | "StoreError" => DbError::from(e).into(),
            kind => {
                tracing::error!(kind, error = %e.str_py(), "unhandled error");
                ApiError::unhandled()
            }
        }
    }
}

impl From<quantum_agent::checkpoint::value::Error> for ApiError {
    fn from(e: quantum_agent::checkpoint::value::Error) -> Self {
        quantum_agent::errors::Fail::from(e).into()
    }
}

/// Handler result.
pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use quantum_agent::errors::fail;

    use super::ApiError;

    #[test]
    fn a_failure_answers_upstreams_status() {
        let status = |f| ApiError::from(f).status;
        assert_eq!(status(fail("InvalidUpdateError", "Node nope does not exist")), StatusCode::BAD_REQUEST);
        assert_eq!(status(fail("ValueError", "No updates provided")), StatusCode::BAD_REQUEST);
        assert_eq!(status(fail("TypeError", "unsupported operand type(s) for +: 'int' and 'list'")), StatusCode::INTERNAL_SERVER_ERROR);
        let refused = "db error: FATAL: sorry, too many clients already (SQLSTATE 53300)";
        assert_eq!(status(fail("CheckpointSaverError", refused)), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(status(fail("OperationalError", "couldn't get a connection after the pool timeout")), StatusCode::SERVICE_UNAVAILABLE);
        #[cfg(feature = "postgres")]
        assert_eq!(status(fail("CheckpointSaverError", tokio_postgres::Error::__private_api_timeout().to_string())), StatusCode::SERVICE_UNAVAILABLE);
    }
}
