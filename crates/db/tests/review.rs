//! Faults found by reviewing the code; each test failed or would have.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{
    CountedLine, CountedPlace, Db, DbError, FoundRequest, NewCount, NotHereRequest,
    PalletSizeRequest, StockFilter,
};
use stowra_domain::*;
use uuid::Uuid;

mod common;
use common::Demo;

async fn count(demo: &Demo) -> CountId {
    let new = NewCount {
        id: None,
        stock_owner_id: demo.owner.id,
        location_ids: Some(vec![demo.a]),
    };
    let count = demo.db.open_count(demo.org, demo.warehouse, &new);
    count.await.unwrap()
}

fn chairs(demo: &Demo, quantity: i64) -> CountedPlace {
    CountedPlace {
        id: Some(Uuid::now_v7()),
        location_id: demo.a,
        lines: vec![CountedLine {
            material: "chair-1".into(),
            hu: None,
            batch: None,
            expiry: None,
            quantity,
            serials: vec![],
        }],
    }
}

/// How much is in the lost-stock location.
async fn lost(demo: &Demo) -> i64 {
    let all = demo.everywhere().await;
    all.iter()
        .find(|(code, _)| code == "LOST")
        .map_or(0, |l| l.1)
}

#[sqlx::test(migrations = false)]
async fn a_difference_is_corrected_only_once(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    let (first, second) = (count(&demo).await, count(&demo).await);
    for id in [first, second] {
        let place = chairs(&demo, 8);
        db.count_place(demo.org, id, &place).await.unwrap();
    }
    db.close_count(demo.org, first).await.unwrap();
    assert_eq!(demo.at(demo.a).await.0, 8);
    // The first count keeps its result, the second has to look again.
    assert_eq!(db.count(demo.org, first).await.unwrap().lines.len(), 1);
    assert!(db.close_count(demo.org, second).await.is_err());
    let place = chairs(&demo, 8);
    db.count_place(demo.org, second, &place).await.unwrap();
    // So does a correction by hand.
    let correction = Action::CorrectionDown {
        at: demo.a,
        reason: "broken".into(),
    };
    demo.post(1, correction).await.unwrap();
    assert!(db.close_count(demo.org, second).await.is_err());
    let place = chairs(&demo, 7);
    db.count_place(demo.org, second, &place).await.unwrap();
    db.close_count(demo.org, second).await.unwrap();
    assert_eq!(demo.at(demo.a).await.0, 7);
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_count_sent_twice_by_a_weak_signal_counts_once(
    _: PgPoolOptions,
    options: PgConnectOptions,
) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    let id = count(&demo).await;
    let place = chairs(&demo, 9);
    db.count_place(demo.org, id, &place).await.unwrap();
    demo.post(3, demo.a_to_b()).await.unwrap();
    db.count_place(demo.org, id, &place).await.unwrap();
    db.close_count(demo.org, id).await.unwrap();
    assert_eq!(demo.at(demo.a).await.0, 6);
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn goods_in_hand_are_not_lost(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(4).await;
    let first = demo.order("SO-1", None, 4).await.unwrap();
    demo.pick_all(&first).await; // on SHIPPING now
    demo.put(demo.shipping, "", "", 3).await; // the same goods beside them
    let second = demo.order("SO-2", None, 3).await.unwrap();
    demo.put(demo.b, "", "", 3).await;
    let request = NotHereRequest {
        id: None,
        reservation_id: ReservationId(second.reservations[0].id),
    };
    db.not_here(demo.org, second.id, &request).await.unwrap();
    assert_eq!(lost(&demo).await, 3);
    assert!(demo.reload(&first).await.reservations[0].picked);
    assert_eq!(
        demo.reload(&second).await.reservations[0].location_code,
        "A-01-10-1"
    );
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn goods_are_found_only_where_they_can_return(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(4).await;
    let order = demo.order("SO-1", None, 4).await.unwrap();
    let request = NotHereRequest {
        id: None,
        reservation_id: ReservationId(order.reservations[0].id),
    };
    db.not_here(demo.org, order.id, &request).await.unwrap();
    let other = Warehouse::new(demo.org, "Other", WarehouseSettings::default()).unwrap();
    db.create_warehouse(&other).await.unwrap();
    let elsewhere = Location::new(&other, "A-01-00-1").unwrap();
    db.create_location(&elsewhere).await.unwrap();
    let mut found = FoundRequest {
        id: None,
        reservation_id: ReservationId(demo.reload(&order).await.reservations[0].id),
        quantity: 4,
        stays: 0,
        found_at_location_id: elsewhere.id,
        to_location_id: demo.shipping,
        to_hu: None,
    };
    let refused = db.found(demo.org, order.id, &found).await;
    assert!(matches!(refused, Err(DbError::NotFound(_))));
    found.found_at_location_id = demo.b;
    db.found(demo.org, order.id, &found).await.unwrap();
    db.cancel_order(demo.org, order.id).await.unwrap();
    assert_eq!(demo.at(demo.b).await, (4, 0));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn an_owner_can_stop_using_pallets(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.put(demo.a, "P1", "", 10).await;
    let order = demo.order("SO-1", None, 4).await.unwrap();
    demo.pick_all(&order).await;
    let settings = StockOwnerSettings {
        pallets: PalletUse::None,
        ..Default::default()
    };
    db.change_stock_owner_settings(demo.org, demo.owner.id, &settings)
        .await
        .unwrap();
    db.cancel_order(demo.org, order.id).await.unwrap();
    assert_eq!(demo.at(demo.a).await, (10, 0));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_generated_number_is_never_an_old_one(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::with(
        &db,
        StockOwnerSettings {
            pallets: PalletUse::Required,
            ..Default::default()
        },
    )
    .await;
    demo.put(demo.a, "P1", "", 10).await;
    let gone = Action::CorrectionDown {
        at: demo.a,
        reason: "gone".into(),
    };
    demo.post_item("P1", "", 10, gone).await.unwrap();
    demo.put(demo.a, "X", "", 10).await;
    // Part of a pallet gets a number from the system.
    let hu = demo.post_item("X", "", 4, demo.a_to_b()).await.unwrap();
    assert_eq!(hu.as_deref(), Some("P2"));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn one_piece_of_a_wide_pallet_is_not_wide(_: PgPoolOptions, options: PgConnectOptions) {
    let layout: WarehouseSettings = serde_json::from_value(serde_json::json!({
        "places_per_level": {"default": 2},
        "pallet_sizes": [{"name": "EUR", "places": 1}, {"name": "WIDE", "places": 2}],
        "lost_stock_location": "загуба"
    }))
    .unwrap();
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::in_warehouse(&db, StockOwnerSettings::default(), layout).await;
    demo.put(demo.a, "HU-1", "", 10).await;
    let wide = PalletSizeRequest {
        stock_owner_id: demo.owner.id,
        hu: "HU-1".into(),
        size: "WIDE".into(),
    };
    db.set_pallet_size(demo.org, demo.warehouse, &wide)
        .await
        .unwrap();
    let last = demo.place("A-01-10-2").await.unwrap();
    let to_last = || Action::Move {
        from: demo.a,
        to: last,
    };
    demo.post_item("HU-1", "", 1, to_last()).await.unwrap();
    assert!(demo.post_item("HU-1", "", 9, to_last()).await.is_err());

    // Lost goods work in any alphabet.
    let order = demo.order("SO-1", None, 9).await.unwrap();
    let request = NotHereRequest {
        id: None,
        reservation_id: ReservationId(order.reservations[0].id),
    };
    db.not_here(demo.org, order.id, &request).await.unwrap();
    let all = db.stock(demo.org, StockFilter::Material(demo.item.material_id));
    assert!(
        all.await
            .unwrap()
            .iter()
            .any(|s| s.location_code == "ЗАГУБА")
    );
    db.close().await;
}

/// One webhook with a thousand events leaves room for the others.
#[sqlx::test(migrations = false)]
async fn every_webhook_gets_its_share(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    let hook = async |event: &str| {
        let events = [event.to_string()];
        let hook = db.create_webhook(demo.org, "https://example.com", &events, "key");
        hook.await.unwrap()
    };
    hook("stock.moved").await;
    hook("order.new").await;
    for _ in 0..25 {
        demo.receive(1).await;
    }
    demo.order("SO-1", None, 1).await.unwrap();
    let taken = db.take_outgoing(200).await.unwrap();
    let orders = taken.iter().filter(|e| e.event == "order.new").count();
    assert_eq!((taken.len(), orders), (21, 1));
    db.close().await;
}
