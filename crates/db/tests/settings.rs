//! Every setting must change what the system does. A setting without a case
//! here fails `every_setting_acts`.

use chrono::{NaiveDate, TimeDelta, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{
    CollectRequest, Days, Db, DbError, IssueRequest, NewWave, NotHereRequest, OrderView,
    PalletSizeRequest, ReceiveRequest, StepRequest, StockFilter,
};
use stowra_domain::{
    Action, Error, Item, LocationId, Movement, MovementId, NewOrderLine, OrderId, Packs,
    ProcessSteps, Quantity, ReservationId, Role, Step, StockOwnerSettings, Unit, Units, UserRole,
    WarehouseSettings,
};

mod common;
use common::{Demo, announce, row};

/// `{"a": {"b": 1}}` has the one setting `a.b`.
fn names(prefix: &str, settings: &Value, all: &mut Vec<String>) {
    for (name, value) in settings.as_object().unwrap() {
        let name = format!("{prefix}{name}");
        match value {
            Value::Object(_) => names(&format!("{name}."), value, all),
            _ => all.push(name),
        }
    }
}

fn with<T: Default + Serialize + DeserializeOwned>(changes: &[(&str, &Value)]) -> T {
    let mut settings = json!(T::default());
    for (name, value) in changes {
        *settings
            .pointer_mut(&format!("/{}", name.replace('.', "/")))
            .unwrap() = (*value).clone();
    }
    serde_json::from_value(settings).unwrap()
}

fn all_names<T: Default + Serialize>() -> Vec<String> {
    let mut all = vec![];
    names("", &json!(T::default()), &mut all);
    all
}

/// Values to compare, and other settings the case needs.
fn owner_case(name: &str) -> (Value, Value) {
    let columns = |own| (json!([own, ["#10"]]), json!({}));
    let on_off = || (json!([true, false]), json!({}));
    match name {
        "pallets" => (json!(["none", "optional", "required"]), json!({})),
        "pallet_number_source" => (
            json!(["delivery", "generated", "manual"]),
            json!({"pallets": "required"}),
        ),
        "serials" => (json!(["no", "optional", "required_at_issue"]), json!({})),
        "serials_scanned_by" => (
            json!(["operator", "admin", "both"]),
            json!({"serials": "optional"}),
        ),
        "batches" => (json!(["no", "yes", "exact_no_substitution"]), json!({})),
        "expiry" => (json!(["no", "fefo"]), json!({})),
        "units" => (json!(["pieces_only", "packs"]), json!({})),
        "reserve_at" => (json!(["order_import", "release"]), json!({})),
        "pick_strategy" => (
            json!([
                ["exact_quantity"],
                ["lowest_level"],
                ["whole_pallet", "lowest_level"],
                ["smallest_covering_pallet"]
            ]),
            json!({}),
        ),
        "partial_issue" | "labels" | "wrapping" => on_off(),
        "material_code.uppercase" | "material_code.strip_leading_zeros" => on_off(),
        "material_code.remove_characters" => (json!(["", "-"]), json!({})),
        "delivery_columns.header" => on_off(),
        "delivery_columns.material" => columns(json!(["material"])),
        "delivery_columns.name" => columns(json!(["name"])),
        "delivery_columns.quantity" => columns(json!(["quantity"])),
        "delivery_columns.unit" => columns(json!(["unit"])),
        "delivery_columns.batch" => columns(json!(["batch"])),
        "delivery_columns.expiry" => columns(json!(["expiry"])),
        "delivery_columns.hu" => columns(json!(["pallet"])),
        "delivery_columns.serial" => columns(json!(["serial"])),
        "delivery_columns.date_formats" => (json!([["%Y-%m-%d"], ["%Y-%d-%m"]]), json!({})),
        "process.picking" => (json!(["order", "wave", "both"]), json!({})),
        "process.advance_notice"
        | "process.putaway"
        | "process.distribution"
        | "process.packing"
        | "process.external_issue"
        | "process.delivery_note"
        | "process.loading" => on_off(),
        _ => panic!("no case shows that the setting {name} does anything"),
    }
}

/// What a person using the system sees.
async fn owner_outcome(name: &str, demo: &Demo) -> String {
    let (db, org) = (&demo.db, demo.org);
    let receipt = Action::Receipt { to: demo.a };
    match name {
        "pallets" => {
            let on_pallet = demo.post_item("P1", "", 1, receipt.clone()).await;
            let loose = demo.post_item("", "", 1, receipt).await;
            format!("{} {}", on_pallet.is_ok(), loose.is_ok())
        }
        "pallet_number_source" => {
            let rows = [row("tv", "X9", 1, &[])];
            let delivery = announce(demo, "D-1", &rows).await.unwrap();
            let request = ReceiveRequest {
                id: None,
                to_location_id: demo.receiving,
                lines: None,
            };
            let received = db.receive(org, delivery.id, &request).await;
            let rows = db.putaway(org, demo.warehouse).await.unwrap();
            format!("{} {:?}", received.is_ok(), rows.first().map(|row| &row.hu))
        }
        "serials" => {
            let (first, second) = (picked(demo, "SO-1").await, picked(demo, "SO-2").await);
            let scanned = demo.scan(&first, Role::Operator, &["S1"]).await;
            format!("{} {}", scanned.is_ok(), issue(demo, &second).await)
        }
        "serials_scanned_by" => {
            let order = picked(demo, "SO-1").await;
            let operator = demo.scan(&order, Role::Operator, &["S1"]).await;
            let admin = demo.scan(&order, Role::Admin, &["S1"]).await;
            format!("{} {}", operator.is_ok(), admin.is_ok())
        }
        "batches" => match demo.post_item("", "B2", 1, receipt).await {
            Ok(_) => format!("{}", demo.order("SO-1", Some("B1"), 1).await.is_ok()),
            Err(error) => error.to_string(),
        },
        "expiry" => {
            let late = NaiveDate::from_ymd_opt(2040, 1, 1).unwrap();
            let soon = NaiveDate::from_ymd_opt(2039, 1, 1).unwrap();
            let mut received = vec![];
            for (place, date) in [(demo.a, late), (demo.b, soon)] {
                received.push(receive_until(demo, place, date).await.is_ok());
            }
            let order = demo.order("SO-1", None, 1).await;
            format!("{received:?} {:?}", order.ok().map(|o| places(&o)))
        }
        "units" => {
            let result = units(demo).await;
            demo.receive(30).await;
            let line = NewOrderLine {
                material: "chair-1".into(),
                quantity: 25,
                ..Default::default()
            };
            let order = demo.order_lines("SO-1", &[line]).await.unwrap();
            format!("{} {:?}", result.is_ok(), order.reservations[0].packs)
        }
        "reserve_at" => {
            demo.receive(1).await;
            format!("{:?}", demo.order("SO-1", None, 1).await.unwrap().status)
        }
        "pick_strategy" => {
            demo.put(demo.a, "", "", 20).await;
            demo.put(demo.b, "", "", 5).await;
            demo.put(demo.c, "P1", "", 3).await;
            demo.put(demo.shipping, "P2", "", 6).await;
            format!("{:?}", places(&demo.order("SO-1", None, 5).await.unwrap()))
        }
        "partial_issue" => {
            demo.receive(5).await;
            let order = demo.order("SO-1", None, 5).await.unwrap();
            let pick = demo.pick_of(&order.reservations[0], 3);
            db.pick(org, order.id, &pick).await.unwrap();
            issue(demo, &order).await
        }
        "labels" => {
            let order = picked(demo, "SO-1").await;
            format!("{}", db.labels(org, order.id).await.is_ok())
        }
        "process.delivery_note" => {
            let order = picked(demo, "SO-1").await;
            format!("{}", db.delivery_note(org, order.id).await.is_ok())
        }
        "wrapping" | "process.packing" | "process.external_issue" | "process.loading" => {
            let order = picked(demo, "SO-1").await;
            format!("{:?} {}", order.next_step, issue(demo, &order).await)
        }
        _ if name.starts_with("material_code.") => {
            let delivery = announce(demo, "D-1", &[row("0aB-c", "P1", 1, &[])]).await;
            delivery.unwrap().lines[0].material_code.clone()
        }
        _ if name.starts_with("delivery_columns.") => {
            let table = "material;name;quantity;unit;batch;expiry;pallet;serial;other;more\n\
                         TV;Big TV;2;BOX;B1;2030-01-02;P1;S1;x;7\n";
            let owner = db.stock_owner(org, demo.owner.id).await.unwrap();
            format!("{:?}", owner.settings.delivery_columns.read(table))
        }
        "process.advance_notice" => {
            let delivery = announce(demo, "D-1", &[row("tv", "P1", 1, &[])]).await;
            format!("{}", delivery.is_ok())
        }
        "process.putaway" => {
            let to = demo.receiving;
            let received = demo.post_item("", "", 1, Action::Receipt { to }).await;
            format!("{}", received.is_ok())
        }
        "process.picking" => {
            demo.receive(2).await;
            let first = demo.order("SO-1", None, 1).await.unwrap();
            let second = demo.order("SO-2", None, 1).await.unwrap();
            let pick = demo.pick_of(&first.reservations[0], 1);
            let alone = db.pick(org, first.id, &pick).await;
            format!("{} {}", alone.is_ok(), wave(demo, &second).await.is_ok())
        }
        "process.distribution" => {
            demo.receive(1).await;
            let order = demo.order("SO-1", None, 1).await.unwrap();
            let wave = wave(demo, &order).await.unwrap();
            let request = CollectRequest {
                id: None,
                from_location_id: demo.a,
                material_id: demo.item.material_id,
                hu: None,
                batch: None,
                expiry: None,
                quantity: 1,
                to_location_id: demo.shipping,
                to_hu: None,
            };
            db.collect(org, wave, &request).await.unwrap();
            format!("{}", db.close_wave(org, wave).await.is_ok())
        }
        _ => panic!("the setting {name} has values, but nothing is done with them"),
    }
}

fn warehouse_case(name: &str) -> Value {
    match name {
        "location_template.separator" => json!(["-", "."]),
        "location_template.segments" => json!([
            [{"part": "zone", "width": 1}, {"part": "column", "width": 2}],
            [{"part": "zone", "width": 1}, {"part": "level", "width": 1}]
        ]),
        "level_step" => json!([10, 5]),
        "places_per_level.default" => json!([null, 2]),
        "places_per_level.exceptions" => json!([[], [{"at": {"column": 1}, "places": 2}]]),
        "passages" => json!([[], [{"column": 1, "level": 0}]]),
        "zones" => json!([[], [{"code": "R", "kind": "returns"}]]),
        "lost_stock_location" => json!(["LOST", "GONE"]),
        "location_entry" => json!(["barcode", "typing"]),
        "pallet_sizes" => json!([[{"name": "WIDE", "places": 1}], [{"name": "WIDE", "places": 2}]]),
        // 26 hours apart, so it is never the same day in both.
        "shifts" => json!([
            [{"name": "x", "start": "08:00:00", "end": "16:00:00"}],
            [{"name": "x", "start": "08:00:00", "end": "17:00:00"}]
        ]),
        "norms" => json!([
            [{"work": "receipt", "seconds_per_task": 60}],
            [{"work": "receipt", "seconds_per_task": 90}]
        ]),
        "record_gap_minutes" => json!([10, 20]),
        "time_zone" => json!(["Etc/GMT+12", "Pacific/Kiritimati"]),
        _ => panic!("no case shows that the setting {name} does anything"),
    }
}

async fn warehouse_outcome(name: &str, demo: &Demo) -> String {
    let (db, org) = (&demo.db, demo.org);
    let exists = async |code: &str| demo.place(code).await.is_ok().to_string();
    match name {
        "location_template.separator" => exists("B.01.00.1").await,
        "location_template.segments" => exists("B-01").await,
        "level_step" => exists("B-01-05-1").await,
        "places_per_level.default" | "places_per_level.exceptions" => exists("B-01-00-3").await,
        "passages" => exists("B-01-00-1").await,
        "zones" => {
            demo.place("R-01-00-1").await.unwrap();
            let found = db.find_location(org, demo.warehouse, "R-01-00-1", true);
            format!("{:?}", found.await.unwrap().1.kind)
        }
        "lost_stock_location" => {
            demo.receive(1).await;
            let order = demo.order("SO-1", None, 1).await.unwrap();
            let request = NotHereRequest {
                id: None,
                reservation_id: ReservationId(order.reservations[0].id),
            };
            db.not_here(org, order.id, &request).await.unwrap();
            format!("{:?}", demo.everywhere().await)
        }
        "location_entry" => {
            let typed = db.find_location(org, demo.warehouse, "a-01-00-1", false);
            typed.await.is_ok().to_string()
        }
        "pallet_sizes" => {
            let next = demo.place("A-01-00-2").await.unwrap();
            demo.put(demo.a, "P1", "", 1).await;
            wide(demo, "P1").await.unwrap();
            let receipt = Action::Receipt { to: next };
            demo.post_item("P2", "", 1, receipt)
                .await
                .is_ok()
                .to_string()
        }
        "time_zone" => {
            let day = (Utc::now() - TimeDelta::hours(12)).date_naive(); // in GMT+12
            receive_until(demo, demo.a, day).await.unwrap();
            demo.order("SO-1", None, 1).await.is_ok().to_string()
        }
        "shifts" | "norms" | "record_gap_minutes" => {
            let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
            let actor = db.actor(org, "secret").await.unwrap().unwrap();
            let user = db.create_user(&actor, "demo", "Demo", UserRole::Operator, "");
            let user = user.await.unwrap().id;
            let mut tx = db.acting_as(user).begin(org).await.unwrap();
            for minute in [0, 15] {
                let at = day.and_hms_opt(9, minute, 0).unwrap().and_utc();
                sqlx::query(
                    "INSERT INTO movement (organization_id, id, warehouse_id, kind, stock_owner_id,
                         material_id, to_location_id, quantity, created_at)
                     VALUES ($1, gen_random_uuid(), $2, 'receipt', $3, $4, $5, 1, $6)",
                )
                .bind(org.0)
                .bind(demo.warehouse.0)
                .bind(demo.owner.id.0)
                .bind(demo.item.material_id.0)
                .bind(demo.a.0)
                .bind(at)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
            let days = Days { from: day, to: day };
            let people = db.performance(org, demo.warehouse, days).await.unwrap();
            format!("{:?}", people[0].performance)
        }
        _ => panic!("the setting {name} has values, but nothing is done with them"),
    }
}

#[sqlx::test(migrations = false)]
async fn every_setting_acts(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let assert_all_differ = |name: &str, outcomes: Vec<String>| {
        for (i, outcome) in outcomes.iter().enumerate() {
            let same = outcomes[..i].contains(outcome);
            assert!(!same, "{name} makes no difference: {outcomes:?}");
        }
        assert!(outcomes.len() > 1, "{name} needs two values to compare");
    };
    for name in all_names::<StockOwnerSettings>() {
        let (values, needs) = owner_case(&name);
        let mut outcomes = vec![];
        for value in values.as_array().unwrap() {
            let needs: &Map<String, Value> = needs.as_object().unwrap();
            let mut changes: Vec<(&str, &Value)> =
                needs.iter().map(|(name, value)| (&**name, value)).collect();
            changes.push((&name, value));
            let demo = Demo::with(&db, with(&changes)).await;
            outcomes.push(owner_outcome(&name, &demo).await);
        }
        assert_all_differ(&name, outcomes);
    }
    for name in all_names::<WarehouseSettings>() {
        let mut outcomes = vec![];
        for value in warehouse_case(&name).as_array().unwrap() {
            let owner = match &*name {
                "time_zone" => with(&[("expiry", &json!("fefo"))]),
                _ => StockOwnerSettings::default(),
            };
            let demo = Demo::in_warehouse(&db, owner, with(&[(&name, value)])).await;
            outcomes.push(warehouse_outcome(&name, &demo).await);
        }
        assert_all_differ(&name, outcomes);
    }
    db.close().await;
}

/// One piece received, ordered and picked.
async fn picked(demo: &Demo, number: &str) -> OrderView {
    demo.receive(1).await;
    let order = demo.order(number, None, 1).await.unwrap();
    demo.pick_all(&order).await;
    demo.reload(&order).await
}

async fn issue(demo: &Demo, order: &OrderView) -> String {
    let request = IssueRequest::default();
    match demo.db.issue_order(demo.org, order.id, &request).await {
        Ok(()) => "issued".into(),
        Err(error) => error.to_string(),
    }
}

async fn wave(demo: &Demo, order: &OrderView) -> Result<stowra_domain::WaveId, DbError> {
    let new = NewWave {
        id: None,
        stock_owner_id: demo.owner.id,
        order_ids: vec![order.id],
    };
    demo.db.create_wave(demo.org, demo.warehouse, &new).await
}

async fn receive_until(demo: &Demo, to: LocationId, date: NaiveDate) -> Result<(), DbError> {
    let item = Item {
        expiry: Some(date),
        ..demo.item.clone()
    };
    let one = Quantity::new(1).unwrap();
    let movement = Movement::new(item, one, Action::Receipt { to }).unwrap();
    let id = MovementId::new();
    let posted = demo
        .db
        .post_movement(demo.org, demo.warehouse, id, &movement);
    posted.await.map(drop)
}

async fn units(demo: &Demo) -> Result<Vec<Unit>, DbError> {
    let dozen = [Unit {
        code: "box".into(),
        pieces: 12,
    }];
    let material = demo.item.material_id;
    demo.db
        .change_material_units(demo.org, material, &dozen)
        .await
}

async fn wide(demo: &Demo, hu: &str) -> Result<(), DbError> {
    let request = PalletSizeRequest {
        stock_owner_id: demo.owner.id,
        hu: hu.into(),
        size: "WIDE".into(),
    };
    demo.db
        .set_pallet_size(demo.org, demo.warehouse, &request)
        .await
}

fn places(order: &OrderView) -> Vec<(String, i64)> {
    let place = |r: &stowra_db::ReservationView| (r.location_code.clone(), r.quantity);
    order.reservations.iter().map(place).collect()
}

fn rule<T: std::fmt::Debug>(result: Result<T, DbError>) -> Error {
    match result {
        Err(DbError::Rule(error)) => error,
        other => panic!("expected a broken rule, got {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn a_wide_pallet_needs_free_neighbours(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let layout = with(&[
        ("pallet_sizes", &json!([{"name": "WIDE", "places": 2}])),
        ("places_per_level.default", &json!(3)),
    ]);
    let demo = Demo::in_warehouse(&db, StockOwnerSettings::default(), layout).await;
    let second = demo.place("A-01-00-2").await.unwrap();
    let third = demo.place("A-01-00-3").await.unwrap();
    demo.put(demo.b, "W1", "", 5).await;
    wide(&demo, "w1").await.unwrap();
    demo.put(second, "P1", "", 1).await;
    let to = |from, to| Action::Move { from, to };
    let taken = |code: &str| Error::PlaceTaken {
        location: code.into(),
    };

    let blocked = demo.post_item("W1", "", 5, to(demo.b, demo.a)).await;
    assert_eq!(rule(blocked), taken("A-01-00-2"));
    let outside = demo.post_item("W1", "", 5, to(demo.b, third)).await;
    assert!(matches!(rule(outside), Error::InvalidLocation { .. }));
    demo.post_item("P1", "", 1, to(second, demo.c))
        .await
        .unwrap();
    demo.post_item("W1", "", 5, to(demo.b, demo.a))
        .await
        .unwrap();
    let covered = demo.post_item("P1", "", 1, to(demo.c, second)).await;
    assert_eq!(rule(covered), taken("A-01-00-1"));
    demo.post_item("P1", "", 1, to(demo.c, third))
        .await
        .unwrap();
    // One place further is its own old place, but P1 is in the way now.
    let shifted = demo.post_item("W1", "", 5, to(demo.a, second)).await;
    assert_eq!(rule(shifted), taken("A-01-00-3"));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn steps_before_the_goods_leave(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        partial_issue: true,
        labels: true,
        wrapping: true,
        process: ProcessSteps {
            packing: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "P1", "", 3).await;
    demo.put(demo.b, "P2", "", 4).await;
    demo.put(demo.c, "", "", 5).await;
    let order = demo.order("SO-1", None, 12).await.unwrap();
    let step = async |step| {
        let note = Some("DEMO-TRACK-1".into());
        db.do_step(demo.org, order.id, &StepRequest { step, note })
            .await
    };
    assert!(matches!(
        rule(step(Step::Packing).await),
        Error::NotPossible { .. }
    )); // nothing picked
    for reservation in &order.reservations[..2] {
        let pick = demo.pick_of(reservation, reservation.quantity);
        db.pick(demo.org, order.id, &pick).await.unwrap();
    }
    assert_eq!(
        rule(step(Step::Wrapping).await),
        Error::StepMissing {
            step: Step::Packing
        }
    );
    step(Step::Packing).await.unwrap();
    step(Step::Packing).await.unwrap(); // sent twice
    let last = demo.pick_of(&order.reservations[2], 4);
    let while_packed = db.pick(demo.org, order.id, &last).await;
    assert!(matches!(rule(while_packed), Error::NotPossible { .. }));
    step(Step::Wrapping).await.unwrap();
    db.undo_step(demo.org, order.id, Step::Packing)
        .await
        .unwrap();
    assert!(demo.reload(&order).await.steps.is_empty()); // wrapping went with it
    db.pick(demo.org, order.id, &last).await.unwrap();
    step(Step::Packing).await.unwrap();
    assert_eq!(issue(&demo, &order).await, "wrapping comes first");
    step(Step::Wrapping).await.unwrap();

    let before = db.labels(demo.org, order.id).await.unwrap();
    let label = |l: &stowra_db::Label| (l.package, l.packages, l.hu.clone(), l.goods[0].quantity);
    let expected = [
        (1, 3, None, 4),
        (2, 3, Some("P1".to_string()), 3),
        (3, 3, Some("P2".to_string()), 4),
    ];
    assert_eq!(before.iter().map(label).collect::<Vec<_>>(), expected);
    assert_eq!(issue(&demo, &order).await, "issued");
    assert_eq!(db.labels(demo.org, order.id).await.unwrap(), before);
    let note = db.delivery_note(demo.org, order.id).await.unwrap();
    assert!(note.issued);
    let line = &note.lines[0];
    assert_eq!((note.packages, line.ordered, line.delivered), (3, 12, 11));
    let unknown = db.labels(demo.org, OrderId::new()).await;
    assert!(matches!(unknown, Err(DbError::NotFound(_))));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn packs_are_counted_in_pieces(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        units: Units::Packs,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    units(&demo).await.unwrap();
    let mut boxes = row("chair-1", "", 3, &[]);
    boxes.unit = Some("Box".into());
    let delivery = announce(&demo, "D-1", &[boxes]).await.unwrap();
    assert_eq!(delivery.lines[0].announced, 36);
    demo.receive(36).await;
    let line = |quantity, unit: &str| NewOrderLine {
        material: "chair-1".into(),
        quantity,
        unit: Some(unit.into()),
        batch: None,
    };
    let order = demo.order_lines("SO-1", &[line(2, "box")]).await.unwrap();
    assert_eq!(order.lines[0].quantity, 24);
    let packs = Packs {
        count: 2,
        unit: Some("BOX".into()),
    };
    assert_eq!(order.reservations[0].packs, [packs]);
    assert_eq!(
        rule(demo.order_lines("SO-2", &[line(1, "bag")]).await),
        Error::UnknownUnit { unit: "BAG".into() }
    );
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn changed_settings_fit_what_is_there(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(1).await;
    let passage = with::<WarehouseSettings>(&[("passages", &json!([{"level": 0}]))]);
    let change = || db.change_warehouse_settings(demo.org, demo.warehouse, &passage);
    assert!(matches!(
        rule(change().await),
        Error::InvalidLocation { .. }
    ));
    demo.post(1, demo.a_to_b()).await.unwrap();
    change().await.unwrap();
    // From now on nothing goes there, although the location exists.
    let back = Action::Move {
        from: demo.b,
        to: demo.a,
    };
    assert!(matches!(
        rule(demo.post(1, back).await),
        Error::InvalidLocation { .. }
    ));

    let rules = with::<StockOwnerSettings>(&[("material_code.remove_characters", &json!("-"))]);
    let change = || db.change_stock_owner_settings(demo.org, demo.owner.id, &rules);
    change().await.unwrap();
    let rows = db.stock(demo.org, StockFilter::Location(demo.b)).await;
    assert_eq!(rows.unwrap()[0].material_code, "CHAIR1");
    db.close().await;
}
