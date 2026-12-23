//! Stock counts.

use aide::axum::{
    ApiRouter,
    routing::{get_with, post_with},
};
use axum::extract::Path;
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{Manage, Read, Work},
    created,
    error::ApiError,
    openapi::{Csv, about},
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/warehouses/{id}/counts",
            post_with(open_count, about("Start a stock count")),
        )
        .api_route(
            "/v1/counts/{id}",
            get_with(get_count, about("A stock count")),
        )
        .api_route(
            "/v1/counts/{id}/places",
            post_with(count_place, about("Say what is really at a place")),
        )
        .api_route(
            "/v1/counts/{id}/close",
            post_with(
                close_count,
                about("Close a stock count; the stock becomes what was counted"),
            ),
        )
        .api_route(
            "/v1/counts/{id}/differences.csv",
            get_with(differences, about("What was counted differently, as CSV")),
        )
}

async fn open_count(
    Manage { org, db }: Manage,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewCount>,
) -> Created<CountView> {
    let id = db.open_count(org, warehouse, &body).await?;
    created(db.count(org, id).await?)
}

async fn get_count(Read { org, db }: Read, Path(count): Path<CountId>) -> Answer<CountView> {
    Ok(axum::Json(db.count(org, count).await?))
}

async fn count_place(
    Work { org, db }: Work,
    Path(count): Path<CountId>,
    Json(body): Json<CountedPlace>,
) -> Answer<CountView> {
    db.count_place(org, count, &body).await?;
    Ok(axum::Json(db.count(org, count).await?))
}

async fn close_count(Manage { org, db }: Manage, Path(count): Path<CountId>) -> Answer<CountView> {
    db.close_count(org, count).await?;
    Ok(axum::Json(db.count(org, count).await?))
}

/// The lines that are not right, as a file for a spreadsheet.
async fn differences(Read { org, db }: Read, Path(count): Path<CountId>) -> Result<Csv, ApiError> {
    let count = db.count(org, count).await?;
    let csv = differences_csv(&count.lines);
    Ok(Csv {
        name: format!("count-{}-differences.csv", count.number),
        text: csv,
    })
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
