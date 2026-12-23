//! REST API. Requests and answers are JSON.

mod auth;
mod error;

use axum::{
    Router,
    extract::{FromRequest, Path, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use stowra_db::{Db, StockFilter, StockRow};
use stowra_domain::{
    Action, Item, Location, LocationId, Material, MaterialId, Movement, MovementId, Organization,
    Quantity, ResolvedLocation, StockOwner, StockOwnerId, StockOwnerSettings, Warehouse,
    WarehouseId, WarehouseSettings,
};

use auth::{Admin, Tenant};
use error::ApiError;

#[derive(Clone)]
struct App {
    db: Db,
    admin_token: String,
}

/// `axum::Json`, with refusals in the same shape as all other errors.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(ApiError))]
struct Json<T>(T);

type Created<T> = Result<(StatusCode, axum::Json<T>), ApiError>;

fn created<T>(value: T) -> Created<T> {
    Ok((StatusCode::CREATED, axum::Json(value)))
}

pub fn router(db: Db, admin_token: &str) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/organizations", post(create_organization))
        .route("/v1/warehouses", post(create_warehouse))
        .route("/v1/stock-owners", post(create_stock_owner))
        .route("/v1/warehouses/{id}/locations", post(create_location))
        .route("/v1/stock-owners/{id}/materials", post(create_material))
        .route("/v1/warehouses/{id}/receipts", post(post_receipt))
        .route("/v1/warehouses/{id}/moves", post(post_move))
        .route("/v1/locations/{id}/stock", get(stock_by_location))
        .route("/v1/materials/{id}/stock", get(stock_by_material))
        .with_state(App {
            db,
            admin_token: admin_token.to_owned(),
        })
}

async fn health(State(app): State<App>) -> Result<&'static str, ApiError> {
    app.db.ping().await?;
    Ok("ok")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewOrganization {
    name: String,
}

#[derive(Serialize)]
struct OrganizationCreated {
    #[serde(flatten)]
    organization: Organization,
    /// Shown only this once.
    api_key: String,
}

async fn create_organization(
    _: Admin,
    State(app): State<App>,
    Json(body): Json<NewOrganization>,
) -> Created<OrganizationCreated> {
    let organization = Organization::new(&body.name)?;
    let api_key = auth::new_api_key(organization.id);
    app.db.create_organization(&organization, &api_key).await?;
    created(OrganizationCreated {
        organization,
        api_key,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewWarehouse {
    name: String,
    #[serde(default)]
    settings: WarehouseSettings,
}

async fn create_warehouse(
    Tenant(org): Tenant,
    State(app): State<App>,
    Json(body): Json<NewWarehouse>,
) -> Created<Warehouse> {
    let warehouse = Warehouse::new(org, &body.name, body.settings)?;
    app.db.create_warehouse(&warehouse).await?;
    created(warehouse)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewStockOwner {
    name: String,
    #[serde(default)]
    settings: StockOwnerSettings,
}

async fn create_stock_owner(
    Tenant(org): Tenant,
    State(app): State<App>,
    Json(body): Json<NewStockOwner>,
) -> Created<StockOwner> {
    let owner = StockOwner::new(org, &body.name, body.settings)?;
    app.db.create_stock_owner(&owner).await?;
    created(owner)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewLocation {
    code: String,
}

#[derive(Serialize)]
struct LocationCreated {
    id: LocationId,
    warehouse_id: WarehouseId,
    #[serde(flatten)]
    place: ResolvedLocation,
}

async fn create_location(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewLocation>,
) -> Created<LocationCreated> {
    let warehouse = app.db.warehouse(org, warehouse).await?;
    let location = Location::new(&warehouse, &body.code)?;
    app.db.create_location(&location).await?;
    created(LocationCreated {
        id: location.id,
        warehouse_id: location.warehouse_id,
        place: warehouse.settings.resolve(&location.code)?,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMaterial {
    code: String,
    name: String,
}

async fn create_material(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(owner): Path<StockOwnerId>,
    Json(body): Json<NewMaterial>,
) -> Created<Material> {
    let owner = app.db.stock_owner(org, owner).await?;
    let material = Material::new(&owner, &body.code, &body.name)?;
    app.db.create_material(&material).await?;
    created(material)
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
}

#[derive(Serialize)]
struct MovementCreated {
    id: MovementId,
}

async fn post_receipt(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewReceipt>,
) -> Created<MovementCreated> {
    let id = body.id.unwrap_or_else(MovementId::new);
    let movement = Movement::new(
        Item::new(
            body.stock_owner_id,
            body.material_id,
            body.hu.as_deref().unwrap_or_default(),
            body.batch.as_deref().unwrap_or_default(),
            body.expiry,
        )?,
        Quantity::new(body.quantity)?,
        Action::Receipt {
            to: body.to_location_id,
        },
    )?;
    app.db.post_movement(org, warehouse, id, &movement).await?;
    created(MovementCreated { id })
}

async fn post_move(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewMove>,
) -> Created<MovementCreated> {
    let id = body.id.unwrap_or_else(MovementId::new);
    let movement = Movement::new(
        Item::new(
            body.stock_owner_id,
            body.material_id,
            body.hu.as_deref().unwrap_or_default(),
            body.batch.as_deref().unwrap_or_default(),
            body.expiry,
        )?,
        Quantity::new(body.quantity)?,
        Action::Move {
            from: body.from_location_id,
            to: body.to_location_id,
        },
    )?;
    app.db.post_movement(org, warehouse, id, &movement).await?;
    created(MovementCreated { id })
}

async fn stock_by_location(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<LocationId>,
) -> Result<axum::Json<Vec<StockRow>>, ApiError> {
    Ok(axum::Json(
        app.db.stock(org, StockFilter::Location(id)).await?,
    ))
}

async fn stock_by_material(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(id): Path<MaterialId>,
) -> Result<axum::Json<Vec<StockRow>>, ApiError> {
    Ok(axum::Json(
        app.db.stock(org, StockFilter::Material(id)).await?,
    ))
}
