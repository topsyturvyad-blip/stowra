//! Receipts, moves, corrections and current stock.

use aide::axum::{
    ApiRouter,
    routing::{get_with, post_with},
};
use axum::extract::Path;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{Audit, Manage, Read, Work},
    created,
    error::ApiError,
    openapi::{Done, about},
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/stock-check",
            get_with(
                check_stock,
                about(
                    "Add up the whole ledger and compare: where the stock differs, always nothing",
                ),
            ),
        )
        .api_route(
            "/v1/warehouses/{id}/receipts",
            post_with(post_receipt, about("Receive goods without a delivery")),
        )
        .api_route(
            "/v1/warehouses/{id}/moves",
            post_with(
                post_move,
                about("Move goods; their reservations go with them"),
            ),
        )
        .api_route(
            "/v1/warehouses/{id}/pallet-moves",
            post_with(move_pallet, about("Move a whole pallet")),
        )
        .api_route(
            "/v1/warehouses/{id}/corrections",
            post_with(post_correction, about("Correct the stock, with a reason")),
        )
        .api_route(
            "/v1/locations/{id}/stock",
            get_with(stock_by_location, about("What is at a location")),
        )
        .api_route(
            "/v1/materials/{id}/stock",
            get_with(stock_by_material, about("Where a material is")),
        )
}

#[derive(Deserialize, schemars::JsonSchema)]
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

#[derive(Deserialize, schemars::JsonSchema)]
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

#[derive(Deserialize, schemars::JsonSchema)]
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

#[derive(Serialize, schemars::JsonSchema)]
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
    db: &Db,
    org: OrganizationId,
    warehouse: WarehouseId,
    id: Option<MovementId>,
    movement: Movement,
) -> Created<MovementCreated> {
    let id = id.unwrap_or_else(MovementId::new);
    let hu = db.post_movement(org, warehouse, id, &movement).await?;
    created(MovementCreated { id, hu })
}

async fn post_receipt(
    Work { org, db }: Work,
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
    post_movement(&db, org, warehouse, body.id, movement).await
}

async fn post_move(
    Work { org, db }: Work,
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
    post_movement(&db, org, warehouse, body.id, movement).await
}

async fn post_correction(
    Manage { org, db }: Manage,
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
    post_movement(&db, org, warehouse, body.id, movement).await
}

async fn move_pallet(
    Work { org, db }: Work,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<PalletMove>,
) -> Result<Done, ApiError> {
    db.move_pallet(org, warehouse, &body).await?;
    Ok(Done)
}

async fn stock_by_location(
    Read { org, db }: Read,
    Path(id): Path<LocationId>,
) -> Answer<Vec<StockRow>> {
    Ok(axum::Json(db.stock(org, StockFilter::Location(id)).await?))
}

async fn check_stock(Audit { org, db }: Audit) -> Answer<Vec<StockDifference>> {
    Ok(axum::Json(db.stock_differences(org).await?))
}

async fn stock_by_material(
    Read { org, db }: Read,
    Path(id): Path<MaterialId>,
) -> Answer<Vec<StockRow>> {
    Ok(axum::Json(db.stock(org, StockFilter::Material(id)).await?))
}
