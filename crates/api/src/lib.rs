//! REST API. Requests and answers are JSON.

mod auth;
mod counts;
mod deliveries;
mod error;
mod masters;
mod orders;
mod stock;
mod waves;

use axum::{
    Router,
    extract::{FromRequest, State},
    http::StatusCode,
    routing::get,
};
use stowra_db::Db;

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

/// What a successful request answers with.
type Answer<T> = Result<axum::Json<T>, ApiError>;

fn created<T>(value: T) -> Created<T> {
    Ok((StatusCode::CREATED, axum::Json(value)))
}

pub fn router(db: Db, admin_token: &str) -> Router {
    Router::new()
        .route("/health", get(health))
        .merge(counts::routes())
        .merge(deliveries::routes())
        .merge(masters::routes())
        .merge(orders::routes())
        .merge(stock::routes())
        .merge(waves::routes())
        .with_state(App {
            db,
            admin_token: admin_token.to_owned(),
        })
}

async fn health(State(app): State<App>) -> Result<&'static str, ApiError> {
    app.db.ping().await?;
    Ok("ok")
}
