use serde::Serialize;

use crate::Step;

/// A broken business rule. Serializes to a stable `code` plus details, so that
/// clients can show the message in their own language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error, schemars::JsonSchema)]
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
    #[error("not enough stock: {}", list(lines))]
    NotEnoughStock { lines: Vec<Shortage> },
    #[error("line {line}: this stock owner has no material {material}")]
    UnknownMaterial { line: i32, material: String },
    #[error("the material has no unit {unit}")]
    UnknownUnit { unit: String },
    #[error("{} comes first", step.name())]
    StepMissing { step: Step },
    #[error("place {location} is taken by a pallet standing there")]
    PlaceTaken { location: String },
    #[error("this order needs exactly the batch it names")]
    WrongBatch,
    #[error("these goods are past their expiry date")]
    Expired,
    #[error("a pallet can be in one place only")]
    PalletElsewhere,
    #[error(
        "line {line}: {issued} of {ordered} picked, and this stock owner allows no partial issue"
    )]
    PartialIssue {
        line: i32,
        ordered: i64,
        issued: i64,
    },
    #[error("line {line}: {serials} serial numbers scanned for {issued} pieces")]
    SerialCount {
        line: i32,
        issued: i64,
        serials: i64,
    },
    #[error("serial number {serial} is already used")]
    SerialUsed { serial: String },
    #[error("this stock owner's serial numbers are scanned by somebody else")]
    WrongScanner,
    #[error("row {row}: {problem}")]
    BadRow { row: i32, problem: String },
    #[error("found no column for the {column}")]
    NoColumn { column: &'static str },
    #[error("the goods of these orders are missing and there are no others: {}", orders.join(", "))]
    PromisedGoodsMissing { orders: Vec<String> },
    #[error("pallet {hu} stands on {location} in the system; count that location too")]
    PalletCountedElsewhere { hu: String, location: String },
    #[error("{problem}")]
    NotPossible { problem: &'static str },
}

/// An order line the warehouse cannot serve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Shortage {
    pub line: i32,
    pub material: String,
    pub batch: Option<String>,
    pub requested: i64,
    pub available: i64,
}

fn list(lines: &[Shortage]) -> String {
    let line = |s: &Shortage| {
        let batch = s.batch.as_ref().map(|b| format!(" batch {b}"));
        let batch = batch.unwrap_or_default();
        format!(
            "line {} {}{batch}: requested {}, available {}",
            s.line, s.material, s.requested, s.available
        )
    };
    lines.iter().map(line).collect::<Vec<_>>().join("; ")
}
