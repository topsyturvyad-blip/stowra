//! Outbound orders, step by step.

use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::NaiveDate;
use serde::Deserialize;
use stowra_db::*;
use stowra_domain::*;

use crate::{Answer, App, Created, Json, auth::Tenant};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/v1/warehouses/{id}/orders",
            post(import_order).get(list_orders),
        )
        .route("/v1/orders/{id}", get(get_order))
        .route("/v1/orders/{id}/release", post(release_order))
        .route("/v1/orders/{id}/cancel", post(cancel_order))
        .route("/v1/orders/{id}/picks", post(pick))
        .route("/v1/orders/{id}/not-here", post(not_here))
        .route("/v1/orders/{id}/found", post(found))
        .route("/v1/orders/{id}/serials", post(scan_serials))
        .route("/v1/orders/{id}/serials/{serial}", delete(remove_serial))
        .route("/v1/orders/{id}/steps", post(do_step))
        .route("/v1/orders/{id}/steps/{step}", delete(undo_step))
        .route("/v1/orders/{id}/labels", get(labels))
        .route("/v1/orders/{id}/delivery-note", get(delivery_note))
        .route("/v1/orders/{id}/issue", post(issue_order))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewOrder {
    stock_owner_id: StockOwnerId,
    number: String,
    recipient: String,
    planned_date: NaiveDate,
    lines: Vec<NewOrderLine>,
}

/// 201 for a new order, 200 with the existing one for a number seen before.
async fn import_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewOrder>,
) -> Created<OrderView> {
    let owner = app.db.stock_owner(org, body.stock_owner_id).await?;
    let order = Order::new(
        warehouse,
        &owner,
        &body.number,
        &body.recipient,
        body.planned_date,
        &body.lines,
    )?;
    let (id, new) = app.db.import_order(org, &order).await?;
    let status = if new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, axum::Json(app.db.order(org, id).await?)))
}

// Every step of an order answers with the order as it is now.

async fn get_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> Answer<OrderView> {
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn do_step(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<StepRequest>,
) -> Answer<OrderView> {
    app.db.do_step(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn undo_step(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path((order, step)): Path<(OrderId, Step)>,
) -> Answer<OrderView> {
    app.db.undo_step(org, order, step).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn labels(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> Answer<Vec<Label>> {
    Ok(axum::Json(app.db.labels(org, order).await?))
}

async fn delivery_note(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> Answer<DeliveryNote> {
    Ok(axum::Json(app.db.delivery_note(org, order).await?))
}

async fn list_orders(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Query(filter): Query<OrderFilter>,
) -> Answer<Vec<OrderSummary>> {
    Ok(axum::Json(app.db.orders(org, warehouse, &filter).await?))
}

async fn cancel_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> Answer<OrderView> {
    app.db.cancel_order(org, order).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn release_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> Answer<OrderView> {
    app.db.release_order(org, order).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn pick(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<PickRequest>,
) -> Answer<OrderView> {
    app.db.pick(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn not_here(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<NotHereRequest>,
) -> Answer<OrderView> {
    app.db.not_here(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn found(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<FoundRequest>,
) -> Answer<OrderView> {
    app.db.found(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn scan_serials(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<ScanRequest>,
) -> Answer<OrderView> {
    app.db.scan_serials(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn remove_serial(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path((order, serial)): Path<(OrderId, String)>,
) -> Answer<OrderView> {
    app.db.remove_serial(org, order, &serial).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn issue_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<IssueRequest>,
) -> Answer<OrderView> {
    app.db.issue_order(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}
