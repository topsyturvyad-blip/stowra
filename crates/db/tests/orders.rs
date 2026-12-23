//! The outbound flow on a real PostgreSQL.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{Db, DbError, IssueLine, IssueRequest, NotHereRequest, OrderView, PickFrom};
use stowra_domain::{
    Action, BatchTracking, Error, MovementId, OrderLineId, OrderStatus, PickRule, ReservationId,
    ReserveAt, Role, SerialScanner, SerialTracking, StockOwnerSettings,
};

mod common;
use common::Demo;

/// `(location code, pallet, pieces)` of what is still to be picked.
fn places(order: &OrderView) -> Vec<(&str, Option<&str>, i64)> {
    let open = order.reservations.iter().filter(|r| !r.picked);
    open.map(|r| (&*r.location_code, r.hu.as_deref(), r.quantity))
        .collect()
}

fn rule<T: std::fmt::Debug>(result: Result<T, DbError>) -> Error {
    match result {
        Err(DbError::Rule(error)) => error,
        other => panic!("expected a broken rule, got {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn the_owners_strategy_chooses_the_place(_: PgPoolOptions, options: PgConnectOptions) {
    use PickRule::*;
    let db = Db::connect(options).await.unwrap();
    let cases = [
        (vec![ExactQuantity, LowestLevel], 40, ("A-01-20-1", "P-40")),
        (vec![LowestLevel, ExactQuantity], 40, ("A-01-00-1", "P-100")),
        (vec![WholePallet, LowestLevel], 40, ("A-01-10-1", "P-30")),
        (vec![SmallestCoveringPallet], 35, ("A-01-20-1", "P-40")),
    ];
    for (pick_strategy, wanted, expected) in cases {
        let demo = Demo::with(
            &db,
            StockOwnerSettings {
                pick_strategy,
                ..Default::default()
            },
        )
        .await;
        demo.put(demo.a, "P-100", "", 100).await;
        demo.put(demo.b, "P-30", "", 30).await;
        demo.put(demo.c, "P-40", "", 40).await;
        let order = demo.order("SO-1", None, wanted).await.unwrap();
        let chosen = places(&order);
        assert!(
            chosen
                .iter()
                .any(|(code, hu, _)| (*code, hu.unwrap()) == expected),
            "{:?}: {chosen:?}",
            demo.owner.settings.pick_strategy
        );
        // WholePallet: 40 pieces fit both the 30 and the 40; the lower one goes
        // first and the last 10 come from the floor.
        let stops = if expected.1 == "P-30" { 2 } else { 1 };
        assert_eq!(chosen.len(), stops);
    }
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn exact_batch_or_a_clear_refusal(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = |batches| StockOwnerSettings {
        batches,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings(BatchTracking::ExactNoSubstitution)).await;
    demo.put(demo.a, "", "B1", 10).await;
    demo.put(demo.b, "", "B2", 3).await;
    let Error::NotEnoughStock { lines } = rule(demo.order("SO-1", Some("B2"), 5).await) else {
        panic!()
    };
    assert_eq!((lines[0].requested, lines[0].available), (5, 3));
    // Nothing of the refused order is left behind, not even its number.
    assert_eq!(demo.at(demo.b).await, (3, 0));
    demo.put(demo.b, "", "B2", 2).await;
    let order = demo.order("SO-1", Some("b2"), 5).await.unwrap();
    assert_eq!(places(&order), [("A-01-10-1", None, 5)]);

    let demo = Demo::with(&db, settings(BatchTracking::Yes)).await;
    demo.put(demo.a, "", "B1", 10).await;
    demo.put(demo.b, "", "B2", 3).await;
    let order = demo.order("SO-1", Some("B2"), 5).await.unwrap();
    assert_eq!(
        places(&order),
        [("A-01-00-1", None, 2), ("A-01-10-1", None, 3)]
    );
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn import_once_and_reserve_on_release(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        reserve_at: ReserveAt::Release,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    let order = demo.order("SO-1", None, 5).await.unwrap();
    assert_eq!(order.status, OrderStatus::New);
    let release = || db.release_order(demo.org, order.id);
    assert!(matches!(
        rule(release().await),
        Error::NotEnoughStock { .. }
    ));
    demo.receive(10).await;
    release().await.unwrap();
    release().await.unwrap();
    assert_eq!(demo.at(demo.a).await, (10, 5));

    let again = demo.order("SO-1", None, 9).await.unwrap();
    assert_eq!((again.id, again.lines[0].quantity), (order.id, 5));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn simultaneous_orders_never_oversell(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = std::sync::Arc::new(Demo::new(&db).await);
    demo.receive(50).await;
    let mut imports = tokio::task::JoinSet::new();
    for number in 0..12 {
        let demo = demo.clone();
        imports.spawn(async move { demo.order(&format!("SO-{number}"), None, 10).await.is_ok() });
    }
    let saved = imports.join_all().await;
    assert_eq!(saved.iter().filter(|ok| **ok).count(), 5);
    assert_eq!(demo.at(demo.a).await, (50, 50));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn not_here_sends_everybody_elsewhere(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    let first = demo.order("SO-1", None, 5).await.unwrap();
    let second = demo.order("SO-2", None, 3).await.unwrap();
    demo.put(demo.b, "", "", 6).await;

    // 2 of 5 are found, the rest is not there.
    let mut pick = demo.pick_of(&first.reservations[0], 2);
    pick.id = Some(MovementId::new().0);
    for _ in 0..2 {
        db.pick(demo.org, first.id, &pick).await.unwrap(); // sent twice, counts once
    }
    let request = NotHereRequest {
        id: Some(MovementId::new().0),
        reservation_id: ReservationId(first.reservations[0].id),
    };
    for _ in 0..2 {
        db.not_here(demo.org, first.id, &request).await.unwrap();
    }
    let codes = demo.everywhere().await;
    let expected = [("A-01-10-1", 6), ("LOST", 8), ("SHIPPING", 2)];
    assert_eq!(codes, expected.map(|(code, n)| (code.to_string(), n)));
    let first = demo.reload(&first).await;
    assert_eq!(places(&first), [("A-01-10-1", None, 3)]);
    let second = demo.reload(&second).await;
    assert_eq!(places(&second), [("A-01-10-1", None, 3)]);

    // Now that place is empty too: all that is left is the lost stock itself.
    let request = NotHereRequest {
        id: None,
        reservation_id: ReservationId(second.reservations[0].id),
    };
    db.not_here(demo.org, second.id, &request).await.unwrap();
    let second = demo.reload(&second).await;
    assert_eq!(places(&second), [("LOST", None, 3)]);
    let request = NotHereRequest {
        id: None,
        reservation_id: ReservationId(second.reservations[0].id),
    };
    let result = db.not_here(demo.org, second.id, &request).await;
    assert!(matches!(rule(result), Error::NotPossible { .. }));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn operator_takes_other_goods(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        batches: BatchTracking::ExactNoSubstitution,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "", "B1", 5).await;
    demo.put(demo.b, "P1", "B1", 5).await;
    demo.put(demo.c, "", "B2", 5).await;
    let order = demo.order("SO-1", Some("B1"), 5).await.unwrap();
    assert_eq!(places(&order), [("A-01-00-1", None, 5)]);
    let mut pick = demo.pick_of(&order.reservations[0], 2);
    let from = |location_id, hu: &str, batch: &str| {
        Some(PickFrom {
            location_id,
            hu: Some(hu.into()),
            batch: Some(batch.into()),
            expiry: None,
        })
    };
    pick.from = from(demo.c, "", "B2");
    assert_eq!(
        rule(db.pick(demo.org, order.id, &pick).await),
        Error::WrongBatch
    );
    pick.from = from(demo.b, "P1", "B1");
    db.pick(demo.org, order.id, &pick).await.unwrap();
    assert_eq!(demo.at(demo.a).await, (5, 3));
    assert_eq!(demo.at(demo.b).await, (3, 0));
    assert_eq!(demo.at(demo.shipping).await, (2, 2));

    // What is promised to somebody else stays, and so does the ordered number.
    demo.order("SO-2", Some("B1"), 3).await.unwrap(); // takes exactly the 3 on P1
    let result = db.pick(demo.org, order.id, &pick).await;
    assert!(matches!(rule(result), Error::InsufficientStock { .. }));
    let too_many = demo.pick_of(&order.reservations[0], 4);
    let result = db.pick(demo.org, order.id, &too_many).await;
    assert!(matches!(rule(result), Error::InsufficientStock { .. }));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_serial_leaves_only_once(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        serials: SerialTracking::RequiredAtIssue,
        serials_scanned_by: SerialScanner::Admin,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings.clone()).await;
    demo.receive(10).await;
    let first = demo.order("SO-1", None, 2).await.unwrap();
    demo.pick_all(&first).await;
    let everything = IssueRequest::default();
    let issue = |order: &OrderView| db.issue_order(demo.org, order.id, &everything);

    assert_eq!(
        rule(demo.scan(&first, Role::Operator, &["S1"]).await),
        Error::WrongScanner
    );
    demo.scan(&first, Role::Admin, &["s1", "S1 "])
        .await
        .unwrap();
    assert!(matches!(
        rule(issue(&first).await),
        Error::SerialCount { serials: 1, .. }
    ));
    demo.scan(&first, Role::Admin, &["S2"]).await.unwrap();
    assert!(matches!(
        rule(demo.scan(&first, Role::Admin, &["S3"]).await),
        Error::SerialCount { serials: 3, .. }
    ));
    let second = demo.order("SO-2", None, 1).await.unwrap();
    let used = |serial: &str| Error::SerialUsed {
        serial: serial.into(),
    };
    let scan = demo.scan(&second, Role::Admin, &["S1"]).await;
    assert_eq!(rule(scan), used("S1"));
    db.remove_serial(demo.org, first.id, "s2").await.unwrap();
    demo.scan(&first, Role::Admin, &["S4"]).await.unwrap();

    issue(&first).await.unwrap();
    assert!(matches!(
        rule(issue(&first).await),
        Error::NotPossible { .. }
    ));
    let removed = db.remove_serial(demo.org, first.id, "S1").await;
    assert!(matches!(rule(removed), Error::NotPossible { .. }));
    let scan = demo.scan(&second, Role::Admin, &["S1"]).await;
    assert_eq!(rule(scan), used("S1"));
    assert_eq!(demo.reload(&first).await.lines[0].serials, ["S1", "S4"]);

    // Another owner may well have the same number.
    let other = Demo::with(&db, settings).await;
    other.receive(1).await;
    let order = other.order("SO-1", None, 1).await.unwrap();
    other.scan(&order, Role::Admin, &["S1"]).await.unwrap();
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn partial_issue_puts_the_rest_back(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    for partial_issue in [false, true] {
        let demo = Demo::with(
            &db,
            StockOwnerSettings {
                partial_issue,
                ..Default::default()
            },
        )
        .await;
        demo.put(demo.a, "P1", "", 10).await;
        let order = demo.order("SO-1", None, 8).await.unwrap();
        let pick = demo.pick_of(&order.reservations[0], 6);
        db.pick(demo.org, order.id, &pick).await.unwrap();
        assert_eq!(demo.at(demo.a).await, (4, 2));

        let request = |quantity| IssueRequest {
            id: Some(MovementId::new().0),
            lines: Some(vec![IssueLine {
                order_line_id: OrderLineId(order.lines[0].id),
                quantity,
            }]),
        };
        let too_many = db.issue_order(demo.org, order.id, &request(7)).await;
        let request = request(5);
        let result = db.issue_order(demo.org, order.id, &request).await;
        assert!(matches!(
            rule(too_many),
            Error::InsufficientStock { available: 6, .. }
        ));
        if !partial_issue {
            assert!(matches!(rule(result), Error::PartialIssue { .. }));
            assert_eq!(demo.at(demo.shipping).await, (6, 6));
            continue;
        }
        result.unwrap();
        db.issue_order(demo.org, order.id, &request).await.unwrap(); // sent twice
        // 5 left; 1 is back on its pallet and nothing is promised any more.
        assert_eq!(demo.everywhere().await, [("A-01-00-1".to_string(), 5)]);
        assert_eq!(demo.at(demo.a).await, (5, 0));
        let order = demo.reload(&order).await;
        assert_eq!(order.status, OrderStatus::Issued);
        assert_eq!(order.lines[0].issued, 5);
        assert!(order.reservations.is_empty());
        demo.assert_stock_agrees_with_ledger().await;
    }
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn returned_goods_never_split_a_moved_pallet(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        partial_issue: true,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "P1", "", 10).await;
    let order = demo.order("SO-1", None, 4).await.unwrap();
    demo.pick_all(&order).await;
    demo.post_item("P1", "", 6, demo.a_to_b()).await.unwrap(); // the pallet goes up
    let request = IssueRequest {
        id: None,
        lines: Some(vec![IssueLine {
            order_line_id: OrderLineId(order.lines[0].id),
            quantity: 3,
        }]),
    };
    db.issue_order(demo.org, order.id, &request).await.unwrap();
    assert_eq!(demo.at(demo.a).await, (1, 0)); // loose, where it was taken from
    assert_eq!(demo.at(demo.b).await, (6, 0));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn correction_cannot_take_promised_goods(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    demo.order("SO-1", None, 8).await.unwrap();
    let down = |quantity| {
        demo.post(
            quantity,
            Action::CorrectionDown {
                at: demo.a,
                reason: "damaged".into(),
            },
        )
    };
    assert!(matches!(
        rule(down(3).await),
        Error::InsufficientStock { available: 2, .. }
    ));
    down(2).await.unwrap();
    assert_eq!(demo.at(demo.a).await, (8, 8));
    db.close().await;
}
