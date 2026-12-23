//! Stock counts.

use axum::{
    Router,
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use stowra_db::*;
use stowra_domain::*;

use crate::{Answer, App, Created, Json, auth::Tenant, created, error::ApiError};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/warehouses/{id}/counts", post(open_count))
        .route("/v1/counts/{id}", get(get_count))
        .route("/v1/counts/{id}/places", post(count_place))
        .route("/v1/counts/{id}/close", post(close_count))
        .route("/v1/counts/{id}/differences.csv", get(differences))
}

async fn open_count(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewCount>,
) -> Created<CountView> {
    let id = app.db.open_count(org, warehouse, &body).await?;
    created(app.db.count(org, id).await?)
}

async fn get_count(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(count): Path<CountId>,
) -> Answer<CountView> {
    Ok(axum::Json(app.db.count(org, count).await?))
}

async fn count_place(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(count): Path<CountId>,
    Json(body): Json<CountedPlace>,
) -> Answer<CountView> {
    app.db.count_place(org, count, &body).await?;
    Ok(axum::Json(app.db.count(org, count).await?))
}

async fn close_count(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(count): Path<CountId>,
) -> Answer<CountView> {
    app.db.close_count(org, count).await?;
    Ok(axum::Json(app.db.count(org, count).await?))
}

/// The lines that are not right, as a file for a spreadsheet.
async fn differences(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(count): Path<CountId>,
) -> Result<Response, ApiError> {
    let count = app.db.count(org, count).await?;
    let csv = differences_csv(&count.lines);
    let headers = [
        (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename=\"count-{}-differences.csv\"",
                count.number
            ),
        ),
    ];
    Ok((headers, csv).into_response())
}

fn differences_csv(lines: &[CountLineView]) -> String {
    let mut rows = vec![
        [
            "location",
            "material",
            "pallet",
            "batch",
            "expiry",
            "expected",
            "counted",
            "difference",
            "serials already issued",
            "serials missing",
        ]
        .map(str::to_owned),
    ];
    for line in lines.iter().filter(|line| !line.is_right()) {
        let text = |value: &Option<String>| safe_cell(value.as_deref().unwrap_or_default());
        rows.push([
            safe_cell(&line.location_code),
            safe_cell(&line.material_code),
            text(&line.hu),
            text(&line.batch),
            line.expiry.map(|d| d.to_string()).unwrap_or_default(),
            line.expected.to_string(),
            line.counted.to_string(),
            line.difference.to_string(),
            safe_cell(&line.issued_serials.join(" ")),
            safe_cell(&line.missing_serials.join(" ")),
        ]);
    }
    let mut writer = csv::Writer::from_writer(vec![]);
    for row in rows {
        // Writing to memory cannot fail.
        let _ = writer.write_record(row);
    }
    let bytes = writer.into_inner().unwrap_or_default();
    // The mark makes Excel read the file as UTF-8.
    format!("\u{feff}{}", String::from_utf8_lossy(&bytes))
}

/// Text that a spreadsheet would run as a formula gets a leading quote.
fn safe_cell(text: &str) -> String {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_has_only_differences_and_no_formulas() {
        let line = |code: &str, difference| CountLineView {
            location_id: Default::default(),
            location_code: "A-01-00-1".into(),
            material_id: Default::default(),
            material_code: code.into(),
            hu: Some("P,1".into()),
            batch: None,
            expiry: None,
            expected: 5,
            counted: 5 + difference,
            difference,
            serials: vec![],
            issued_serials: vec![],
            missing_serials: vec![],
        };
        let csv = differences_csv(&[line("RIGHT", 0), line("=1+1", -2)]);
        let rows: Vec<&str> = csv.lines().skip(1).collect();
        assert_eq!(rows, ["A-01-00-1,'=1+1,\"P,1\",,,5,3,-2,,"]);
    }
}
