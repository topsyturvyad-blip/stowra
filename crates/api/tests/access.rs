//! Users, rights, the audit log and webhooks, on a real PostgreSQL.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, Ordering},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Request, StatusCode, header},
    routing::post,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_api::{router, send_due};
use stowra_db::Db;
use tower::ServiceExt;

const ADMIN: &str = "test-admin-token";
const PASSWORD: &str = "demo password 1";

async fn call(app: &Router, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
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

/// `(organization id, key with all rights)`
async fn organization(app: &Router) -> (Value, String) {
    let body = json!({"name": "Demo"});
    let (_, org) = call(app, ADMIN, "POST", "/v1/organizations", body).await;
    (org["id"].clone(), org["api_key"].as_str().unwrap().into())
}

async fn user(app: &Router, key: &str, login: &str, role: &str) -> Value {
    let body = json!({"login": login, "name": login, "role": role, "password": PASSWORD});
    let (status, user) = call(app, key, "POST", "/v1/users", body).await;
    assert_eq!(status, 201, "{user}");
    assert!(!user.to_string().contains("password"));
    user
}

async fn log_in(app: &Router, org: &Value, login: &str, password: &str) -> (u16, String) {
    let body = json!({"organization_id": org, "login": login, "password": password});
    let (status, session) = call(app, "", "POST", "/v1/login", body).await;
    let token = session["token"].as_str().unwrap_or_default();
    (status, token.into())
}

#[sqlx::test(migrations = false)]
async fn users_log_in_and_out(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (org, key) = organization(&app).await;
    let (other_org, _) = organization(&app).await;
    let owner = user(&app, &key, "Olivia", "owner").await;
    let operator = user(&app, &key, "omar", "operator").await;
    let me = async |token: &str| call(&app, token, "GET", "/v1/me", Value::Null).await;

    assert_eq!(log_in(&app, &org, "omar", "wrong password").await.0, 401);
    assert_eq!(log_in(&app, &org, "nobody", PASSWORD).await.0, 401);
    assert_eq!(log_in(&app, &other_org, "omar", PASSWORD).await.0, 401);
    let (status, token) = log_in(&app, &org, " OMAR ", PASSWORD).await;
    assert_eq!(status, 200);
    assert_eq!(me(&token).await.1["role"], "operator");
    // The secret of one organization does not open another.
    let foreign = token.replace(
        &org.as_str().unwrap().replace('-', ""),
        &other_org.as_str().unwrap().replace('-', ""),
    );
    assert_ne!(foreign, token);
    assert_eq!(me(&foreign).await.0, 401);
    let logout = call(&app, &token, "POST", "/v1/logout", Value::Null).await;
    assert_eq!(logout.0, 204);
    assert_eq!(me(&token).await.0, 401);

    // Own password: needs the old one, ends the session.
    let (_, token) = log_in(&app, &org, "omar", PASSWORD).await;
    let change = async |old: &str, new: &str| {
        let body = json!({"old": old, "new": new});
        call(&app, &token, "PUT", "/v1/me/password", body).await.0
    };
    assert_eq!(change("wrong password", "new password 2").await, 403);
    assert_eq!(change(PASSWORD, "short").await, 409);
    assert_eq!(change(PASSWORD, "new password 2").await, 204);
    assert_eq!(me(&token).await.0, 401);
    let (_, token) = log_in(&app, &org, "omar", "new password 2").await;

    // Switched off: logged out at once.
    let path = |user: &Value| format!("/v1/users/{}", user["id"].as_str().unwrap());
    let off = json!({"active": false});
    let (_, changed) = call(&app, &key, "PUT", &path(&operator), off.clone()).await;
    assert_eq!(changed["active"], false);
    assert_eq!(me(&token).await.0, 401);
    assert_eq!(log_in(&app, &org, "omar", "new password 2").await.0, 401);
    // The last owner stays.
    let (status, _) = call(&app, &key, "PUT", &path(&owner), off).await;
    assert_eq!(status, 409);

    // Too many wrong passwords lock even the right one out.
    for _ in 0..10 {
        log_in(&app, &org, "olivia", "wrong password").await;
    }
    assert_eq!(log_in(&app, &org, "olivia", PASSWORD).await.0, 401);
    let again = json!({"active": true}); // the owner's help unlocks
    call(&app, &key, "PUT", &path(&owner), again).await;
    assert_eq!(log_in(&app, &org, "olivia", PASSWORD).await.0, 200);
    db.close().await;
}

/// One request per right, and who may send it.
#[sqlx::test(migrations = false)]
async fn each_role_does_its_own_work(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (org, key) = organization(&app).await;
    let nothing = "00000000-0000-7000-8000-000000000000";
    let requests = [
        ("read", "GET", "/v1/warehouses".to_string()),
        ("work", "POST", format!("/v1/deliveries/{nothing}/close")),
        ("import", "POST", format!("/v1/orders/{nothing}/cancel")),
        ("manage", "DELETE", format!("/v1/webhooks/{nothing}")),
        ("audit", "GET", "/v1/audit".to_string()),
        ("users", "GET", "/v1/api-keys".to_string()),
    ];
    for (role, rights) in [
        ("owner", "read work import manage audit users"),
        ("admin", "read work import manage audit"),
        ("operator", "read work"),
        ("auditor", "read audit"),
    ] {
        user(&app, &key, role, role).await;
        let (_, token) = log_in(&app, &org, role, PASSWORD).await;
        for (right, method, path) in &requests {
            let (status, _) = call(&app, &token, method, path, json!({})).await;
            let allowed = rights.split(' ').any(|r| r == *right);
            assert_eq!(status != 403, allowed, "{role} {method} {path}: {status}");
        }
    }

    // A key gives away only what it has.
    let new_key = async |by: &str, permissions: Value| {
        let body = json!({"name": "shop", "permissions": permissions});
        call(&app, by, "POST", "/v1/api-keys", body).await
    };
    let (_, users_only) = new_key(&key, json!(["users"])).await;
    let users_only = users_only["token"].as_str().unwrap().to_string();
    assert_eq!(new_key(&users_only, json!(["users", "read"])).await.0, 409);
    let boss = json!({"login": "x", "name": "x", "role": "owner", "password": PASSWORD});
    let (status, _) = call(&app, &users_only, "POST", "/v1/users", boss).await;
    assert_eq!(status, 409);
    let (_, read_only) = new_key(&key, json!(["read"])).await;
    let token = read_only["token"].as_str().unwrap();
    let list = async || call(&app, token, "GET", "/v1/warehouses", Value::Null).await;
    assert_eq!(list().await.0, 200);
    let path = format!("/v1/api-keys/{}", read_only["id"].as_str().unwrap());
    assert_eq!(call(&app, &key, "DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(list().await.0, 401);
    db.close().await;
}

/// A warehouse with one owner, one place and 5 lamps received by `token`.
async fn five_lamps(app: &Router, token: &str) -> (Value, Value, Value) {
    let create = async |path: &str, body: Value| {
        let (status, answer) = call(app, token, "POST", path, body).await;
        assert_eq!(status, 201, "{path}: {answer}");
        answer
    };
    let warehouse = create("/v1/warehouses", json!({"name": "Main"})).await;
    let settings = json!({"serials": "optional", "serials_scanned_by": "admin"});
    let owner = json!({"name": "Demo Shop", "settings": settings});
    let owner = create("/v1/stock-owners", owner).await;
    let base = format!("/v1/warehouses/{}", warehouse["id"].as_str().unwrap());
    let place = json!({"code": "A-01-00-1"});
    let place = create(&format!("{base}/locations"), place).await;
    let path = format!(
        "/v1/stock-owners/{}/materials",
        owner["id"].as_str().unwrap()
    );
    let lamp = create(&path, json!({"code": "LAMP", "name": "Lamp"})).await;
    let receipt = json!({"stock_owner_id": owner["id"], "material_id": lamp["id"],
                         "to_location_id": place["id"], "quantity": 5});
    create(&format!("{base}/receipts"), receipt).await;
    let order = json!({"stock_owner_id": owner["id"], "number": "SO-1", "recipient": "Client",
        "planned_date": "2030-01-01", "lines": [{"material": "lamp", "quantity": 2}]});
    let order = create(&format!("{base}/orders"), order).await;
    (warehouse, owner, order)
}

#[sqlx::test(migrations = false)]
async fn the_log_says_who_did_it(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (org, key) = organization(&app).await;
    user(&app, &key, "ada", "admin").await;
    user(&app, &key, "omar", "operator").await;
    let (_, ada) = log_in(&app, &org, "ada", PASSWORD).await;
    let (_, omar) = log_in(&app, &org, "omar", PASSWORD).await;
    let (warehouse, _, order) = five_lamps(&app, &ada).await;

    // The user's role counts, whatever the request says.
    let scan = json!({"order_line_id": order["lines"][0]["id"], "scanned_by": "admin",
                      "serials": ["S1"]});
    let path = format!("/v1/orders/{}/serials", order["id"].as_str().unwrap());
    let (status, _) = call(&app, &omar, "POST", &path, scan.clone()).await;
    assert_eq!(status, 422);
    assert_eq!(call(&app, &ada, "POST", &path, scan).await.0, 200);

    let path = format!(
        "/v1/warehouses/{}/movements",
        warehouse["id"].as_str().unwrap()
    );
    let (_, movements) = call(&app, &omar, "GET", &path, Value::Null).await;
    assert_eq!(movements[0]["actor_name"], "ada");
    assert_eq!(movements[0]["to_location"], "A-01-00-1");

    let (_, log) = call(&app, &ada, "GET", "/v1/audit?limit=1000", Value::Null).await;
    let rows = log.as_array().unwrap();
    let by_ada: Vec<&str> = rows
        .iter()
        .filter(|row| row["actor_name"] == "ada")
        .map(|row| row["record"].as_str().unwrap())
        .collect();
    for record in [
        "serial",
        "outbound_order",
        "material",
        "location",
        "stock_owner",
    ] {
        assert!(by_ada.contains(&record), "{record} is not in {by_ada:?}");
    }
    assert!(rows.iter().any(|row| row["actor_name"] == "first key"));
    let text = log.to_string();
    for secret in ["argon2", "token_hash", "password_hash"] {
        assert!(!text.contains(secret), "the log shows {secret}");
    }
    let of_order = format!("/v1/audit?record_id={}", order["id"].as_str().unwrap());
    let (_, log) = call(&app, &ada, "GET", &of_order, Value::Null).await;
    assert_eq!(log[0]["changes"], json!({"status": "reserved"}));
    db.close().await;
}

type Received = Arc<Mutex<Vec<(HeaderMap, String)>>>;

/// A customer's server that answers with `status`.
async fn customer(status: Arc<AtomicU16>) -> (String, Received) {
    let received = Received::default();
    let hook = async |State((status, received)): State<(Arc<AtomicU16>, Received)>,
                      headers: HeaderMap,
                      body: String| {
        received.lock().unwrap().push((headers, body));
        StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap()
    };
    let app = Router::new()
        .route("/hook", post(hook))
        .with_state((status, received.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, received)
}

#[sqlx::test(migrations = false)]
async fn webhooks_arrive_signed_and_are_repeated(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (_, key) = organization(&app).await;
    let status = Arc::new(AtomicU16::new(500));
    let (url, received) = customer(status.clone()).await;

    let strict = router(db.clone(), ADMIN, false);
    let body = json!({"url": url, "events": ["order.reserved"]});
    let (refused, _) = call(&strict, &key, "POST", "/v1/webhooks", body.clone()).await;
    assert_eq!(refused, 409);
    let typo = json!({"url": url, "events": ["order.reservd"]});
    assert_eq!(call(&app, &key, "POST", "/v1/webhooks", typo).await.0, 409);
    let (_, hook) = call(&app, &key, "POST", "/v1/webhooks", body).await;
    let secret = hook["secret"].as_str().unwrap();
    let (_, stranger) = organization(&app).await;
    let (_, hooks) = call(&app, &stranger, "GET", "/v1/webhooks", Value::Null).await;
    assert_eq!(hooks, json!([]));

    let (_, _, order) = five_lamps(&app, &key).await;
    assert_eq!(send_due(&db, true).await.unwrap(), 1); // order.new was not asked for
    assert_eq!(send_due(&db, true).await.unwrap(), 0); // the next try is in a minute
    let id = hook["id"].as_str().unwrap();
    let path = format!("/v1/webhooks/{id}/deliveries");
    let (_, events) = call(&app, &key, "GET", &path, Value::Null).await;
    assert_eq!(events[0]["delivered_at"], Value::Null);
    assert!(events[0]["next_attempt_at"].is_string());
    let error = events[0]["last_error"].as_str().unwrap();
    assert!(error.contains("500"), "{error}");

    status.store(200, Ordering::SeqCst);
    let retry = format!(
        "/v1/webhook-deliveries/{}/retry",
        events[0]["id"].as_str().unwrap()
    );
    let (refused, _) = call(&app, &stranger, "POST", &retry, Value::Null).await;
    assert_eq!(refused, 404);
    assert_eq!(call(&app, &key, "POST", &retry, Value::Null).await.0, 204);
    assert_eq!(send_due(&db, true).await.unwrap(), 1);
    let (_, events) = call(&app, &key, "GET", &path, Value::Null).await;
    assert!(events[0]["delivered_at"].is_string());
    assert_eq!(events[0]["next_attempt_at"], Value::Null);

    let received = received.lock().unwrap().clone();
    assert_eq!(received.len(), 2);
    let (headers, body) = &received[1];
    let event: Value = serde_json::from_str(body).unwrap();
    assert_eq!(event["event"], "order.reserved");
    assert_eq!(event["data"]["id"], order["id"]);
    let first: Value = serde_json::from_str(&received[0].1).unwrap();
    assert_eq!(first["id"], event["id"]); // the customer can tell it is the same
    let signature = headers["stowra-signature"].to_str().unwrap();
    let (time, hex) = signature
        .strip_prefix("t=")
        .and_then(|rest| rest.split_once(",v1="))
        .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{time}.{body}").as_bytes());
    let expected: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(hex, expected);

    let path = format!("/v1/webhooks/{id}");
    assert_eq!(call(&app, &key, "DELETE", &path, Value::Null).await.0, 204);
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn work_is_measured_by_person(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (org, key) = organization(&app).await;
    let (_, stranger) = organization(&app).await;
    let mut tokens = vec![];
    for name in ["ada", "bob", "cid"] {
        user(&app, &key, name, "admin").await;
        tokens.push(log_in(&app, &org, name, PASSWORD).await.1);
    }
    let (warehouse, _, order) = five_lamps(&app, &tokens[0]).await;
    let base = format!("/v1/warehouses/{}", warehouse["id"].as_str().unwrap());
    // A shift around the clock, so that the test works at any hour.
    let settings = json!({
        "shifts": [{"name": "all day", "start": "00:00:00", "end": "23:59:59"},
                   {"name": "last second", "start": "23:59:59", "end": "00:00:00"}],
        "norms": [{"work": "receipt", "seconds_per_task": 60, "seconds_per_piece": 6},
                  {"work": "pick", "seconds_per_task": 30}]});
    let path = format!("{base}/settings");
    assert_eq!(call(&app, &key, "PUT", &path, settings).await.0, 200);
    let task = &order["reservations"][0];
    let pick = json!({"reservation_id": task["id"], "quantity": 2,
                      "to_location_id": task["location_id"], "to_hu": "OUT-1"});
    let path = format!("/v1/orders/{}/picks", order["id"].as_str().unwrap());
    assert_eq!(call(&app, &tokens[1], "POST", &path, pick).await.0, 200);

    let log = |hours: i64| {
        let end = chrono::Utc::now();
        json!({"id": uuid::Uuid::now_v7(), "work": "Cleaning", "ended_at": end,
               "started_at": end - chrono::TimeDelta::hours(hours)})
    };
    let path = format!("{base}/work-log");
    assert_eq!(call(&app, &tokens[2], "POST", &path, log(17)).await.0, 409);
    assert_eq!(call(&app, &key, "POST", &path, log(1)).await.0, 403);
    assert_eq!(call(&app, &stranger, "POST", &path, log(1)).await.0, 403);
    let body = log(1);
    let (_, first) = call(&app, &tokens[2], "POST", &path, body.clone()).await;
    let (_, again) = call(&app, &tokens[2], "POST", &path, body).await;
    assert_eq!(first, again);
    let own = format!("/v1/work-log/{}", first["id"].as_str().unwrap());
    let (status, _) = call(&app, &tokens[1], "DELETE", &own, Value::Null).await;
    assert_eq!(status, 404);

    let today = chrono::Utc::now().date_naive();
    let from = today - chrono::Days::new(1);
    let path = format!("{base}/performance?from={from}&to={today}");
    let (status, people) = call(&app, &key, "GET", &path, Value::Null).await;
    assert_eq!(status, 200, "{people}");
    let seen: Vec<_> = people
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["name"].as_str().unwrap(), p["normed_seconds"].as_i64()))
        .collect();
    assert_eq!(
        seen,
        [("ada", Some(90)), ("bob", Some(30)), ("cid", Some(0))]
    );
    assert_eq!(people[0]["work"][0]["work"], "receipt");
    assert_eq!(people[0]["tasks_outside_shifts"], 0);
    assert!(people[0]["percent_of_role"].as_i64() > Some(100));
    let (status, _) = call(&app, &stranger, "GET", &path, Value::Null).await;
    assert_eq!(status, 404);
    let long = format!("{base}/performance?from=2020-01-01&to={today}");
    assert_eq!(call(&app, &key, "GET", &long, Value::Null).await.0, 409);
    let (status, _) = call(&app, &tokens[2], "DELETE", &own, Value::Null).await;
    assert_eq!(status, 204);
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn guessing_many_passwords_at_once_does_not_help(
    _: PgPoolOptions,
    options: PgConnectOptions,
) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (org, key) = organization(&app).await;
    user(&app, &key, "olivia", "owner").await;
    let mut guesses = tokio::task::JoinSet::new();
    for _ in 0..30 {
        let (app, org) = (app.clone(), org.clone());
        guesses.spawn(async move { log_in(&app, &org, "olivia", "wrong password").await.0 });
    }
    assert_eq!(guesses.join_all().await, [401; 30]);
    assert_eq!(log_in(&app, &org, "olivia", PASSWORD).await.0, 401); // locked
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn strange_input_is_refused_politely(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let (org, key) = organization(&app).await;
    assert_eq!(log_in(&app, &org, "\0", PASSWORD).await.0, 422);
    let (warehouse, owner, _) = five_lamps(&app, &key).await;
    let base = format!("/v1/warehouses/{}", warehouse["id"].as_str().unwrap());
    let far = "%2B262142-12-31";
    for (path, expected) in [
        (format!("{base}/performance?from={far}&to={far}"), 409),
        ("/v1/audit?record_id=%00".to_string(), 422),
    ] {
        let (status, _) = call(&app, &key, "GET", &path, Value::Null).await;
        assert_eq!(status, expected, "{path}");
    }
    let order = json!({"stock_owner_id": owner["id"], "number": "SO-2", "recipient": "Client",
        "planned_date": "-9999-01-01", "lines": [{"material": "lamp", "quantity": 1}]});
    let (status, _) = call(&app, &key, "POST", &format!("{base}/orders"), order).await;
    assert_eq!(status, 422);
    db.close().await;
}
