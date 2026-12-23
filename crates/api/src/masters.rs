//! Organizations, warehouses, locations, stock owners and materials.

use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{self, Admin, Import, Manage, Read, Work},
    created,
    error::ApiError,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/organizations", post(create_organization))
        .route(
            "/v1/warehouses",
            get(list_warehouses).post(create_warehouse),
        )
        .route(
            "/v1/stock-owners",
            get(list_stock_owners).post(create_stock_owner),
        )
        .route(
            "/v1/warehouses/{id}/locations",
            get(list_locations).post(create_location),
        )
        .route("/v1/warehouses/{id}/locations/find", post(find_location))
        .route("/v1/warehouses/{id}/settings", put(change_warehouse))
        .route("/v1/warehouses/{id}/pallet-sizes", put(set_pallet_size))
        .route("/v1/stock-owners/{id}/settings", put(change_stock_owner))
        .route("/v1/materials/{id}/units", put(change_units))
        .route(
            "/v1/stock-owners/{id}/materials",
            get(list_materials).post(create_material),
        )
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
    let api_key = auth::new_token(organization.id);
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
    Manage { org, db }: Manage,
    Json(body): Json<NewWarehouse>,
) -> Created<Warehouse> {
    let warehouse = Warehouse::new(org, &body.name, body.settings)?;
    db.create_warehouse(&warehouse).await?;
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
    Manage { org, db }: Manage,
    Json(body): Json<NewStockOwner>,
) -> Created<StockOwner> {
    let owner = StockOwner::new(org, &body.name, body.settings)?;
    db.create_stock_owner(&owner).await?;
    created(owner)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewLocation {
    code: String,
}

#[derive(Serialize)]
struct PlaceView {
    id: LocationId,
    warehouse_id: WarehouseId,
    #[serde(flatten)]
    place: ResolvedLocation,
}

async fn create_location(
    Manage { org, db }: Manage,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewLocation>,
) -> Created<PlaceView> {
    let warehouse = db.warehouse(org, warehouse).await?;
    let location = Location::new(&warehouse, &body.code)?;
    db.create_location(&location).await?;
    created(PlaceView {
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
    Import { org, db }: Import,
    Path(owner): Path<StockOwnerId>,
    Json(body): Json<NewMaterial>,
) -> Created<Material> {
    let owner = db.stock_owner(org, owner).await?;
    let material = Material::new(&owner, &body.code, &body.name)?;
    db.create_material(&material).await?;
    created(material)
}

async fn list_warehouses(Read { org, db }: Read) -> Answer<Vec<Warehouse>> {
    Ok(axum::Json(db.warehouses(org).await?))
}

async fn list_stock_owners(Read { org, db }: Read) -> Answer<Vec<StockOwner>> {
    Ok(axum::Json(db.stock_owners(org).await?))
}

async fn list_locations(
    Read { org, db }: Read,
    Path(warehouse): Path<WarehouseId>,
    Query(page): Query<Page>,
) -> Answer<Vec<LocationRow>> {
    Ok(axum::Json(db.locations(org, warehouse, &page).await?))
}

async fn list_materials(
    Read { org, db }: Read,
    Path(owner): Path<StockOwnerId>,
    Query(page): Query<Page>,
) -> Answer<Vec<MaterialRow>> {
    Ok(axum::Json(db.materials(org, owner, &page).await?))
}

/// Settings left out go back to their defaults.
async fn change_warehouse(
    Manage { org, db }: Manage,
    Path(id): Path<WarehouseId>,
    Json(body): Json<WarehouseSettings>,
) -> Answer<Warehouse> {
    db.change_warehouse_settings(org, id, &body).await?;
    Ok(axum::Json(db.warehouse(org, id).await?))
}

/// Settings left out go back to their defaults.
async fn change_stock_owner(
    Manage { org, db }: Manage,
    Path(id): Path<StockOwnerId>,
    Json(body): Json<StockOwnerSettings>,
) -> Answer<StockOwner> {
    db.change_stock_owner_settings(org, id, &body).await?;
    Ok(axum::Json(db.stock_owner(org, id).await?))
}

async fn change_units(
    Import { org, db }: Import,
    Path(id): Path<MaterialId>,
    Json(body): Json<Vec<Unit>>,
) -> Answer<Vec<Unit>> {
    Ok(axum::Json(db.change_material_units(org, id, &body).await?))
}

async fn set_pallet_size(
    Work { org, db }: Work,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<PalletSizeRequest>,
) -> Result<StatusCode, ApiError> {
    db.set_pallet_size(org, warehouse, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnteredLocation {
    code: String,
    /// Read by the scanner, not typed.
    scanned: bool,
}

/// Turns what an operator scanned or typed into a location.
async fn find_location(
    Read { org, db }: Read,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<EnteredLocation>,
) -> Answer<PlaceView> {
    let found = db
        .find_location(org, warehouse, &body.code, body.scanned)
        .await?;
    Ok(axum::Json(PlaceView {
        id: found.0,
        warehouse_id: warehouse,
        place: found.1,
    }))
}
