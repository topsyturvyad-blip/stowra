//! Organizations, warehouses, locations, stock owners and materials.

use axum::{
    Router,
    extract::{Path, State},
    routing::post,
};
use serde::{Deserialize, Serialize};
use stowra_domain::*;

use crate::{
    App, Created, Json,
    auth::{self, Admin, Tenant},
    created,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/organizations", post(create_organization))
        .route("/v1/warehouses", post(create_warehouse))
        .route("/v1/stock-owners", post(create_stock_owner))
        .route("/v1/warehouses/{id}/locations", post(create_location))
        .route("/v1/stock-owners/{id}/materials", post(create_material))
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
