//! Waves: several orders collected together, then split again.

use axum::{
    Router,
    extract::Path,
    routing::{get, post},
};
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{Read, Work},
    created,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/warehouses/{id}/waves", post(create_wave))
        .route("/v1/waves/{id}", get(get_wave))
        .route("/v1/waves/{id}/collect", post(collect))
        .route("/v1/waves/{id}/distribute", post(distribute))
        .route("/v1/waves/{id}/close", post(close_wave))
}

async fn create_wave(
    Work { org, db }: Work,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewWave>,
) -> Created<WaveView> {
    let id = db.create_wave(org, warehouse, &body).await?;
    created(db.wave(org, id).await?)
}

async fn get_wave(Read { org, db }: Read, Path(wave): Path<WaveId>) -> Answer<WaveView> {
    Ok(axum::Json(db.wave(org, wave).await?))
}

async fn collect(
    Work { org, db }: Work,
    Path(wave): Path<WaveId>,
    Json(body): Json<CollectRequest>,
) -> Answer<WaveView> {
    db.collect(org, wave, &body).await?;
    Ok(axum::Json(db.wave(org, wave).await?))
}

async fn distribute(
    Work { org, db }: Work,
    Path(wave): Path<WaveId>,
    Json(body): Json<DistributeRequest>,
) -> Answer<WaveView> {
    db.distribute(org, wave, &body).await?;
    Ok(axum::Json(db.wave(org, wave).await?))
}

async fn close_wave(Work { org, db }: Work, Path(wave): Path<WaveId>) -> Answer<WaveView> {
    db.close_wave(org, wave).await?;
    Ok(axum::Json(db.wave(org, wave).await?))
}
