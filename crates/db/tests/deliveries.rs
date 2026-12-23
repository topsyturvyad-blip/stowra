//! The inbound flow on a real PostgreSQL.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{Db, DbError, DeliveryView, ReceiveLine, ReceiveRequest};
use stowra_domain::{
    DeliveryLineId, Error, MovementId, PalletNumberSource, PalletUse, Role, SerialTracking,
    StockOwnerSettings,
};

mod common;
use common::{Demo, announce, row};

async fn receive(
    demo: &Demo,
    delivery: &DeliveryView,
    lines: Option<Vec<ReceiveLine>>,
) -> Result<DeliveryView, DbError> {
    let request = ReceiveRequest {
        id: Some(MovementId::new().0),
        to_location_id: demo.receiving,
        lines,
    };
    for _ in 0..2 {
        // Sent twice, counts once.
        demo.db.receive(demo.org, delivery.id, &request).await?;
    }
    demo.db.delivery(demo.org, delivery.id).await
}

fn line(delivery: &DeliveryView, index: usize, quantity: i64) -> ReceiveLine {
    ReceiveLine {
        delivery_line_id: Some(DeliveryLineId(delivery.lines[index].id)),
        material: None,
        batch: None,
        expiry: None,
        hu: None,
        quantity,
        serials: vec![],
    }
}

fn settings(source: PalletNumberSource) -> StockOwnerSettings {
    StockOwnerSettings {
        pallets: PalletUse::Required,
        pallet_number_source: source,
        serials: SerialTracking::Optional,
        ..Default::default()
    }
}

#[sqlx::test(migrations = false)]
async fn announced_goods_arrive_with_their_serials(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::with(&db, settings(PalletNumberSource::Delivery)).await;
    let rows = [
        row("tv-1", "P1", 2, &["S1", "S2"]), // a material nobody created before
        row("chair-1", "P1", 5, &[]),
    ];
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    assert_eq!(delivery.lines[0].missing_serials, ["S1", "S2"]);
    let again = announce(&demo, "D-1", &rows[..1]).await.unwrap();
    assert_eq!(again, delivery);
    let stolen = announce(&demo, "D-2", &[row("tv-1", "P2", 1, &["S1"])]).await;
    assert!(matches!(
        stolen,
        Err(DbError::Rule(Error::SerialUsed { .. }))
    ));

    let mut first = line(&delivery, 0, 1);
    first.serials = vec!["s2".into()];
    let after = receive(&demo, &delivery, Some(vec![first])).await.unwrap();
    assert_eq!(
        (after.lines[0].received, after.lines[0].difference),
        (1, -1)
    );
    assert_eq!(after.lines[0].serials, ["S2"]);
    let after = receive(&demo, &delivery, None).await.unwrap();
    assert!(after.lines.iter().all(|line| line.difference == 0));
    assert!(after.lines[0].missing_serials.is_empty());
    assert!(receive(&demo, &delivery, None).await.is_err());

    // Goods nobody announced show up as a difference.
    let mut extra = line(&delivery, 0, 3);
    extra.delivery_line_id = None;
    extra.material = Some("lamp".into());
    extra.hu = Some("P9".into());
    let after = receive(&demo, &delivery, Some(vec![extra])).await.unwrap();
    assert_eq!(
        (after.lines[2].announced, after.lines[2].difference),
        (0, 3)
    );

    db.close_delivery(demo.org, delivery.id).await.unwrap();
    let late = receive(&demo, &delivery, Some(vec![line(&delivery, 0, 1)])).await;
    assert!(matches!(
        late,
        Err(DbError::Rule(Error::NotPossible { .. }))
    ));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn who_numbers_the_pallet(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let rows = [
        row("tv-1", "X1", 2, &[]),
        row("chair-1", "X1", 5, &[]),
        row("chair-1", "X2", 5, &[]),
    ];
    let pallets = async |demo: &Demo| -> Vec<Option<String>> {
        let rows = demo.db.putaway(demo.org, demo.warehouse).await.unwrap();
        rows.into_iter().map(|row| row.hu).collect()
    };
    let some = |hu: &str| Some(hu.to_string());

    let demo = Demo::with(&db, settings(PalletNumberSource::Generated)).await;
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    let first = vec![line(&delivery, 0, 2)];
    receive(&demo, &delivery, Some(first)).await.unwrap();
    receive(&demo, &delivery, None).await.unwrap();
    // The two halves of X1 are on the same new pallet.
    assert_eq!(pallets(&demo).await, [some("P1"), some("P1"), some("P2")]);

    let demo = Demo::with(&db, settings(PalletNumberSource::Manual)).await;
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    assert!(matches!(
        receive(&demo, &delivery, None).await,
        Err(DbError::Rule(Error::Required { field: "hu" }))
    ));
    let mut typed = line(&delivery, 0, 2);
    typed.hu = Some("my-1".into());
    receive(&demo, &delivery, Some(vec![typed])).await.unwrap();
    assert_eq!(pallets(&demo).await, [some("MY-1")]);
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn putaway_shows_what_is_left_of_a_mixed_pallet(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::with(
        &db,
        StockOwnerSettings {
            pallet_number_source: PalletNumberSource::Delivery,
            ..Default::default()
        },
    )
    .await;
    let rows = [row("tv-1", "P1", 2, &[]), row("chair-1", "P1", 5, &[])];
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    receive(&demo, &delivery, None).await.unwrap();
    let left = async || -> Vec<(String, i64)> {
        let rows = db.putaway(demo.org, demo.warehouse).await.unwrap();
        rows.into_iter()
            .map(|row| (row.material_code, row.left))
            .collect()
    };
    let expected = |chairs, tvs| vec![("CHAIR-1".to_string(), chairs), ("TV-1".to_string(), tvs)];
    assert_eq!(left().await, expected(5, 2));
    let to_rack = |to| stowra_domain::Action::Move {
        from: demo.receiving,
        to,
    };
    demo.post_item("P1", "", 3, to_rack(demo.a)).await.unwrap();
    assert_eq!(left().await, expected(2, 2));
    demo.post_item("P1", "", 2, to_rack(demo.a)).await.unwrap();
    assert_eq!(left().await, expected(0, 2)); // the chairs are done, the pallet is not
    let request = stowra_db::PalletMove {
        id: None,
        stock_owner_id: demo.owner.id,
        hu: "P1".into(),
        to_location_id: demo.b,
    };
    db.move_pallet(demo.org, demo.warehouse, &request)
        .await
        .unwrap();
    assert!(left().await.is_empty());
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_received_serial_can_be_sold_and_taken_back(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::with(&db, settings(PalletNumberSource::Delivery)).await;
    let rows = [
        row("chair-1", "P1", 1, &["S1"]),
        row("tv-1", "P1", 1, &["T1"]),
    ];
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    receive(&demo, &delivery, None).await.unwrap();
    let order = demo.order("SO-1", None, 1).await.unwrap();
    let wrong = demo.scan(&order, Role::Operator, &["T1"]).await; // that is a TV
    assert!(matches!(
        wrong,
        Err(DbError::Rule(Error::NotPossible { .. }))
    ));
    demo.scan(&order, Role::Operator, &["S1"]).await.unwrap();
    db.remove_serial(demo.org, order.id, "S1").await.unwrap();
    // Still known as received, so it cannot be received once more.
    let delivery = announce(&demo, "D-1", &rows).await.unwrap();
    assert_eq!(delivery.lines[0].serials, ["S1"]);
    demo.scan(&order, Role::Operator, &["S1"]).await.unwrap();
    db.close().await;
}
