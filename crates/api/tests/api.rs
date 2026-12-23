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
    let method = if body.is_null() { "GET" } else { "POST" };
    send(app, token, method, path, body).await
}

async fn send(app: &Router, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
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
    let app = router(db.clone(), ADMIN, true);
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
    let app = router(db.clone(), ADMIN, true);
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

#[sqlx::test(migrations = false)]
async fn an_order_from_import_to_issue(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let org = create(&app, ADMIN, "/v1/organizations", json!({"name": "Demo"})).await;
    let key = org["api_key"].as_str().unwrap();
    let other = create(&app, ADMIN, "/v1/organizations", json!({"name": "Other"})).await;
    let other = other["api_key"].as_str().unwrap();
    let warehouse = create(&app, key, "/v1/warehouses", json!({"name": "Main"})).await;
    let in_warehouse = |what: &str| format!("/v1/warehouses/{}/{what}", id(&warehouse));
    let settings = json!({"serials": "required_at_issue", "serials_scanned_by": "both"});
    let owner = json!({"name": "Demo Shop", "settings": settings});
    let owner = create(&app, key, "/v1/stock-owners", owner).await;
    let materials = format!("/v1/stock-owners/{}/materials", id(&owner));
    let material = json!({"code": "LAMP", "name": "Lamp"});
    let material = create(&app, key, &materials, material).await;
    let mut places = vec![];
    for code in ["A-01-00-1", "A-01-10-1", "SHIPPING"] {
        places.push(create(&app, key, &in_warehouse("locations"), json!({"code": code})).await);
    }
    let [rack, upper, shipping] = &places[..] else {
        unreachable!()
    };
    let goods = |more: Value| {
        let mut body = json!({"stock_owner_id": id(&owner), "material_id": id(&material)});
        let more = more.as_object().unwrap().clone();
        body.as_object_mut().unwrap().extend(more);
        body
    };

    let receipt = goods(json!({"to_location_id": id(rack), "hu": "P1", "quantity": 3}));
    create(&app, key, &in_warehouse("receipts"), receipt).await;
    let pallet = json!({"stock_owner_id": id(&owner), "hu": "P1", "to_location_id": id(upper)});
    let (status, _) = call(&app, key, &in_warehouse("pallet-moves"), pallet).await;
    assert_eq!(status, 204);
    for (change, status) in [(0, 422), (-9, 409), (-1, 201)] {
        let correction = json!({"location_id": id(upper), "hu": "P1", "change": change,
                                "reason": "damaged"});
        let answer = call(&app, key, &in_warehouse("corrections"), goods(correction)).await;
        assert_eq!(answer.0, status, "{}", answer.1);
    }

    let mut order = json!({
        "stock_owner_id": id(&owner), "number": "SO-1", "recipient": "Demo Client",
        "planned_date": "2030-01-01", "lines": [{"material": "lamp", "quantity": 3}],
    });
    let orders = in_warehouse("orders");
    let (status, error) = call(&app, key, &orders, order.clone()).await;
    assert_eq!((status, &error["code"]), (409, &json!("not_enough_stock")));
    assert_eq!(error["lines"][0]["available"], 2);
    order["lines"][0]["quantity"] = json!(2);
    let imported = create(&app, key, &orders, order.clone()).await;
    let (status, again) = call(&app, key, &orders, order.clone()).await;
    assert_eq!((status, &again), (200, &imported));
    order["number"] = json!("SO-2");
    order["lines"][0]["material"] = json!("chair");
    let (status, error) = call(&app, key, &orders, order).await;
    assert_eq!((status, &error["code"]), (422, &json!("unknown_material")));

    let path = format!("/v1/orders/{}", id(&imported));
    let step = |what: &str| format!("{path}/{what}");
    let line = id(&imported["lines"][0]);
    let pick = json!({"reservation_id": id(&imported["reservations"][0]), "quantity": 2,
                      "to_location_id": id(shipping)});
    let scan = |serial: &str| json!({"order_line_id": line, "scanned_by": "operator", "serials": [serial]});

    // Another organization cannot see the order or do anything with it.
    let not_here = json!({"reservation_id": pick["reservation_id"]});
    for (path, body) in [
        (path.clone(), Value::Null),
        (step("release"), json!({})),
        (step("picks"), pick.clone()),
        (step("not-here"), not_here),
        (step("serials"), scan("S1")),
        (step("issue"), json!({})),
    ] {
        assert_eq!(call(&app, other, &path, body).await.0, 404, "{path}");
    }

    let (status, picked) = call(&app, key, &step("picks"), pick).await;
    assert_eq!(
        (status, &picked["reservations"][0]["picked"]),
        (200, &json!(true))
    );
    for serial in ["S1", "S/2", "S3"] {
        let expected = if serial == "S3" { 409 } else { 200 };
        assert_eq!(
            call(&app, key, &step("serials"), scan(serial)).await.0,
            expected
        );
    }
    let request = Request::delete(step("serials/S%2F2"))
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 200);
    let (status, error) = call(&app, key, &step("issue"), json!({})).await;
    assert_eq!((status, &error["code"]), (409, &json!("serial_count")));
    call(&app, key, &step("serials"), scan("S3")).await;
    let (status, issued) = call(&app, key, &step("issue"), json!({})).await;
    assert_eq!((status, &issued["status"]), (200, &json!("issued")));
    assert_eq!(issued["lines"][0]["issued"], 2);
    let at = format!("/v1/locations/{}/stock", id(shipping));
    assert_eq!(call(&app, key, &at, Value::Null).await, (200, json!([])));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_delivery_from_paste_to_close(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let org = create(&app, ADMIN, "/v1/organizations", json!({"name": "Demo"})).await;
    let key = org["api_key"].as_str().unwrap();
    let other = create(&app, ADMIN, "/v1/organizations", json!({"name": "Other"})).await;
    let other = other["api_key"].as_str().unwrap();
    let warehouse = create(&app, key, "/v1/warehouses", json!({"name": "Main"})).await;
    let in_warehouse = |what: &str| format!("/v1/warehouses/{}/{what}", id(&warehouse));
    let dock = json!({"code": "RECEIVING"});
    let dock = create(&app, key, &in_warehouse("locations"), dock).await;
    let settings = json!({"pallet_number_source": "delivery",
                          "delivery_columns": {"material": ["Teil"], "quantity": ["Menge"]}});
    let owner = json!({"name": "Demo Shop", "settings": settings});
    let owner = create(&app, key, "/v1/stock-owners", owner).await;

    let table = "Teil\tMenge\tPallet\nlamp\t3\tP1\n";
    let preview = format!("/v1/stock-owners/{}/delivery-preview", id(&owner));
    let (status, rows) = call(&app, key, &preview, json!({"table": table})).await;
    assert_eq!((status, &rows[0]["quantity"]), (200, &json!(3)));
    let (status, error) = call(&app, key, &preview, json!({"table": "Teil\nx"})).await;
    assert_eq!((status, &error["column"]), (422, &json!("quantity")));

    let body = json!({"stock_owner_id": id(&owner), "number": "D-1", "table": table});
    let deliveries = in_warehouse("deliveries");
    let delivery = create(&app, key, &deliveries, body.clone()).await;
    assert_eq!(delivery["lines"][0]["material_code"], "LAMP");
    assert_eq!(call(&app, key, &deliveries, body).await.0, 200);

    let path = format!("/v1/deliveries/{}", id(&delivery));
    let receive = json!({"to_location_id": id(&dock)});
    for (what, body) in [
        ("", Value::Null),
        ("/receive", receive.clone()),
        ("/close", json!({})),
    ] {
        assert_eq!(
            call(&app, other, &format!("{path}{what}"), body).await.0,
            404
        );
    }
    let (status, received) = call(&app, key, &format!("{path}/receive"), receive).await;
    assert_eq!(
        (status, &received["lines"][0]["received"]),
        (200, &json!(3))
    );
    let (_, left) = call(&app, key, &in_warehouse("putaway"), Value::Null).await;
    assert_eq!(
        (&left[0]["hu"], &left[0]["left"]),
        (&json!("P1"), &json!(3))
    );
    let (_, closed) = call(&app, key, &format!("{path}/close"), json!({})).await;
    assert_eq!(closed["status"], "closed");
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_wave_over_http(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let org = create(&app, ADMIN, "/v1/organizations", json!({"name": "Demo"})).await;
    let key = org["api_key"].as_str().unwrap();
    let other = create(&app, ADMIN, "/v1/organizations", json!({"name": "Other"})).await;
    let other = other["api_key"].as_str().unwrap();
    let warehouse = create(&app, key, "/v1/warehouses", json!({"name": "Main"})).await;
    let in_warehouse = |what: &str| format!("/v1/warehouses/{}/{what}", id(&warehouse));
    let owner = create(&app, key, "/v1/stock-owners", json!({"name": "Demo Shop"})).await;
    let locations = in_warehouse("locations");
    let rack = create(&app, key, &locations, json!({"code": "A-01-00-1"})).await;
    let table = create(&app, key, &locations, json!({"code": "SHIPPING"})).await;
    let materials = format!("/v1/stock-owners/{}/materials", id(&owner));
    let lamp = json!({"code": "LAMP", "name": "Lamp"});
    let lamp = create(&app, key, &materials, lamp).await;
    let receipt = json!({"stock_owner_id": id(&owner), "material_id": id(&lamp),
                         "to_location_id": id(&rack), "quantity": 5});
    create(&app, key, &in_warehouse("receipts"), receipt).await;
    let mut orders = vec![];
    for number in ["SO-1", "SO-2"] {
        let order = json!({"stock_owner_id": id(&owner), "number": number, "recipient": number,
            "planned_date": "2030-01-01", "lines": [{"material": "lamp", "quantity": 2}]});
        orders.push(create(&app, key, &in_warehouse("orders"), order).await["id"].clone());
    }
    let list = in_warehouse("orders?status=reserved&limit=1");
    let (status, page) = call(&app, key, &list, Value::Null).await;
    assert_eq!((status, &page[0]["number"]), (200, &json!("SO-2")));

    let wave = json!({"stock_owner_id": id(&owner), "order_ids": orders});
    let wave = create(&app, key, &in_warehouse("waves"), wave).await;
    let path = format!("/v1/waves/{}", id(&wave));
    let collect = json!({"from_location_id": id(&rack), "material_id": id(&lamp), "quantity": 4,
                         "to_location_id": id(&table)});
    for (what, body) in [
        ("", Value::Null),
        ("/collect", collect.clone()),
        ("/close", json!({})),
    ] {
        assert_eq!(
            call(&app, other, &format!("{path}{what}"), body).await.0,
            404
        );
    }
    let (_, mut wave) = call(&app, key, &format!("{path}/collect"), collect).await;
    for part in wave["to_distribute"].as_array().unwrap().clone() {
        let body = json!({"reservation_id": part["reservation_id"], "quantity": 2,
                          "to_location_id": id(&table), "to_hu": part["order_number"]});
        let (status, after) = call(&app, key, &format!("{path}/distribute"), body).await;
        assert_eq!(status, 200, "{after}");
        wave = after;
    }
    assert_eq!(wave["to_distribute"], json!([]));
    let (_, wave) = call(&app, key, &format!("{path}/close"), json!({})).await;
    assert_eq!(wave["status"], "closed");
    let cancel = format!("/v1/orders/{}/cancel", orders[0].as_str().unwrap());
    assert_eq!(call(&app, other, &cancel, json!({})).await.0, 404);
    let (status, order) = call(&app, key, &cancel, json!({})).await;
    assert_eq!((status, &order["status"]), (200, &json!("cancelled")));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_count_and_found_goods_over_http(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let org = create(&app, ADMIN, "/v1/organizations", json!({"name": "Demo"})).await;
    let key = org["api_key"].as_str().unwrap();
    let other = create(&app, ADMIN, "/v1/organizations", json!({"name": "Other"})).await;
    let other = other["api_key"].as_str().unwrap();
    let warehouse = create(&app, key, "/v1/warehouses", json!({"name": "Main"})).await;
    let in_warehouse = |what: &str| format!("/v1/warehouses/{}/{what}", id(&warehouse));
    let owner = create(&app, key, "/v1/stock-owners", json!({"name": "Demo Shop"})).await;
    let locations = in_warehouse("locations");
    let rack = create(&app, key, &locations, json!({"code": "A-01-00-1"})).await;
    let shipping = create(&app, key, &locations, json!({"code": "SHIPPING"})).await;
    let materials = format!("/v1/stock-owners/{}/materials", id(&owner));
    let lamp = json!({"code": "LAMP", "name": "Lamp"});
    let lamp = create(&app, key, &materials, lamp).await;
    let receipt = json!({"stock_owner_id": id(&owner), "material_id": id(&lamp),
                         "to_location_id": id(&rack), "quantity": 5});
    create(&app, key, &in_warehouse("receipts"), receipt).await;

    let body = json!({"stock_owner_id": id(&owner)});
    let count = create(&app, key, &in_warehouse("counts"), body).await;
    let path = format!("/v1/counts/{}", id(&count));
    let place = json!({"location_id": id(&rack), "lines": [{"material": "lamp", "quantity": 4}]});
    let export = format!("{path}/differences.csv");
    for (path, body) in [
        (path.clone(), Value::Null),
        (format!("{path}/places"), place.clone()),
        (format!("{path}/close"), json!({})),
        (export.clone(), Value::Null),
    ] {
        assert_eq!(call(&app, other, &path, body).await.0, 404);
    }
    let (status, counted) = call(&app, key, &format!("{path}/places"), place).await;
    assert_eq!(
        (status, &counted["lines"][0]["difference"]),
        (200, &json!(-1))
    );
    assert_eq!(call(&app, key, &export, Value::Null).await.0, 200);
    let (_, closed) = call(&app, key, &format!("{path}/close"), json!({})).await;
    assert_eq!(closed["status"], "closed");

    let order = json!({"stock_owner_id": id(&owner), "number": "SO-1", "recipient": "Client",
        "planned_date": "2030-01-01", "lines": [{"material": "lamp", "quantity": 2}]});
    let order = create(&app, key, &in_warehouse("orders"), order).await;
    let path = format!("/v1/orders/{}", id(&order));
    let body = json!({"reservation_id": id(&order["reservations"][0])});
    let (_, order) = call(&app, key, &format!("{path}/not-here"), body).await;
    let found = json!({"reservation_id": id(&order["reservations"][0]), "quantity": 2, "stays": 2,
        "found_at_location_id": id(&rack), "to_location_id": id(&shipping)});
    let found_path = format!("{path}/found");
    assert_eq!(call(&app, other, &found_path, found.clone()).await.0, 404);
    let (status, order) = call(&app, key, &found_path, found).await;
    assert_eq!(
        (status, &order["reservations"][0]["picked"]),
        (200, &json!(true))
    );
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn settings_steps_and_papers_over_http(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let app = router(db.clone(), ADMIN, true);
    let org = create(&app, ADMIN, "/v1/organizations", json!({"name": "Demo"})).await;
    let key = org["api_key"].as_str().unwrap();
    let other = create(&app, ADMIN, "/v1/organizations", json!({"name": "Other"})).await;
    let other = other["api_key"].as_str().unwrap();
    let warehouse = create(&app, key, "/v1/warehouses", json!({"name": "Main"})).await;
    let in_warehouse = |what: &str| format!("/v1/warehouses/{}/{what}", id(&warehouse));
    let owner = create(&app, key, "/v1/stock-owners", json!({"name": "Demo Shop"})).await;
    let of_owner = |what: &str| format!("/v1/stock-owners/{}/{what}", id(&owner));
    let locations = in_warehouse("locations");
    let rack = create(&app, key, &locations, json!({"code": "A-01-00-1"})).await;
    let lamp = json!({"code": "LAMP", "name": "Lamp"});
    let lamp = create(&app, key, &of_owner("materials"), lamp).await;
    let units = format!("/v1/materials/{}/units", id(&lamp));

    let new_owner = json!({"units": "packs", "labels": true, "process": {"packing": true}});
    let new_layout = json!({"location_entry": "barcode"});
    let changes = [
        (of_owner("settings"), new_owner),
        (units, json!([{"code": "box", "pieces": 6}])),
        (in_warehouse("settings"), new_layout),
    ];
    for (path, body) in &changes {
        let stranger = send(&app, other, "PUT", path, body.clone()).await;
        assert_eq!(stranger.0, 404, "{path}");
        let (status, answer) = send(&app, key, "PUT", path, body.clone()).await;
        assert_eq!(status, 200, "{path}: {answer}");
    }
    let find = in_warehouse("locations/find");
    let typed = json!({"code": "a-01-00-1", "scanned": false});
    assert_eq!(call(&app, key, &find, typed).await.0, 409);
    let scanned = json!({"code": "a-01-00-1", "scanned": true});
    let (_, found) = call(&app, key, &find, scanned).await;
    assert_eq!(found["id"], rack["id"]);
    for (path, field, value) in [
        ("/v1/warehouses".into(), "name", "Main"),
        ("/v1/stock-owners".into(), "name", "Demo Shop"),
        (in_warehouse("locations?limit=5"), "code", "A-01-00-1"),
        (of_owner("materials?after=KETTLE"), "code", "LAMP"),
    ] {
        let (status, rows) = call(&app, key, &path, Value::Null).await;
        assert_eq!((status, &rows[0][field]), (200, &json!(value)), "{path}");
        let (_, rows) = call(&app, other, &path, Value::Null).await;
        assert!(rows.get(0).is_none(), "{path} shows another organization");
    }

    let receipt = json!({"stock_owner_id": id(&owner), "material_id": id(&lamp), "hu": "P1",
                         "to_location_id": id(&rack), "quantity": 12});
    create(&app, key, &in_warehouse("receipts"), receipt).await;
    let size = json!({"stock_owner_id": id(&owner), "hu": "P1", "size": "EUR"});
    let sizes = in_warehouse("pallet-sizes");
    assert_eq!(send(&app, key, "PUT", &sizes, size).await.0, 204);
    let order = json!({"stock_owner_id": id(&owner), "number": "SO-1", "recipient": "Client",
        "planned_date": "2030-01-01",
        "lines": [{"material": "lamp", "quantity": 2, "unit": "box"}]});
    let order = create(&app, key, &in_warehouse("orders"), order).await;
    let task = &order["reservations"][0];
    assert_eq!(task["packs"], json!([{"count": 2, "unit": "BOX"}]));
    let path = |what: &str| format!("/v1/orders/{}/{what}", id(&order));
    let pick = json!({"reservation_id": id(task), "quantity": 12, "to_location_id": id(&rack),
                      "to_hu": "OUT-1"});
    let (_, order) = call(&app, key, &path("picks"), pick).await;
    assert_eq!(order["next_step"], "packing");
    let step = json!({"step": "packing"});
    assert_eq!(call(&app, other, &path("steps"), step.clone()).await.0, 404);
    assert_eq!(call(&app, key, &path("steps"), step.clone()).await.0, 200);
    let undo = path("steps/packing");
    let (_, undone) = send(&app, key, "DELETE", &undo, Value::Null).await;
    assert_eq!(undone["steps"], json!([]));
    call(&app, key, &path("steps"), step).await;
    assert_eq!(call(&app, key, &path("issue"), json!({})).await.0, 200);
    for (paper, quantity) in [
        ("labels", "/0/goods/0/quantity"),
        ("delivery-note", "/lines/0/delivered"),
    ] {
        assert_eq!(call(&app, other, &path(paper), Value::Null).await.0, 404);
        let (_, paper) = call(&app, key, &path(paper), Value::Null).await;
        assert_eq!(paper.pointer(quantity), Some(&json!(12)));
    }
    db.close().await;
}
