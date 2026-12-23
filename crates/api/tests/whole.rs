//! The API as a whole: its description, its locks, and the demo companies.

use std::collections::HashSet;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_api::{router, seed};
use stowra_db::Db;
use tower::ServiceExt;

const ADMIN: &str = "test-admin-token";

async fn call(app: &Router, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let request = Request::builder()
        .method(method.to_uppercase().as_str())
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

/// `(method, path, operation)` of everything in the description.
fn operations(description: &Value) -> Vec<(&str, &str, &Value)> {
    let paths = description["paths"].as_object().unwrap();
    paths
        .iter()
        .flat_map(|(path, methods)| {
            let methods = methods.as_object().unwrap().iter();
            methods.map(move |(method, operation)| (method.as_str(), path.as_str(), operation))
        })
        .collect()
}

fn refs(value: &Value, found: &mut HashSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(target)) = map.get("$ref") {
                found.insert(target.clone());
            }
            map.values().for_each(|value| refs(value, found));
        }
        Value::Array(list) => list.iter().for_each(|value| refs(value, found)),
        _ => {}
    }
}

#[sqlx::test(migrations = false)]
async fn the_description_is_complete(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (status, api) = call(&app, "", "GET", "/openapi.json", Value::Null).await;
    assert_eq!(status, 200);
    let operations = operations(&api);
    assert!(operations.len() >= 60, "{}", operations.len());
    for (method, path, operation) in operations {
        assert!(operation["summary"].is_string(), "{method} {path}");
        let open = ["/health", "/v1/login"].contains(&path);
        assert_eq!(operation["security"].is_null(), open, "{method} {path}");
        let parameters = operation["parameters"].as_array().unwrap();
        for name in path.split(['{', '}']).skip(1).step_by(2) {
            let count = parameters.iter().filter(|p| p["name"] == name).count();
            assert_eq!(count, 1, "{method} {path}: {name}");
        }
        let responses = operation["responses"].as_object().unwrap();
        let good = responses.keys().any(|code| code.starts_with('2'));
        assert!(good && responses.contains_key("default"), "{method} {path}");
    }
    let mut targets = HashSet::new();
    refs(&api, &mut targets);
    assert!(targets.len() > 40);
    for target in targets {
        let pointer = target.strip_prefix('#').unwrap();
        assert!(api.pointer(pointer).is_some(), "{target} leads nowhere");
    }
    db.close().await;
}

/// Whatever is added later, this test asks it for a token too.
#[sqlx::test(migrations = false)]
async fn every_door_is_locked(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let organization = json!({"name": "Demo"});
    let (_, org) = call(&app, ADMIN, "POST", "/v1/organizations", organization).await;
    let key = org["api_key"].as_str().unwrap();
    // A key for nothing but webhooks and settings opens only what says so.
    let body = json!({"name": "narrow", "permissions": ["manage"]});
    let (_, narrow) = call(&app, key, "POST", "/v1/api-keys", body).await;
    let narrow = narrow["token"].as_str().unwrap();

    let (_, api) = call(&app, "", "GET", "/openapi.json", Value::Null).await;
    for (method, path, operation) in operations(&api) {
        if operation["security"].is_null() {
            continue;
        }
        let path = path
            .replace("{id}", "00000000-0000-7000-8000-000000000000")
            .replace(['{', '}'], "");
        let (status, _) = call(&app, "", method, &path, Value::Null).await;
        assert_eq!(status, 401, "{method} {path} without a token");
        let needs = operation["description"].as_str().unwrap_or("nothing");
        let (status, _) = call(&app, narrow, method, &path, Value::Null).await;
        match needs {
            "nothing" => assert!(["/v1/me", "/v1/me/password", "/v1/logout"].contains(&&*path)),
            "Needs the permission `manage`." => assert!(![401, 403].contains(&status), "{path}"),
            "Needs the admin token of the platform." => assert_eq!(status, 401),
            _ => assert_eq!(status, 403, "{method} {path}: {needs}"),
        }
    }
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn demo_companies(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, server).await });
    let logins = seed(&url, ADMIN).await.unwrap();
    server.abort();

    let keys: Vec<&str> = logins
        .lines()
        .filter_map(|line| line.trim().strip_prefix("API key: "))
        .collect();
    let mut statuses = vec![];
    for key in &keys {
        let (_, warehouses) = call(&app, key, "GET", "/v1/warehouses", Value::Null).await;
        let id = warehouses[0]["id"].as_str().unwrap();
        let path = format!("/v1/warehouses/{id}/orders");
        let (_, orders) = call(&app, key, "GET", &path, Value::Null).await;
        let of_company: Vec<String> = orders
            .as_array()
            .unwrap()
            .iter()
            .map(|order| order["status"].as_str().unwrap().to_owned())
            .collect();
        statuses.push(of_company.join(" "));
    }
    assert_eq!(
        statuses,
        ["reserved reserved issued", "reserved issued issued"]
    );
    db.close().await;
}
