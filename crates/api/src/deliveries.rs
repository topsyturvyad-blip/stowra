//! Announced deliveries, receiving and putaway.

use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::NaiveDate;
use serde::Deserialize;
use stowra_db::*;
use stowra_domain::*;

use crate::{Answer, App, Created, Json, auth::Tenant};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/warehouses/{id}/deliveries", post(import_delivery))
        .route("/v1/warehouses/{id}/putaway", get(putaway))
        .route("/v1/stock-owners/{id}/delivery-preview", post(preview))
        .route("/v1/deliveries/{id}", get(get_delivery))
        .route("/v1/deliveries/{id}/receive", post(receive))
        .route("/v1/deliveries/{id}/close", post(close_delivery))
}

#[derive(Deserialize)]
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
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewDelivery>,
) -> Created<DeliveryView> {
    let owner = app.db.stock_owner(org, body.stock_owner_id).await?;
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
    let (id, new) = app.db.import_delivery(org, &delivery).await?;
    let status = if new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, axum::Json(app.db.delivery(org, id).await?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    table: String,
    columns: Option<DeliveryColumns>,
}

/// Shows how a table would be read, without saving anything.
async fn preview(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(owner): Path<StockOwnerId>,
    Json(body): Json<Preview>,
) -> Answer<Vec<NewDeliveryLine>> {
    let settings = app.db.stock_owner(org, owner).await?.settings;
    let columns = body.columns.unwrap_or(settings.delivery_columns);
    Ok(axum::Json(columns.read(&body.table)?))
}

async fn get_delivery(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<DeliveryId>,
) -> Answer<DeliveryView> {
    Ok(axum::Json(app.db.delivery(org, id).await?))
}

async fn receive(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<DeliveryId>,
    Json(body): Json<ReceiveRequest>,
) -> Answer<DeliveryView> {
    app.db.receive(org, id, &body).await?;
    Ok(axum::Json(app.db.delivery(org, id).await?))
}

async fn close_delivery(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<DeliveryId>,
) -> Answer<DeliveryView> {
    app.db.close_delivery(org, id).await?;
    Ok(axum::Json(app.db.delivery(org, id).await?))
}

async fn putaway(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
) -> Answer<Vec<PutawayRow>> {
    Ok(axum::Json(app.db.putaway(org, warehouse).await?))
}
