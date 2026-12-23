//! Waves: several orders collected together, then split again.

use axum::{
    Router,
    extract::{Path, State},
    routing::{get, post},
};
use stowra_db::*;
use stowra_domain::*;

use crate::{Answer, App, Created, Json, auth::Tenant, created};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/warehouses/{id}/waves", post(create_wave))
        .route("/v1/waves/{id}", get(get_wave))
        .route("/v1/waves/{id}/collect", post(collect))
        .route("/v1/waves/{id}/distribute", post(distribute))
        .route("/v1/waves/{id}/close", post(close_wave))
}

async fn create_wave(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewWave>,
) -> Created<WaveView> {
    let id = app.db.create_wave(org, warehouse, &body).await?;
    created(app.db.wave(org, id).await?)
}

async fn get_wave(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(wave): Path<WaveId>,
) -> Answer<WaveView> {
    Ok(axum::Json(app.db.wave(org, wave).await?))
}

async fn collect(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(wave): Path<WaveId>,
    Json(body): Json<CollectRequest>,
) -> Answer<WaveView> {
    app.db.collect(org, wave, &body).await?;
    Ok(axum::Json(app.db.wave(org, wave).await?))
}

async fn distribute(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(wave): Path<WaveId>,
    Json(body): Json<DistributeRequest>,
) -> Answer<WaveView> {
    app.db.distribute(org, wave, &body).await?;
    Ok(axum::Json(app.db.wave(org, wave).await?))
}

async fn close_wave(
    Tenant(org): Tenant,
    State(app): State<App>,
    Path(wave): Path<WaveId>,
) -> Answer<WaveView> {
    app.db.close_wave(org, wave).await?;
    Ok(axum::Json(app.db.wave(org, wave).await?))
}
