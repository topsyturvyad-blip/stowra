//! Waves and cancelling on a real PostgreSQL.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{
    CollectRequest, Db, DbError, DistributeRequest, IssueRequest, NewWave, OrderFilter, OrderView,
};
use stowra_domain::{
    Error, LocationId, MovementId, OrderId, OrderStatus, PalletUse, ReservationId, Role,
    SerialTracking, StockOwnerSettings, WaveId,
};

mod common;
use common::Demo;

async fn wave(demo: &Demo, orders: &[&OrderView]) -> Result<WaveId, DbError> {
    let new = NewWave {
        id: Some(WaveId::new()),
        stock_owner_id: demo.owner.id,
        order_ids: orders.iter().map(|order| order.id).collect(),
    };
    let first = demo.db.create_wave(demo.org, demo.warehouse, &new).await?;
    let again = demo.db.create_wave(demo.org, demo.warehouse, &new).await?;
    assert_eq!(first, again);
    Ok(first)
}

fn collect(demo: &Demo, from: LocationId, hu: &str, quantity: i64) -> CollectRequest {
    CollectRequest {
        id: Some(MovementId::new().0),
        from_location_id: from,
        material_id: demo.item.material_id,
        hu: Some(hu.into()),
        batch: None,
        expiry: None,
        quantity,
        to_location_id: demo.shipping,
        to_hu: None,
    }
}

