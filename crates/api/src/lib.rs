//! REST API. Requests and answers are JSON.

mod access;
mod auth;
mod counts;
mod deliveries;
mod demo;
mod error;
mod labour;
mod masters;
mod openapi;
mod orders;
mod stock;
mod waves;
mod webhooks;

use aide::axum::{ApiRouter, routing::get_with};
use axum::{
    Router,
    extract::{FromRequest, State},
};
use stowra_db::Db;

use error::ApiError;
use openapi::{New, about, describe};

#[derive(Clone)]
struct App {
    db: Db,
    admin_token: String,
    /// Webhooks may go to addresses inside our network.
    private_webhooks: bool,
}

pub use demo::seed;
pub use webhooks::{send_due, send_forever};

/// `axum::Json`, with refusals in the same shape as all other errors.
#[derive(FromRequest, aide::OperationIo)]
#[from_request(via(axum::Json), rejection(ApiError))]
#[aide(input_with = "axum::Json<T>", json_schema)]
struct Json<T>(T);

type Created<T> = Result<New<T>, ApiError>;

/// What a successful request answers with.
type Answer<T> = Result<axum::Json<T>, ApiError>;

fn created<T>(value: T) -> Created<T> {
    Ok(New(value))
}

/// `private_webhooks` lets webhooks go to private addresses and over plain
/// http; for tests and local work only.
pub fn router(db: Db, admin_token: &str, private_webhooks: bool) -> Router {
    let api = ApiRouter::new()
        .api_route(
            "/health",
            get_with(health, about("Is the server up, with its database")),
        )
        .merge(access::routes())
        .merge(counts::routes())
        .merge(deliveries::routes())
        .merge(labour::routes())
        .merge(masters::routes())
        .merge(orders::routes())
        .merge(stock::routes())
        .merge(waves::routes());
    describe(api).with_state(App {
        db,
        admin_token: admin_token.to_owned(),
        private_webhooks,
    })
}

async fn health(State(app): State<App>) -> Result<&'static str, ApiError> {
    app.db.ping().await?;
    Ok("ok")
}
