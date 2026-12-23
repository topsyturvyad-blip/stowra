//! Measuring work.

use axum::{
    Router,
    extract::{Path, Query},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::Serialize;
use stowra_db::*;
use stowra_domain::*;
use uuid::Uuid;

use crate::{
    Answer, App, Created, Json,
    auth::{Caller, Id, Manage},
    created,
    error::ApiError,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/warehouses/{id}/performance", get(performance))
        .route("/v1/warehouses/{id}/work-log", post(log_work))
        .route("/v1/work-log/{id}", delete(delete_work_log))
}

async fn performance(
    Manage { org, db }: Manage,
    Path(warehouse): Path<WarehouseId>,
    Query(days): Query<Days>,
) -> Answer<Vec<PersonPerformance>> {
    Ok(axum::Json(db.performance(org, warehouse, days).await?))
}

#[derive(Serialize)]
struct WorkLogged {
    id: Uuid,
}

/// The user behind the request; an API key is nobody who works.
fn worker(caller: &Caller) -> Result<(OrganizationId, Uuid), ApiError> {
    caller.check(Permission::Work)?;
    match caller.actor.role {
        Some(_) => Ok((caller.actor.organization_id, caller.actor.id)),
        None => Err(ApiError::Forbidden),
    }
}

async fn log_work(
    caller: Caller,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewWorkLog>,
) -> Created<WorkLogged> {
    let (org, user) = worker(&caller)?;
    let id = caller.db.log_work(org, warehouse, user, &body).await?;
    created(WorkLogged { id })
}

async fn delete_work_log(caller: Caller, Path(id): Id) -> Result<StatusCode, ApiError> {
    let (org, user) = worker(&caller)?;
    caller.db.delete_work_log(org, user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