fn not_possible<T: std::fmt::Debug>(result: Result<T, DbError>) {
    assert!(
        matches!(result, Err(DbError::Rule(Error::NotPossible { .. }))),
        "{result:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn a_wave_from_collecting_to_partial_issue(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        partial_issue: true,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "P1", "", 10).await;
    let first = demo.order("SO-1", None, 4).await.unwrap();
    let second = demo.order("SO-2", None, 5).await.unwrap();
    let id = wave(&demo, &[&first, &second]).await.unwrap();
    not_possible(wave(&demo, &[&first]).await); // already in a wave
    let view = db.wave(demo.org, id).await.unwrap();
    assert_eq!(view.orders.len(), 2);
    assert_ne!(view.orders[0].recipient, view.orders[1].recipient);
    assert_eq!((view.to_collect.len(), view.to_collect[0].quantity), (1, 9));

    // 7 of 9 are taken: the first order is served in full, the second gets 3.
    let request = collect(&demo, demo.a, "P1", 7);
    for _ in 0..2 {
        db.collect(demo.org, id, &request).await.unwrap(); // sent twice, counts once
    }
    let too_many = collect(&demo, demo.a, "P1", 3);
    let result = db.collect(demo.org, id, &too_many).await;
    assert!(matches!(
        result,
        Err(DbError::Rule(Error::InsufficientStock { available: 2, .. }))
    ));
    let view = db.wave(demo.org, id).await.unwrap();
    let parts: Vec<_> = view
        .to_distribute
        .iter()
        .map(|part| (&*part.order_number, part.quantity))
        .collect();
    assert_eq!(parts, [("SO-1", 4), ("SO-2", 3)]);

    not_possible(db.close_wave(demo.org, id).await);
    for (part, hu) in view.to_distribute.iter().zip(["BOX-1", "BOX-2"]) {
        let request = DistributeRequest {
            id: None,
            reservation_id: ReservationId(part.reservation_id),
            quantity: part.quantity,
            to_location_id: demo.shipping, // same place, each order in its own box
            to_hu: Some(hu.into()),
        };
        db.distribute(demo.org, id, &request).await.unwrap();
    }
    let everything = IssueRequest::default();
    not_possible(db.issue_order(demo.org, first.id, &everything).await);
    db.close_wave(demo.org, id).await.unwrap();
    db.issue_order(demo.org, first.id, &everything)
        .await
        .unwrap();
    db.issue_order(demo.org, second.id, &everything)
        .await
        .unwrap();
    assert_eq!(demo.reload(&first).await.lines[0].issued, 4);
    assert_eq!(demo.reload(&second).await.lines[0].issued, 3);
    assert_eq!(demo.at(demo.a).await, (3, 0));
    assert_eq!(demo.at(demo.shipping).await, (0, 0));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_whole_pallet_for_many_orders_stays_whole(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        pallets: PalletUse::Required,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "HU-1", "", 10).await;
    demo.put(demo.b, "HU-2", "", 10).await;
    let first = demo.order("SO-1", None, 6).await.unwrap();
    let second = demo.order("SO-2", None, 4).await.unwrap();
    let id = wave(&demo, &[&first, &second]).await.unwrap();
    let request = collect(&demo, demo.a, "HU-1", 10);
    db.collect(demo.org, id, &request).await.unwrap();
    let hus = async |id| -> Vec<Option<String>> {
        let view = db.wave(demo.org, id).await.unwrap();
        view.to_distribute.into_iter().map(|part| part.hu).collect()
    };
    let same = |hu: &str| vec![Some(hu.to_string()); 2];
    assert_eq!(hus(id).await, same("HU-1"));

    // A part of a pallet goes on one new pallet, not one per order.
    let first = demo.order("SO-3", None, 5).await.unwrap();
    let second = demo.order("SO-4", None, 4).await.unwrap();
    let id = wave(&demo, &[&first, &second]).await.unwrap();
    let request = collect(&demo, demo.b, "HU-2", 9);
    db.collect(demo.org, id, &request).await.unwrap();
    assert_eq!(hus(id).await, same("P1"));

    // Or split in two goes where it lies, without touching the stock.
    let part = db.wave(demo.org, id).await.unwrap().to_distribute.remove(0);
    let in_place = |reservation_id, quantity| DistributeRequest {
        id: None,
        reservation_id: ReservationId(reservation_id),
        quantity,
        to_location_id: LocationId(part.location_id),
        to_hu: None,
    };
    let too_many = in_place(part.reservation_id, part.quantity + 1);
    not_possible(db.distribute(demo.org, id, &too_many).await);
    let some = DistributeRequest {
        to_hu: Some(" p1".into()), // typed
        ..in_place(part.reservation_id, 2)
    };
    db.distribute(demo.org, id, &some).await.unwrap();
    assert_eq!(hus(id).await, same("P1"));
    let rest = db.wave(demo.org, id).await.unwrap().to_distribute;
    for part in rest {
        let rest = in_place(part.reservation_id, part.quantity);
        db.distribute(demo.org, id, &rest).await.unwrap();
    }
    db.close_wave(demo.org, id).await.unwrap();
    let all = IssueRequest::default();
    db.issue_order(demo.org, first.id, &all).await.unwrap();
    assert_eq!(demo.reload(&first).await.lines[0].issued, 5);
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_cancelled_order_leaves_no_trace_in_stock(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        serials: SerialTracking::Optional,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "P1", "", 10).await;
    let order = demo.order("SO-1", None, 6).await.unwrap();
    let id = wave(&demo, &[&order]).await.unwrap();
    demo.scan(&order, Role::Operator, &["S1"]).await.unwrap();
    let pick = demo.pick_of(&order.reservations[0], 4);
    db.pick(demo.org, order.id, &pick).await.unwrap();
    for _ in 0..2 {
        db.cancel_order(demo.org, order.id).await.unwrap();
    }
    assert_eq!(demo.at(demo.a).await, (10, 0));
    assert_eq!(demo.at(demo.shipping).await, (0, 0));
    assert!(db.wave(demo.org, id).await.unwrap().orders.is_empty());
    not_possible(db.release_order(demo.org, order.id).await);
    not_possible(demo.scan(&order, Role::Operator, &["S2"]).await);

    let next = demo.order("SO-2", None, 1).await.unwrap();
    demo.scan(&next, Role::Operator, &["S1"]).await.unwrap();
    let list = async |filter: OrderFilter| -> Vec<String> {
        let orders = db.orders(demo.org, demo.warehouse, &filter).await.unwrap();
        orders.into_iter().map(|order| order.number).collect()
    };
    assert_eq!(list(OrderFilter::default()).await, ["SO-2", "SO-1"]);
    let cancelled = OrderFilter {
        status: Some("cancelled".into()),
        ..Default::default()
    };
    assert_eq!(list(cancelled).await, ["SO-1"]);
    let next_page = OrderFilter {
        before: Some(OrderId(next.id.0)),
        limit: Some(1),
        ..Default::default()
    };
    assert_eq!(list(next_page).await, ["SO-1"]);
    let everything = IssueRequest::default();
    demo.pick_all(&next).await;
    db.issue_order(demo.org, next.id, &everything)
        .await
        .unwrap();
    not_possible(db.cancel_order(demo.org, next.id).await);
    assert_eq!(demo.reload(&next).await.status, OrderStatus::Issued);
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}
