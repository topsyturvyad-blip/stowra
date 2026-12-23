//! Stock counts and lost goods that turn up, on a real PostgreSQL.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{
    CountView, CountedLine, CountedPlace, Db, DbError, FoundRequest, IssueLine, IssueRequest,
    NewCount, NotHereRequest, OrderView,
};
use stowra_domain::{
    CountId, Error, LocationId, MovementId, OrderLineId, PalletNumberSource, ReservationId, Role,
    SerialTracking, StockOwnerSettings,
};

mod common;
use common::{Demo, announce, row};

async fn open(demo: &Demo, places: Option<&[LocationId]>) -> CountView {
    let new = NewCount {
        id: Some(CountId::new()),
        stock_owner_id: demo.owner.id,
        location_ids: places.map(<[LocationId]>::to_vec),
    };
    let id = demo.db.open_count(demo.org, demo.warehouse, &new).await;
    let again = demo.db.open_count(demo.org, demo.warehouse, &new).await;
    assert_eq!(id.as_ref().unwrap(), &again.unwrap());
    demo.db.count(demo.org, id.unwrap()).await.unwrap()
}

/// Counts chairs: `(pallet, pieces, serials)`.
async fn count(
    demo: &Demo,
    count: &CountView,
    location_id: LocationId,
    found: &[(&str, i64, &[&str])],
) -> Result<CountView, DbError> {
    let line = |(hu, quantity, serials): &(&str, i64, &[&str])| CountedLine {
        material: "chair-1".into(),
        hu: Some(hu.to_string()),
        batch: None,
        expiry: None,
        quantity: *quantity,
        serials: serials.iter().map(|s| s.to_string()).collect(),
    };
    let place = CountedPlace {
        id: None,
        location_id,
        lines: found.iter().map(line).collect(),
    };
    demo.db.count_place(demo.org, count.id, &place).await?;
    demo.db.count(demo.org, count.id).await
}

