//! Fills a running server with demo data and prints how to log in.

use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let token = env::var("STOWRA_ADMIN_TOKEN").map_err(|_| "STOWRA_ADMIN_TOKEN is not set")?;
    let url = env::var("STOWRA_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    println!("{}", stowra_api::seed(&url, &token).await?);
    Ok(())
}
