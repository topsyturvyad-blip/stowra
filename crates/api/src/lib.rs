//! REST API. Requests and answers are JSON.

mod access;
mod auth;
mod counts;
mod deliveries;
mod error;
mod labour;
mod masters;
mod orders;
mod stock;
mod waves;
mod webhooks;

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
    /// Webhooks may go to addresses inside our network.
    private_webhooks: bool,
}

pub use webhooks::{send_due, send_forever};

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

/// `private_webhooks` lets webhooks go to private addresses and over plain
/// http; for tests and local work only.
pub fn router(db: Db, admin_token: &str, private_webhooks: bool) -> Router {
    Router::new()
        .route("/health", get(health))
        .merge(access::routes())
        .merge(counts::routes())
        .merge(deliveries::routes())
        .merge(labour::routes())
        .merge(masters::routes())
        .merge(orders::routes())
        .merge(stock::routes())
        .merge(waves::routes())
        .with_state(App {
            db,
            admin_token: admin_token.to_owned(),
            private_webhooks,
        })
}

async fn health(State(app): State<App>) -> Result<&'static str, ApiError> {
    app.db.ping().await?;
    Ok("ok")
}
