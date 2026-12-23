//! Receipts, moves, corrections and current stock.

use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use stowra_db::*;
use stowra_domain::*;

use crate::{Answer, App, Created, Json, auth::Tenant, created, error::ApiError};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/warehouses/{id}/receipts", post(post_receipt))
        .route("/v1/warehouses/{id}/moves", post(post_move))
        .route("/v1/warehouses/{id}/pallet-moves", post(move_pallet))
        .route("/v1/warehouses/{id}/corrections", post(post_correction))
        .route("/v1/locations/{id}/stock", get(stock_by_location))
        .route("/v1/materials/{id}/stock", get(stock_by_material))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewReceipt {
    /// Chosen by the client, so that a repeated request counts once.
    id: Option<MovementId>,
    stock_owner_id: StockOwnerId,
    material_id: MaterialId,
    hu: Option<String>,
    batch: Option<String>,
    expiry: Option<NaiveDate>,
    quantity: i64,
    to_location_id: LocationId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMove {
    /// Chosen by the client, so that a repeated request counts once.
    id: Option<MovementId>,
    stock_owner_id: StockOwnerId,
    material_id: MaterialId,
    hu: Option<String>,
    batch: Option<String>,
    expiry: Option<NaiveDate>,
    quantity: i64,
    from_location_id: LocationId,
    to_location_id: LocationId,
    /// Pallet to put the goods on.
    to_hu: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCorrection {
    /// Chosen by the client, so that a repeated request counts once.
    id: Option<MovementId>,
    stock_owner_id: StockOwnerId,
    material_id: MaterialId,
    hu: Option<String>,
    batch: Option<String>,
    expiry: Option<NaiveDate>,
    location_id: LocationId,
    /// Pieces to add, or to take away when negative.
    change: i64,
    reason: String,
}

#[derive(Serialize)]
struct MovementCreated {
    id: MovementId,
    /// The pallet the goods arrived on; a new one when they left another.
    hu: Option<String>,
}

fn item(
    owner: StockOwnerId,
    material: MaterialId,
    hu: Option<String>,
    batch: Option<String>,
    expiry: Option<NaiveDate>,
) -> Result<Item, Error> {
    let (hu, batch) = (hu.unwrap_or_default(), batch.unwrap_or_default());
    Item::new(owner, material, &hu, &batch, expiry)
}

async fn post_movement(
    app: &App,
    org: OrganizationId,
    warehouse: WarehouseId,
    id: Option<MovementId>,
    movement: Movement,
) -> Created<MovementCreated> {
    let id = id.unwrap_or_else(MovementId::new);
    let hu = app.db.post_movement(org, warehouse, id, &movement).await?;
    created(MovementCreated { id, hu })
}

async fn post_receipt(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewReceipt>,
) -> Created<MovementCreated> {
    let movement = Movement::new(
        item(
            body.stock_owner_id,
            body.material_id,
            body.hu,
            body.batch,
            body.expiry,
        )?,
        Quantity::new(body.quantity)?,
        Action::Receipt {
            to: body.to_location_id,
        },
    )?;
    post_movement(&app, org, warehouse, body.id, movement).await
}

async fn post_move(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewMove>,
) -> Created<MovementCreated> {
    let movement = Movement::new(
        item(
            body.stock_owner_id,
            body.material_id,
            body.hu,
            body.batch,
            body.expiry,
        )?,
        Quantity::new(body.quantity)?,
        Action::Move {
            from: body.from_location_id,
            to: body.to_location_id,
        },
    )?
    .onto(&body.to_hu.unwrap_or_default())?;
    post_movement(&app, org, warehouse, body.id, movement).await
}

async fn post_correction(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewCorrection>,
) -> Created<MovementCreated> {
    let (at, reason) = (body.location_id, body.reason);
    let action = if body.change > 0 {
        Action::CorrectionUp { at, reason }
    } else {
        Action::CorrectionDown { at, reason }
    };
    let movement = Movement::new(
        item(
            body.stock_owner_id,
            body.material_id,
            body.hu,
            body.batch,
            body.expiry,
        )?,
        Quantity::new(body.change.saturating_abs())?,
        action,
    )?;
    post_movement(&app, org, warehouse, body.id, movement).await
}

async fn move_pallet(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<PalletMove>,
) -> Result<StatusCode, ApiError> {
    app.db.move_pallet(org, warehouse, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stock_by_location(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<LocationId>,
) -> Answer<Vec<StockRow>> {
    Ok(axum::Json(
        app.db.stock(org, StockFilter::Location(id)).await?,
    ))
}

async fn stock_by_material(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<MaterialId>,
) -> Answer<Vec<StockRow>> {
    Ok(axum::Json(
        app.db.stock(org, StockFilter::Material(id)).await?,
    ))
}
