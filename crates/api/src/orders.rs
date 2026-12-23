//! Outbound orders, step by step.

use axum::{
    Router,
    extract::{Path, Query},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::NaiveDate;
use serde::Deserialize;
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{Caller, Import, Read, Work},
};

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
    Import { org, db }: Import,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewOrder>,
) -> Created<OrderView> {
    let owner = db.stock_owner(org, body.stock_owner_id).await?;
    let order = Order::new(
        warehouse,
        &owner,
        &body.number,
        &body.recipient,
        body.planned_date,
        &body.lines,
    )?;
    let (id, new) = db.import_order(org, &order).await?;
    let status = if new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, axum::Json(db.order(org, id).await?)))
}

// Every step of an order answers with the order as it is now.

async fn get_order(Read { org, db }: Read, Path(order): Path<OrderId>) -> Answer<OrderView> {
    Ok(axum::Json(db.order(org, order).await?))
}

async fn do_step(
    Work { org, db }: Work,
    Path(order): Path<OrderId>,
    Json(body): Json<StepRequest>,
) -> Answer<OrderView> {
    db.do_step(org, order, &body).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn undo_step(
    Work { org, db }: Work,
    Path((order, step)): Path<(OrderId, Step)>,
) -> Answer<OrderView> {
    db.undo_step(org, order, step).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn labels(Read { org, db }: Read, Path(order): Path<OrderId>) -> Answer<Vec<Label>> {
    Ok(axum::Json(db.labels(org, order).await?))
}

async fn delivery_note(Read { org, db }: Read, Path(order): Path<OrderId>) -> Answer<DeliveryNote> {
    Ok(axum::Json(db.delivery_note(org, order).await?))
}

async fn list_orders(
    Read { org, db }: Read,
    Path(warehouse): Path<WarehouseId>,
    Query(filter): Query<OrderFilter>,
) -> Answer<Vec<OrderSummary>> {
    Ok(axum::Json(db.orders(org, warehouse, &filter).await?))
}

async fn cancel_order(Import { org, db }: Import, Path(order): Path<OrderId>) -> Answer<OrderView> {
    db.cancel_order(org, order).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn release_order(
    Import { org, db }: Import,
    Path(order): Path<OrderId>,
) -> Answer<OrderView> {
    db.release_order(org, order).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn pick(
    Work { org, db }: Work,
    Path(order): Path<OrderId>,
    Json(body): Json<PickRequest>,
) -> Answer<OrderView> {
    db.pick(org, order, &body).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn not_here(
    Work { org, db }: Work,
    Path(order): Path<OrderId>,
    Json(body): Json<NotHereRequest>,
) -> Answer<OrderView> {
    db.not_here(org, order, &body).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn found(
    Work { org, db }: Work,
    Path(order): Path<OrderId>,
    Json(body): Json<FoundRequest>,
) -> Answer<OrderView> {
    db.found(org, order, &body).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scan {
    order_line_id: OrderLineId,
    /// Only for API keys; a user scans in their own role.
    scanned_by: Option<Role>,
    serials: Vec<String>,
}

async fn scan_serials(
    caller: Caller,
    Path(order): Path<OrderId>,
    Json(body): Json<Scan>,
) -> Answer<OrderView> {
    caller.check(Permission::Work)?;
    let (org, db) = (caller.actor.organization_id, caller.db);
    let scanned_by = match (caller.actor.role, body.scanned_by) {
        (Some(role), _) => role.scans_as()?,
        (None, Some(role)) => role,
        (None, None) => {
            return Err(Error::Required {
                field: "scanned_by",
            }
            .into());
        }
    };
    let request = ScanRequest {
        order_line_id: body.order_line_id,
        scanned_by,
        serials: body.serials,
    };
    db.scan_serials(org, order, &request).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn remove_serial(
    Work { org, db }: Work,
    Path((order, serial)): Path<(OrderId, String)>,
) -> Answer<OrderView> {
    db.remove_serial(org, order, &serial).await?;
    Ok(axum::Json(db.order(org, order).await?))
}

async fn issue_order(
    Work { org, db }: Work,
    Path(order): Path<OrderId>,
    Json(body): Json<IssueRequest>,
) -> Answer<OrderView> {
    db.issue_order(org, order, &body).await?;
    Ok(axum::Json(db.order(org, order).await?))
}
