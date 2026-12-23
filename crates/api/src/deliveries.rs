//! Announced deliveries, receiving and putaway.

use aide::axum::{
    ApiRouter,
    routing::{get_with, post_with},
};
use axum::extract::Path;
use chrono::NaiveDate;
use serde::Deserialize;
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Json,
    auth::{Import, Read, Work},
    error::ApiError,
    openapi::{Saved, about},
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/warehouses/{id}/deliveries",
            post_with(
                import_delivery,
                about("Announce a delivery, from a file, pasted text or line by line"),
            ),
        )
        .api_route(
            "/v1/warehouses/{id}/putaway",
            get_with(putaway, about("Where to put received goods")),
        )
        .api_route(
            "/v1/stock-owners/{id}/delivery-preview",
            post_with(preview, about("Read a delivery file without saving it")),
        )
        .api_route(
            "/v1/deliveries/{id}",
            get_with(get_delivery, about("A delivery")),
        )
        .api_route(
            "/v1/deliveries/{id}/receive",
            post_with(receive, about("Receive goods of a delivery")),
        )
        .api_route(
            "/v1/deliveries/{id}/close",
            post_with(close_delivery, about("Close a delivery")),
        )
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewDelivery {
    stock_owner_id: StockOwnerId,
    number: String,
    #[serde(default)]
    supplier: String,
    planned_date: Option<NaiveDate>,
    /// Typed lines, or `table`.
    #[serde(default)]
    lines: Vec<NewDeliveryLine>,
    /// Text of a CSV file, or cells pasted from a spreadsheet.
    table: Option<String>,
    /// Instead of the owner's own `delivery_columns`.
    columns: Option<DeliveryColumns>,
}

/// 201 for a new delivery, 200 with the existing one for a number seen before.
async fn import_delivery(
    Import { org, db }: Import,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewDelivery>,
) -> Result<Saved<DeliveryView>, ApiError> {
    let owner = db.stock_owner(org, body.stock_owner_id).await?;
    let mut lines = body.lines;
    if let Some(table) = &body.table {
        let columns = body.columns.as_ref();
        let columns = columns.unwrap_or(&owner.settings.delivery_columns);
        lines.extend(columns.read(table)?);
    }
    let delivery = Delivery::new(
        warehouse,
        &owner,
        &body.number,
        &body.supplier,
        body.planned_date,
        &lines,
    )?;
    let (id, new) = db.import_delivery(org, &delivery).await?;
    let value = db.delivery(org, id).await?;
    Ok(Saved { new, value })
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Preview {
    table: String,
    columns: Option<DeliveryColumns>,
}

/// Shows how a table would be read, without saving anything.
async fn preview(
    Read { org, db }: Read,
    Path(owner): Path<StockOwnerId>,
    Json(body): Json<Preview>,
) -> Answer<Vec<NewDeliveryLine>> {
    let settings = db.stock_owner(org, owner).await?.settings;
    let columns = body.columns.unwrap_or(settings.delivery_columns);
    Ok(axum::Json(columns.read(&body.table)?))
}

async fn get_delivery(Read { org, db }: Read, Path(id): Path<DeliveryId>) -> Answer<DeliveryView> {
    Ok(axum::Json(db.delivery(org, id).await?))
}

async fn receive(
    Work { org, db }: Work,
    Path(id): Path<DeliveryId>,
    Json(body): Json<ReceiveRequest>,
) -> Answer<DeliveryView> {
    db.receive(org, id, &body).await?;
    Ok(axum::Json(db.delivery(org, id).await?))
}

async fn close_delivery(
    Work { org, db }: Work,
    Path(id): Path<DeliveryId>,
) -> Answer<DeliveryView> {
    db.close_delivery(org, id).await?;
    Ok(axum::Json(db.delivery(org, id).await?))
}

async fn putaway(
    Read { org, db }: Read,
    Path(warehouse): Path<WarehouseId>,
) -> Answer<Vec<PutawayRow>> {
    Ok(axum::Json(db.putaway(org, warehouse).await?))
}
