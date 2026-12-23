//! Runs on a real PostgreSQL; every test gets its own throw-away database.

use chrono::{TimeDelta, Utc};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{
    CountedPlace, Db, DbError, NewCount, NewWave, NewWorkLog, PalletMove, PalletSizeRequest,
    StepRequest,
};
use stowra_domain::{
    Action, BatchTracking, Error, MovementId, PalletUse, ProcessSteps, Role, SerialTracking, Step,
    StockOwnerSettings, UserRole,
};

mod common;
use common::{Demo, announce, row};

fn assert_short(result: Result<(), DbError>) {
    assert!(
        matches!(result, Err(DbError::Rule(Error::InsufficientStock { .. }))),
        "{result:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn every_movement_keeps_stock_and_ledger_equal(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    demo.post(4, demo.a_to_b()).await.unwrap();
    demo.post(
        1,
        Action::CorrectionDown {
            at: demo.a,
            reason: "damaged".into(),
        },
    )
    .await
    .unwrap();
    demo.post(
        2,
        Action::CorrectionUp {
            at: demo.b,
            reason: "found".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(demo.at(demo.a).await, (5, 0));
    assert_eq!(demo.at(demo.b).await, (6, 0));
    assert_short(demo.post(6, demo.a_to_b()).await);
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn reservations_follow_a_move(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    demo.order("SO-1", None, 6).await.unwrap();
    demo.post(7, demo.a_to_b()).await.unwrap(); // 4 free + 3 of SO-1
    assert_eq!(demo.at(demo.a).await, (3, 3));
    assert_eq!(demo.at(demo.b).await, (7, 3));
    demo.post(3, demo.a_to_b()).await.unwrap();
    assert_eq!(demo.at(demo.b).await, (10, 6));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn goods_leave_a_pallet_or_go_with_it(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    for (pallets, new_hu) in [
        (PalletUse::Optional, None),
        (PalletUse::Required, Some("P1")),
    ] {
        let settings = StockOwnerSettings {
            pallets,
            ..Default::default()
        };
        let demo = Demo::with(&db, settings).await;
        demo.put(demo.a, "HU-1", "", 10).await;
        let post = |quantity| demo.post_item("HU-1", "", quantity, demo.a_to_b());
        assert_eq!(post(4).await.unwrap().as_deref(), new_hu);
        // The other 6 are all that is left on it, so the pallet itself goes.
        assert_eq!(post(6).await.unwrap().as_deref(), Some("HU-1"));
        assert_eq!(demo.at(demo.b).await, (10, 0));
        demo.assert_stock_agrees_with_ledger().await;
    }
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn a_pallet_is_in_one_place_and_moves_whole(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        batches: BatchTracking::Yes,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    demo.put(demo.a, "HU-1", "B1", 10).await;
    demo.put(demo.a, "HU-1", "B2", 5).await;
    let elsewhere = Action::Receipt { to: demo.b };
    assert!(matches!(
        demo.post_item("HU-1", "B1", 1, elsewhere).await,
        Err(DbError::Rule(Error::PalletElsewhere))
    ));

    demo.order("SO-1", None, 12).await.unwrap();
    let request = PalletMove {
        id: Some(MovementId::new().0),
        stock_owner_id: demo.item.stock_owner_id,
        hu: "hu-1".into(),
        to_location_id: demo.b,
    };
    for _ in 0..2 {
        let moved = db.move_pallet(demo.org, demo.warehouse, &request).await;
        moved.unwrap(); // sent twice, moved once
    }
    assert_eq!(demo.at(demo.a).await, (0, 0));
    assert_eq!(demo.at(demo.b).await, (15, 12));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn simultaneous_moves_never_oversell(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = std::sync::Arc::new(Demo::new(&db).await);
    demo.receive(50).await;
    let mut phones = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let demo = demo.clone();
        phones.spawn(async move { demo.post(10, demo.a_to_b()).await });
    }
    let results = phones.join_all().await;
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 5);
    results
        .into_iter()
        .filter(|r| r.is_err())
        .for_each(assert_short);
    assert_eq!(demo.at(demo.b).await, (50, 0));
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn repeated_request_counts_once(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    let id = MovementId::new();
    let receipt = Action::Receipt { to: demo.a };
    demo.post_as(id, 5, receipt.clone()).await.unwrap();
    demo.post_as(id, 5, receipt.clone()).await.unwrap();
    assert_eq!(demo.at(demo.a).await, (5, 0));
    let changed = demo.post_as(id, 6, receipt).await;
    assert!(matches!(changed, Err(DbError::AlreadyExists(_))));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn receipt_obeys_owner_settings(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        batches: BatchTracking::Yes,
        ..Default::default()
    };
    let demo = Demo::with(&db, settings).await;
    let result = demo.post(1, Action::Receipt { to: demo.a }).await;
    assert!(matches!(
        result,
        Err(DbError::Rule(Error::Required { field: "batch" }))
    ));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn organizations_are_isolated_by_the_database(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let settings = StockOwnerSettings {
        process: ProcessSteps {
            packing: true,
            ..Default::default()
        },
        serials: SerialTracking::Optional,
        ..Default::default()
    };
    let ours = Demo::with(&db, settings).await;
    let theirs = Demo::new(&db).await;
    let actor = db.actor(ours.org, "secret").await.unwrap().unwrap();
    let hash = "not a real hash";
    let user = db
        .create_user(&actor, "Demo", "Demo User", UserRole::Operator, hash)
        .await
        .unwrap();
    let log = NewWorkLog {
        id: None,
        work: "Cleaning".into(),
        started_at: Utc::now() - TimeDelta::hours(1),
        ended_at: Utc::now(),
    };
    db.log_work(ours.org, ours.warehouse, user.id, &log)
        .await
        .unwrap();
    let events = ["order.new".to_string()];
    db.create_webhook(ours.org, "https://example.com", &events, "key")
        .await
        .unwrap();
    ours.receive(5).await;
    let order = ours.order("SO-1", None, 1).await.unwrap();
    ours.scan(&order, Role::Operator, &["S1"]).await.unwrap();
    announce(&ours, "D-1", &[row("tv-1", "P1", 1, &[])])
        .await
        .unwrap();
    let wave = NewWave {
        id: None,
        stock_owner_id: ours.owner.id,
        order_ids: vec![order.id],
    };
    db.create_wave(ours.org, ours.warehouse, &wave)
        .await
        .unwrap();
    let count = NewCount {
        id: None,
        stock_owner_id: ours.owner.id,
        location_ids: None,
    };
    let count = db.open_count(ours.org, ours.warehouse, &count).await;
    let empty = CountedPlace {
        id: None,
        location_id: ours.a,
        lines: vec![],
    };
    db.count_place(ours.org, count.unwrap(), &empty)
        .await
        .unwrap();
    let picked = ours.order("SO-2", None, 1).await.unwrap();
    ours.pick_all(&picked).await;
    let packed = StepRequest {
        step: Step::Packing,
        note: None,
    };
    db.do_step(ours.org, picked.id, &packed).await.unwrap();
    ours.put(ours.b, "P2", "", 1).await;
    let size = PalletSizeRequest {
        stock_owner_id: ours.owner.id,
        hu: "P2".into(),
        size: "EUR".into(),
    };
    db.set_pallet_size(ours.org, ours.warehouse, &size)
        .await
        .unwrap();
    assert!(matches!(
        db.order(theirs.org, order.id).await,
        Err(DbError::NotFound(_))
    ));

    let mut own = db.begin(ours.org).await.unwrap();
    let mut tx = db.begin(theirs.org).await.unwrap();
    let tables: Vec<(String, bool)> = sqlx::query_as(
        "SELECT relname::text, relrowsecurity AND relforcerowsecurity FROM pg_class
         WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace
           AND relname <> '_sqlx_migrations'",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(tables.len() >= 26);
    for (table, protected) in tables {
        assert!(protected, "{table} has no row level security");
        // Asks for the other organization by name; the database must refuse.
        let sql = format!("SELECT count(*) FROM {table} WHERE organization_id = $1");
        let mut counts = vec![];
        for reader in [&mut own, &mut tx] {
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
                .bind(ours.org.0)
                .fetch_one(&mut **reader)
                .await
                .unwrap();
            counts.push(count);
        }
        assert!(counts[0] > 0, "{table} is empty, so this proves nothing");
        assert_eq!(counts[1], 0, "{table} leaks rows");
    }
    let forged = sqlx::query(
        "INSERT INTO warehouse (organization_id, id, name, settings)
         VALUES ($1, gen_random_uuid(), 'forged', '{}')",
    )
    .bind(ours.org.0)
    .execute(&mut *tx)
    .await;
    assert!(forged.is_err());
    drop((own, tx)); // or close() below would wait for them

    // Goods cannot be moved onto another organization's location either.
    ours.post(
        1,
        Action::Move {
            from: ours.a,
            to: theirs.a,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(ours.at(ours.a).await, (4, 1));
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn application_cannot_rewrite_history(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options.clone()).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(5).await;
    for sql in [
        "UPDATE movement SET quantity = 1",
        "DELETE FROM movement",
        "UPDATE stock SET quantity = 99",
        "DELETE FROM stock",
        "UPDATE audit SET actor = NULL",
        "DELETE FROM audit",
        "INSERT INTO audit (organization_id, action, record, changes)
         VALUES (current_organization(), 'insert', 'forged', '{}')",
    ] {
        let mut tx = db.begin(demo.org).await.unwrap();
        assert!(sqlx::query(sql).execute(&mut *tx).await.is_err(), "{sql}");
    }
    // Not even the owner of the tables can.
    let owner = PgPoolOptions::new().connect_with(options).await.unwrap();
    for sql in [
        "UPDATE movement SET quantity = 1",
        "TRUNCATE movement",
        "TRUNCATE audit",
    ] {
        assert!(sqlx::query(sql).execute(&owner).await.is_err(), "{sql}");
    }
    owner.close().await;
    db.close().await;
}

/// Empty lines go, and a stock changed by hand is found out.
#[sqlx::test(migrations = false)]
async fn the_stock_check_finds_tampering(pool: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options.clone()).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(5).await;
    demo.post(5, demo.a_to_b()).await.unwrap();
    assert_eq!(db.stock_differences(demo.org).await.unwrap(), []);

    let own = pool.connect_with(options).await.unwrap();
    let mut tx = own.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.organization_id', $1, true)")
        .bind(demo.org.0.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let lines: i64 = sqlx::query_scalar("SELECT count(*) FROM stock")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(lines, 1);
    sqlx::query("UPDATE stock SET quantity = 7")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let found = db.stock_differences(demo.org).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].location_code, "A-01-10-1");
    assert_eq!((found[0].in_stock, found[0].in_ledger), (7, 5));
    own.close().await;
    db.close().await;
}
