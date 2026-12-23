use serde::Serialize;

/// A broken business rule. Serializes to a stable `code` plus details, so that
/// clients can show the message in their own language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Error {
    #[error("{field} is required")]
    Required { field: &'static str },
    #[error("{field} is not used by this stock owner")]
    NotUsed { field: &'static str },
    #[error("{field} is too long or contains control characters")]
    InvalidText { field: &'static str },
    #[error("quantity must be between 1 and 1000000000")]
    InvalidQuantity,
    #[error("invalid setting {setting}: {problem}")]
    InvalidSetting {
        setting: &'static str,
        problem: &'static str,
    },
    #[error("location code {location} is invalid: {problem}")]
    InvalidLocation { location: String, problem: String },
    #[error("source and destination are the same location")]
    SameLocation,
    #[error("requested {requested}, but only {available} available")]
    InsufficientStock { requested: i64, available: i64 },
}
