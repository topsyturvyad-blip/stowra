//! Waves: several orders collected together, then split again.

use aide::axum::{
    ApiRouter,
    routing::{get_with, post_with},
};
use axum::extract::Path;
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{Read, Work},
    created,
    openapi::about,
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/warehouses/{id}/waves",
            post_with(create_wave, about("Put orders together in a wave")),
        )
        .api_route("/v1/waves/{id}", get_with(get_wave, about("A wave")))
        .api_route(
            "/v1/waves/{id}/collect",
            post_with(collect, about("Collect goods for a wave")),
        )
        .api_route(
            "/v1/waves/{id}/distribute",
            post_with(distribute, about("Distribute collected goods to an order")),
        )
        .api_route(
            "/v1/waves/{id}/close",
            post_with(close_wave, about("Close a wave")),
        )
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
