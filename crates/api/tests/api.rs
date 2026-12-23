//! The whole API on a real PostgreSQL, with invented demo data.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_api::router;
use stowra_db::Db;
use tower::ServiceExt;

const ADMIN: &str = "test-admin-token";

/// Sends a request; a `null` body means GET.
async fn call(app: &Router, token: &str, path: &str, body: Value) -> (u16, Value) {
    let request = Request::builder()
        .method(if body.is_null() { "GET" } else { "POST" })
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn create(app: &Router, token: &str, path: &str, body: Value) -> Value {
    let (status, answer) = call(app, token, path, body).await;
    assert_eq!(status, 201, "{path}: {answer}");
    answer
}

fn id(value: &Value) -> &str {
    value["id"].as_str().unwrap()
}

#[sqlx::test(migrations = false)]
async fn receive_move_and_look_up_stock(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN);
    assert_eq!(call(&app, "", "/health", Value::Null).await.0, 200);

    let org = create(&app, ADMIN, "/v1/organizations", json!({"name": "Demo"})).await;
    let key = org["api_key"].as_str().unwrap();
    let warehouse = create(&app, key, "/v1/warehouses", json!({"name": "Main"})).await;
    let owner = json!({"name": "Demo Shop", "settings": {"pallets": "required"}});
    let owner = create(&app, key, "/v1/stock-owners", owner).await;

    let locations = format!("/v1/warehouses/{}/locations", id(&warehouse));
    let dock = create(&app, key, &locations, json!({"code": "receiving"})).await;
    assert_eq!(dock["kind"], "receiving");
    let rack = create(&app, key, &locations, json!({"code": "a-01-00-1"})).await;
    assert_eq!(
        (&rack["code"], &rack["parts"]["column"]),
        (&json!("A-01-00-1"), &json!(1))
    );
    let (status, error) = call(&app, key, &locations, json!({"code": "A-01-05-1"})).await;
    assert_eq!((status, &error["code"]), (422, &json!("invalid_location")));
    let (status, _) = call(&app, key, &locations, json!({"code": "A-01-00-1"})).await;
    assert_eq!(status, 409);

    let materials = format!("/v1/stock-owners/{}/materials", id(&owner));
    let material = json!({"code": "chair-1", "name": "Chair"});
    let material = create(&app, key, &materials, material).await;
    assert_eq!(material["code"], "CHAIR-1");

    let receipts = format!("/v1/warehouses/{}/receipts", id(&warehouse));
    let mut receipt = json!({
        "id": "0190a000-0000-7000-8000-000000000001",
        "stock_owner_id": id(&owner), "material_id": id(&material),
        "to_location_id": id(&dock), "quantity": 10,
    });
    let (status, error) = call(&app, key, &receipts, receipt.clone()).await;
    assert_eq!((status, &error["field"]), (422, &json!("hu")));
    receipt["hu"] = json!("pal-1");
    create(&app, key, &receipts, receipt.clone()).await;
    create(&app, key, &receipts, receipt).await; // the phone sent it twice

    let moves = format!("/v1/warehouses/{}/moves", id(&warehouse));
    let mut relocation = json!({
        "stock_owner_id": id(&owner), "material_id": id(&material), "hu": "PAL-1",
        "from_location_id": id(&dock), "to_location_id": id(&rack), "quantity": 11,
    });
    let (status, error) = call(&app, key, &moves, relocation.clone()).await;
    assert_eq!((status, &error["available"]), (409, &json!(10)));
    relocation["quantity"] = json!(10);
    create(&app, key, &moves, relocation).await;

    let at = |location: &Value| format!("/v1/locations/{}/stock", id(location));
    assert_eq!(
        call(&app, key, &at(&dock), Value::Null).await,
        (200, json!([]))
    );
    let (_, on_rack) = call(&app, key, &at(&rack), Value::Null).await;
    assert_eq!(on_rack[0]["quantity"], 10);
    assert_eq!(on_rack[0]["hu"], "PAL-1");
    let by_material = format!("/v1/materials/{}/stock", id(&material));
    assert_eq!(
        call(&app, key, &by_material, Value::Null).await,
        (200, on_rack)
    );

    // Another organization cannot see or touch any of it.
    let other = create(&app, ADMIN, "/v1/organizations", json!({"name": "Other"})).await;
    let other = other["api_key"].as_str().unwrap();
    for path in [at(&rack), by_material] {
        assert_eq!(call(&app, other, &path, Value::Null).await.0, 404);
    }
    let code = json!({"code": "A-01-10-1"});
    assert_eq!(call(&app, other, &locations, code).await.0, 404);
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn wrong_tokens_and_bad_json_are_refused(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN);
    let name = json!({"name": "Demo"});
    let org = create(&app, ADMIN, "/v1/organizations", name.clone()).await;
    let key = org["api_key"].as_str().unwrap();

    for token in ["", "test-admin-tokem", key] {
        assert_eq!(
            call(&app, token, "/v1/organizations", name.clone()).await.0,
            401
        );
    }
    let mut forged = key.to_owned();
    forged.replace_range(key.len() - 1.., "g");
    for token in ["", ADMIN, "stw_x_y", &forged] {
        assert_eq!(
            call(&app, token, "/v1/warehouses", name.clone()).await.0,
            401
        );
    }
    let typo = json!({"name": "Main", "settings": {"level_stpe": 10}});
    let (status, error) = call(&app, key, "/v1/warehouses", typo).await;
    assert_eq!((status, &error["code"]), (422, &json!("bad_request")));
    db.close().await;
}
