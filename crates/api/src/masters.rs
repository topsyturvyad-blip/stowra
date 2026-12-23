//! Organizations, warehouses, locations, stock owners and materials.

use aide::axum::{
    ApiRouter,
    routing::{get_with, post_with, put_with},
};
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{self, Admin, Import, Manage, Read, Work},
    created,
    error::ApiError,
    openapi::{Done, about},
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/organizations",
            post_with(
                create_organization,
                about("Add an organization; its first API key is shown only once"),
            ),
        )
        .api_route(
            "/v1/warehouses",
            get_with(list_warehouses, about("All warehouses"))
                .post_with(create_warehouse, about("Add a warehouse")),
        )
        .api_route(
            "/v1/stock-owners",
            get_with(list_stock_owners, about("All stock owners"))
                .post_with(create_stock_owner, about("Add a stock owner")),
        )
        .api_route(
            "/v1/warehouses/{id}/locations",
            get_with(list_locations, about("Locations of a warehouse, by code"))
                .post_with(create_location, about("Add a location")),
        )
        .api_route(
            "/v1/warehouses/{id}/locations/find",
            post_with(
                find_location,
                about("Find a location by its scanned or typed code"),
            ),
        )
        .api_route(
            "/v1/warehouses/{id}/settings",
            put_with(
                change_warehouse,
                about("Replace the settings of a warehouse"),
            ),
        )
        .api_route(
            "/v1/warehouses/{id}/pallet-sizes",
            put_with(set_pallet_size, about("Say what size a pallet is")),
        )
        .api_route(
            "/v1/stock-owners/{id}/settings",
            put_with(
                change_stock_owner,
                about("Replace the settings of a stock owner"),
            ),
        )
        .api_route(
            "/v1/materials/{id}/units",
            put_with(change_units, about("Set the packs of a material")),
        )
        .api_route(
            "/v1/stock-owners/{id}/materials",
            get_with(list_materials, about("Materials of a stock owner, by code"))
                .post_with(create_material, about("Add a material")),
        )
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewOrganization {
    name: String,
}

#[derive(Serialize, schemars::JsonSchema)]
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

#[derive(Deserialize, schemars::JsonSchema)]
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

#[derive(Deserialize, schemars::JsonSchema)]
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

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewLocation {
    code: String,
}

#[derive(Serialize, schemars::JsonSchema)]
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

#[derive(Deserialize, schemars::JsonSchema)]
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
) -> Result<Done, ApiError> {
    db.set_pallet_size(org, warehouse, &body).await?;
    Ok(Done)
}

#[derive(Deserialize, schemars::JsonSchema)]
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
