use std::env;

use sqlx::postgres::PgConnectOptions;
use stowra_api::{router, send_forever};
use stowra_db::Db;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let required = |name: &str| env::var(name).map_err(|_| format!("{name} is not set"));
    let options: PgConnectOptions = required("DATABASE_URL")?.parse()?;
    let admin_token = required("STOWRA_ADMIN_TOKEN")?;
    if admin_token.len() < 16 {
        return Err("STOWRA_ADMIN_TOKEN must have at least 16 characters".into());
    }
    let address = env::var("STOWRA_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".into());

    let db = Db::connect(options).await?;
    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("listening on http://{}", listener.local_addr()?);
    let private_webhooks = env::var("STOWRA_PRIVATE_WEBHOOKS").is_ok_and(|value| value == "1");
    tokio::spawn(send_forever(db.clone(), private_webhooks));
    axum::serve(listener, router(db, &admin_token, private_webhooks)).await?;
    Ok(())
}
