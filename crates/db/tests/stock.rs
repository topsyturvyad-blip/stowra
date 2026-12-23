//! Runs on a real PostgreSQL; every test gets its own throw-away database.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{Db, DbError, StockFilter};
use stowra_domain::{
    Action, BatchTracking, Error, Item, Location, LocationId, Material, Movement, MovementId,
    Organization, OrganizationId, Quantity, StockOwner, StockOwnerSettings, Warehouse, WarehouseId,
    WarehouseSettings,
};

struct Demo {
    db: Db,
    org: OrganizationId,
    warehouse: WarehouseId,
    a: LocationId,
    b: LocationId,
    item: Item,
}

impl Demo {
    async fn new(db: &Db) -> Self {
        Self::with(db, StockOwnerSettings::default()).await
    }

    async fn with(db: &Db, settings: StockOwnerSettings) -> Self {
        let org = Organization::new("Demo Logistics").unwrap();
        db.create_organization(&org, "secret").await.unwrap();
        let warehouse = Warehouse::new(org.id, "Main", WarehouseSettings::default()).unwrap();
        db.create_warehouse(&warehouse).await.unwrap();
        let owner = StockOwner::new(org.id, "Demo Shop", settings).unwrap();
        db.create_stock_owner(&owner).await.unwrap();
        let material = Material::new(&owner, "chair-1", "Chair").unwrap();
        db.create_material(&material).await.unwrap();
        let [a, b] = ["A-01-00-1", "A-01-10-1"].map(|c| Location::new(&warehouse, c).unwrap());
        db.create_location(&a).await.unwrap();
        db.create_location(&b).await.unwrap();
        Self {
            db: db.clone(),
            org: org.id,
            warehouse: warehouse.id,
            a: a.id,
            b: b.id,
            item: Item::new(owner.id, material.id, "", "", None).unwrap(),
        }
    }

    async fn post(&self, quantity: i64, action: Action) -> Result<(), DbError> {
        self.post_as(MovementId::new(), quantity, action).await
    }

    async fn post_as(&self, id: MovementId, quantity: i64, action: Action) -> Result<(), DbError> {
        let quantity = Quantity::new(quantity).unwrap();
        let movement = Movement::new(self.item.clone(), quantity, action).unwrap();
        self.db
            .post_movement(self.org, self.warehouse, id, &movement)
            .await
    }

    async fn receive(&self, quantity: i64) {
        self.post(quantity, Action::Receipt { to: self.a })
            .await
            .unwrap();
    }

    fn a_to_b(&self) -> Action {
        Action::Move {
            from: self.a,
            to: self.b,
        }
    }

    async fn reserve(&self, quantity: i64, order: &str) -> Result<(), DbError> {
        let quantity = Quantity::new(quantity).unwrap();
        self.db
            .reserve(self.org, self.a, &self.item, quantity, order)
            .await
            .map(drop)
    }

    /// (on hand, reserved)
    async fn at(&self, location: LocationId) -> (i64, i64) {
        let rows = self
            .db
            .stock(self.org, StockFilter::Location(location))
            .await
            .unwrap();
        rows.iter()
            .fold((0, 0), |(q, r), row| (q + row.quantity, r + row.reserved))
    }

    /// Recomputes stock from the ledger and compares line by line.
    async fn assert_stock_agrees_with_ledger(&self) {
        let mut tx = self.db.begin(self.org).await.unwrap();
        let wrong: i64 = sqlx::query_scalar(
            "WITH ledger AS (
                 SELECT location_id, material_id, hu, batch, expiry, sum(quantity)::bigint AS quantity
                 FROM (SELECT to_location_id AS location_id, material_id, hu, batch, expiry, quantity
                       FROM movement WHERE to_location_id IS NOT NULL
                       UNION ALL
                       SELECT from_location_id, material_id, hu, batch, expiry, -quantity
                       FROM movement WHERE from_location_id IS NOT NULL) legs
                 GROUP BY 1, 2, 3, 4, 5),
             current AS (SELECT location_id, material_id, hu, batch, expiry, quantity FROM stock)
             SELECT count(*) FROM ((TABLE ledger EXCEPT TABLE current)
                                   UNION ALL (TABLE current EXCEPT TABLE ledger)) d",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(wrong, 0, "stock and ledger disagree");
    }
}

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
    demo.post(
        5,
        Action::Pick {
            from: demo.a,
            to: demo.b,
            order_ref: "SO-1".into(),
        },
    )
    .await
    .unwrap();
    demo.post(
        3,
        Action::Issue {
            from: demo.b,
            order_ref: "SO-1".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(demo.at(demo.a).await, (0, 0));
    assert_eq!(demo.at(demo.b).await, (8, 0));
    assert_short(demo.post(1, demo.a_to_b()).await);
    demo.assert_stock_agrees_with_ledger().await;
    db.close().await;
}

#[sqlx::test(migrations = false)]
async fn reservations_follow_a_move_until_issued(_: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options).await.unwrap();
    let demo = Demo::new(&db).await;
    demo.receive(10).await;
    demo.reserve(6, "SO-1").await.unwrap();
    assert_short(demo.reserve(5, "SO-2").await);

    demo.post(7, demo.a_to_b()).await.unwrap(); // 4 free + 3 of SO-1
    assert_eq!(demo.at(demo.a).await, (3, 3));
    assert_eq!(demo.at(demo.b).await, (7, 3));
    demo.post(3, demo.a_to_b()).await.unwrap();
    assert_eq!(demo.at(demo.b).await, (10, 6));

    let issue = |order: &str| Action::Issue {
        from: demo.b,
        order_ref: order.into(),
    };
    assert_short(demo.post(5, issue("SO-2")).await);
    demo.post(6, issue("SO-1")).await.unwrap();
    assert_eq!(demo.at(demo.b).await, (4, 0));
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
    let ours = Demo::new(&db).await;
    let theirs = Demo::new(&db).await;
    ours.receive(5).await;
    ours.reserve(1, "SO-1").await.unwrap();

    let mut tx = db.begin(theirs.org).await.unwrap();
    let tables: Vec<(String, bool)> = sqlx::query_as(
        "SELECT relname::text, relrowsecurity AND relforcerowsecurity FROM pg_class
         WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace
           AND relname <> '_sqlx_migrations'",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(tables.len() >= 8);
    for (table, protected) in tables {
        assert!(protected, "{table} has no row level security");
        // Asks for the other organization by name; the database must refuse.
        let sql = format!("SELECT count(*) FROM {table} WHERE organization_id = $1");
        let visible: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(ours.org.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(visible, 0, "{table} leaks rows");
    }
    let forged = sqlx::query(
        "INSERT INTO warehouse (organization_id, id, name, settings)
         VALUES ($1, gen_random_uuid(), 'forged', '{}')",
    )
    .bind(ours.org.0)
    .execute(&mut *tx)
    .await;
    assert!(forged.is_err());
    drop(tx);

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
    assert_eq!(ours.at(ours.a).await, (5, 1));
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
    ] {
        let mut tx = db.begin(demo.org).await.unwrap();
        assert!(sqlx::query(sql).execute(&mut *tx).await.is_err(), "{sql}");
    }
    // Not even the owner of the tables can.
    let owner = PgPoolOptions::new().connect_with(options).await.unwrap();
    for sql in ["UPDATE movement SET quantity = 1", "TRUNCATE movement"] {
        assert!(sqlx::query(sql).execute(&owner).await.is_err(), "{sql}");
    }
    owner.close().await;
    db.close().await;
}
