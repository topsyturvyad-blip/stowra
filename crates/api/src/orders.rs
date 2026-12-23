//! Outbound orders, step by step.

use aide::axum::{
    ApiRouter,
    routing::{delete_with, get_with, post_with},
};
use axum::extract::{Path, Query};
use chrono::NaiveDate;
use serde::Deserialize;
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Json,
    auth::{Import, Read, Work, Worker},
    error::ApiError,
    openapi::{Saved, about},
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/warehouses/{id}/orders",
            post_with(
                import_order,
                about("Bring in an order; a number that is there already changes nothing"),
            )
            .get_with(
                list_orders,
                about("Orders of a warehouse, the newest first"),
            ),
        )
        .api_route(
            "/v1/orders/{id}",
            get_with(
                get_order,
                about("An order, with what is reserved and what is picked"),
            ),
        )
        .api_route(
            "/v1/orders/{id}/release",
            post_with(
                release_order,
                about("Release an order for picking and reserve its goods"),
            ),
        )
        .api_route(
            "/v1/orders/{id}/cancel",
            post_with(cancel_order, about("Cancel an order and free its goods")),
        )
        .api_route(
            "/v1/orders/{id}/picks",
            post_with(pick, about("Pick reserved goods")),
        )
        .api_route(
            "/v1/orders/{id}/not-here",
            post_with(
                not_here,
                about("The goods are not where they should be: look elsewhere"),
            ),
        )
        .api_route(
            "/v1/orders/{id}/found",
            post_with(found, about("Lost goods are found")),
        )
        .api_route(
            "/v1/orders/{id}/serials",
            post_with(scan_serials, about("Scan serial numbers")),
        )
        .api_route(
            "/v1/orders/{id}/serials/{serial}",
            delete_with(
                remove_serial,
                about("Remove a wrongly scanned serial number"),
            ),
        )
        .api_route(
            "/v1/orders/{id}/steps",
            post_with(do_step, about("Mark a step of an order as done")),
        )
        .api_route(
            "/v1/orders/{id}/steps/{step}",
            delete_with(undo_step, about("Take a step back")),
        )
        .api_route(
            "/v1/orders/{id}/labels",
            get_with(labels, about("Labels for the pallets of an order")),
        )
        .api_route(
            "/v1/orders/{id}/delivery-note",
            get_with(delivery_note, about("The delivery note")),
        )
        .api_route(
            "/v1/orders/{id}/issue",
            post_with(
                issue_order,
                about("Issue the order: the goods leave the warehouse"),
            ),
        )
}

#[derive(Deserialize, schemars::JsonSchema)]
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
) -> Result<Saved<OrderView>, ApiError> {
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
    let value = db.order(org, id).await?;
    Ok(Saved { new, value })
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

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Scan {
    order_line_id: OrderLineId,
    /// Only for API keys; a user scans in their own role.
    scanned_by: Option<Role>,
    serials: Vec<String>,
}

async fn scan_serials(
    Worker(caller): Worker,
    Path(order): Path<OrderId>,
    Json(body): Json<Scan>,
) -> Answer<OrderView> {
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