fn rule<T: std::fmt::Debug>(result: Result<T, DbError>) -> Error {
    match result {
        Err(DbError::Rule(error)) => error,
        other => panic!("expected a broken rule, got {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn a_count_corrects_the_stock_and_moves_promises(
    _: PgPoolOptions,
    options: PgConnectOptions,
) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    let order = demo.order("SO-1", None, 8).await.unwrap(); // all at A
    demo.put(demo.b, "", "", 5).await;
    let opened = open(&demo, None).await;
    assert_eq!(opened.places.len(), 2);
    let close = || db.close_count(demo.org, opened.id);

    count(&demo, &opened, demo.a, &[("", 9, &[])])
        .await
        .unwrap();
    assert!(matches!(rule(close().await), Error::NotPossible { .. })); // B is not counted
    let outside = count(&demo, &opened, demo.c, &[]).await;
    assert!(matches!(outside, Err(DbError::NotFound(_))));
    count(&demo, &opened, demo.b, &[("", 6, &[])])
        .await
        .unwrap();
    // Counting again replaces the first result.
    let view = count(&demo, &opened, demo.a, &[("", 4, &[])])
        .await
        .unwrap();
    let differences: Vec<i64> = view.lines.iter().map(|line| line.difference).collect();
    assert_eq!(differences, [-6, 1]);

    // Work goes on meanwhile: the difference is applied to the stock as it is.
    demo.post(1, demo.a_to_b()).await.unwrap();
    close().await.unwrap();
    assert_eq!(demo.at(demo.a).await, (3, 3));
    assert_eq!(demo.at(demo.b).await, (7, 5));
    let places = demo.reload(&order).await.reservations;
    assert_eq!(places.iter().map(|r| r.quantity).sum::<i64>(), 8);
    assert!(matches!(rule(close().await), Error::NotPossible { .. }));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_count_never_breaks_a_promise_silently(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    let order = demo.order("SO-1", None, 8).await.unwrap();
    let opened = open(&demo, None).await;
    count(&demo, &opened, demo.a, &[]).await.unwrap(); // nothing is there
    let error = rule(db.close_count(demo.org, opened.id).await);
    let orders = vec!["SO-1".to_string()];
    assert_eq!(error, Error::PromisedGoodsMissing { orders });
    assert_eq!(demo.at(demo.a).await, (10, 8)); // untouched
    db.cancel_order(demo.org, order.id).await.unwrap();
    db.close_count(demo.org, opened.id).await.unwrap();
    assert!(demo.everywhere().await.is_empty());
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_pallet_found_on_another_place(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.put(demo.a, "HU-1", "", 10).await;
    let only_b = open(&demo, Some(&[demo.b])).await;
    count(&demo, &only_b, demo.b, &[("hu-1", 10, &[])])
        .await
        .unwrap();
    assert_eq!(
        rule(db.close_count(demo.org, only_b.id).await),
        Error::PalletCountedElsewhere {
            hu: "HU-1".into(),
            location: "A-01-00-1".into()
        }
    );
    let both = open(&demo, Some(&[demo.a, demo.b])).await;
    count(&demo, &both, demo.a, &[]).await.unwrap();
    count(&demo, &both, demo.b, &[("HU-1", 10, &[])])
        .await
        .unwrap();
    db.close_count(demo.org, both.id).await.unwrap();
    assert_eq!(demo.at(demo.b).await, (10, 0));
    assert_eq!(demo.at(demo.a).await, (0, 0));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn counted_serials_are_compared(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        serials: SerialTracking::Optional,
        pallet_number_source: PalletNumberSource::Delivery,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    let rows = [row("chair-1", "P1", 3, &["S1", "S2", "S3"])];
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    let everything = stowra_db::ReceiveRequest {
        id: None,
        to_location_id: demo.a,
        lines: None,
    };
    db.receive(demo.org, delivery.id, &everything)
        .await
        .unwrap();
    let order = demo.order("SO-1", None, 1).await.unwrap();
    demo.scan(&order, Role::Operator, &["S1"]).await.unwrap();
    demo.pick_all(&order).await;
    db.issue_order(demo.org, order.id, &IssueRequest::default())
        .await
        .unwrap();

    let opened = open(&demo, None).await;
    let too_many = count(&demo, &opened, demo.a, &[("P1", 1, &["S1", "S2"])]).await;
    assert!(matches!(rule(too_many), Error::SerialCount { .. }));
    // S1 was issued, S9 is new, S3 is missing.
    let view = count(&demo, &opened, demo.a, &[("P1", 3, &["s1", "S2", "S9"])])
        .await
        .unwrap();
    let line = &view.lines[0];
    assert_eq!((line.expected, line.difference), (2, 1));
    assert_eq!(line.issued_serials, ["S1"]);
    assert_eq!(line.missing_serials, ["S3"]);
    db.close_count(demo.org, opened.id).await.unwrap();
    // S9 is known from now on.
    let again = open(&demo, None).await;
    let view = count(&demo, &again, demo.a, &[("P1", 3, &["S2", "S3"])])
        .await
        .unwrap();
    assert_eq!(view.lines[0].missing_serials, ["S9"]);
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn lost_goods_turn_up_while_picking(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        partial_issue: true,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "P1", "", 10).await;
    let order = demo.order("SO-1", None, 4).await.unwrap();
    let request = |order: &OrderView, quantity, stays| FoundRequest {
        id: Some(MovementId::new().0),
        reservation_id: ReservationId(order.reservations[0].id),
        found_at_location_id: demo.b,
        quantity,
        stays,
        to_location_id: demo.shipping,
        to_hu: None,
    };
    let not_lost = db.found(demo.org, order.id, &request(&order, 4, 0)).await;
    assert!(matches!(rule(not_lost), Error::NotPossible { .. }));
    let not_here = NotHereRequest {
        id: None,
        reservation_id: ReservationId(order.reservations[0].id),
    };
    db.not_here(demo.org, order.id, &not_here).await.unwrap();
    let order = demo.reload(&order).await;
    assert_eq!(order.reservations[0].location_code, "LOST");

    let too_many = db.found(demo.org, order.id, &request(&order, 4, 7)).await;
    assert_eq!(
        rule(too_many),
        Error::InsufficientStock {
            requested: 11,
            available: 10
        }
    );
    let request = request(&order, 4, 5);
    for _ in 0..2 {
        db.found(demo.org, order.id, &request).await.unwrap(); // sent twice
    }
    let mut everywhere = demo.everywhere().await;
    everywhere.sort();
    let expected = [("A-01-10-1", 5), ("LOST", 1), ("SHIPPING", 4)];
    assert_eq!(everywhere, expected.map(|(code, n)| (code.to_string(), n)));

    // What is not issued returns to where it was found, not to the lost goods.
    let issue = IssueRequest {
        id: None,
        lines: Some(vec![IssueLine {
            order_line_id: OrderLineId(order.lines[0].id),
            quantity: 3,
        }]),
    };
    db.issue_order(demo.org, order.id, &issue).await.unwrap();
    assert_eq!(demo.at(demo.b).await, (6, 0));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}
