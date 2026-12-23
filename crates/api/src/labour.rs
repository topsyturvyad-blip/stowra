//! Measuring work.

use aide::axum::{
    ApiRouter,
    routing::{delete_with, get_with, post_with},
};
use axum::extract::{Path, Query};
use serde::Serialize;
use stowra_db::*;
use stowra_domain::*;
use uuid::Uuid;

use crate::{
    Answer, App, Created, Json,
    auth::{Caller, Id, Manage, Worker},
    created,
    error::ApiError,
    openapi::{Done, about},
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/warehouses/{id}/performance",
            get_with(
                performance,
                about("How everybody works against the norms and the average of the role"),
            ),
        )
        .api_route(
            "/v1/warehouses/{id}/work-log",
            post_with(
                log_work,
                about("Write down work that leaves no other record"),
            ),
        )
        .api_route(
            "/v1/work-log/{id}",
            delete_with(
                delete_work_log,
                about("Remove one's own entry, written by mistake"),
            ),
        )
}

async fn performance(
    Manage { org, db }: Manage,
    Path(warehouse): Path<WarehouseId>,
    Query(days): Query<Days>,
) -> Answer<Vec<PersonPerformance>> {
    Ok(axum::Json(db.performance(org, warehouse, days).await?))
}

#[derive(Serialize, schemars::JsonSchema)]
struct WorkLogged {
    id: Uuid,
}

/// The user behind the request; an API key is nobody who works.
fn worker(caller: &Caller) -> Result<(OrganizationId, Uuid), ApiError> {
    match caller.actor.role {
        Some(_) => Ok((caller.actor.organization_id, caller.actor.id)),
        None => Err(ApiError::Forbidden),
    }
}

async fn log_work(
    Worker(caller): Worker,
    Path(warehouse): Path<WarehouseId>,
    Json(body): Json<NewWorkLog>,
) -> Created<WorkLogged> {
    let (org, user) = worker(&caller)?;
    let id = caller.db.log_work(org, warehouse, user, &body).await?;
    created(WorkLogged { id })
}

async fn delete_work_log(Worker(caller): Worker, Path(id): Id) -> Result<Done, ApiError> {
    let (org, user) = worker(&caller)?;
    caller.db.delete_work_log(org, user, id).await?;
    Ok(Done)
}
