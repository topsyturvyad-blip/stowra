//! REST API. Requests and answers are JSON.

mod auth;
mod error;

use axum::{
    Router,
    extract::{FromRequest, Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use stowra_db::{
    Db, IssueRequest, NotHereRequest, OrderView, PalletMove, PickRequest, ScanRequest, StockFilter,
    StockRow,
};
use stowra_domain::{
    Action, Error, Item, Location, LocationId, Material, MaterialId, Movement, MovementId,
    NewOrderLine, Order, OrderId, Organization, OrganizationId, Quantity, ResolvedLocation,
    StockOwner, StockOwnerId, StockOwnerSettings, Warehouse, WarehouseId, WarehouseSettings,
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
        .route("/v1/warehouses/{id}/pallet-moves", post(move_pallet))
        .route("/v1/warehouses/{id}/corrections", post(post_correction))
        .route("/v1/warehouses/{id}/orders", post(import_order))
        .route("/v1/orders/{id}", get(get_order))
        .route("/v1/orders/{id}/release", post(release_order))
        .route("/v1/orders/{id}/picks", post(pick))
        .route("/v1/orders/{id}/not-here", post(not_here))
        .route("/v1/orders/{id}/serials", post(scan_serials))
        .route("/v1/orders/{id}/serials/{serial}", delete(remove_serial))
        .route("/v1/orders/{id}/issue", post(issue_order))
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

/// Every step of an order answers with the order as it is now.
type OrderAnswer = Result<axum::Json<OrderView>, ApiError>;

async fn get_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> OrderAnswer {
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn release_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
) -> OrderAnswer {
    app.db.release_order(org, order).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn pick(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<PickRequest>,
) -> OrderAnswer {
    app.db.pick(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn not_here(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<NotHereRequest>,
) -> OrderAnswer {
    app.db.not_here(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn scan_serials(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<ScanRequest>,
) -> OrderAnswer {
    app.db.scan_serials(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn remove_serial(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path((order, serial)): Path<(OrderId, String)>,
) -> OrderAnswer {
    app.db.remove_serial(org, order, &serial).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
}

async fn issue_order(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(order): Path<OrderId>,
    Json(body): Json<IssueRequest>,
) -> OrderAnswer {
    app.db.issue_order(org, order, &body).await?;
    Ok(axum::Json(app.db.order(org, order).await?))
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
