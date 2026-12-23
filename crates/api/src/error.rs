use axum::{
    extract::rejection::JsonRejection,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use stowra_db::DbError;
use stowra_domain::Error;

pub enum ApiError {
    Unauthorized,
    Forbidden,
    Internal,
    BadJson(JsonRejection),
    Db(DbError),
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self::BadJson(rejection)
    }
}

impl From<DbError> for ApiError {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self::Db(error.into())
    }
}

/// `{"code": "...", "message": "..."}`; broken rules add their details.
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let simple = |status, code: &str, message: String| {
            (status, json!({ "code": code, "message": message }))
        };
        let (status, body): (StatusCode, Value) = match self {
            Self::Unauthorized => simple(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "missing or wrong token, login or password".into(),
            ),
            Self::Forbidden => simple(
                StatusCode::FORBIDDEN,
                "forbidden",
                "you have no right to do this".into(),
            ),
            Self::Internal => simple(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal error".into(),
            ),
            Self::BadJson(rejection) => {
                simple(rejection.status(), "bad_request", rejection.body_text())
            }
            Self::Db(DbError::Rule(rule)) => {
                let status = match rule {
                    Error::InsufficientStock { .. }
                    | Error::NotEnoughStock { .. }
                    | Error::PalletElsewhere
                    | Error::PlaceTaken { .. }
                    | Error::StepMissing { .. }
                    | Error::PalletCountedElsewhere { .. }
                    | Error::PromisedGoodsMissing { .. }
                    | Error::PartialIssue { .. }
                    | Error::SerialCount { .. }
                    | Error::SerialUsed { .. }
                    | Error::NotPossible { .. } => StatusCode::CONFLICT,
                    _ => StatusCode::UNPROCESSABLE_ENTITY,
                };
                let mut body = json!(rule);
                body["message"] = rule.to_string().into();
                (status, body)
            }
            Self::Db(error @ DbError::NotFound(_)) => {
                simple(StatusCode::NOT_FOUND, "not_found", error.to_string())
            }
            Self::Db(error @ DbError::AlreadyExists(_)) => {
                simple(StatusCode::CONFLICT, "already_exists", error.to_string())
            }
            Self::Db(error @ DbError::Busy) => {
                simple(StatusCode::SERVICE_UNAVAILABLE, "busy", error.to_string())
            }
            Self::Db(DbError::Sqlx(error)) => {
                eprintln!("database error: {error}");
                simple(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error".into(),
                )
            }
        };
        (status, axum::Json(body)).into_response()
    }
}
