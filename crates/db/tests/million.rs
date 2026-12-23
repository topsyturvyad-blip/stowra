//! Speed with a million movements. It takes a minute, so it is asked for:
//! `cargo test --test million -- --ignored --nocapture`

mod common;

use std::time::{Duration, Instant};

use common::Demo;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use stowra_db::{Days, Db, HistoryFilter, IssueRequest, OrderFilter, StockFilter};
use stowra_domain::*;

const PALLETS: i64 = 345_000;
const MATERIALS: i64 = 2_000;
const PLACES: i64 = 40_000;
/// Nothing an operator waits for may take longer, half of the time.
const LIMIT: Duration = Duration::from_millis(100);

/// Half of the calls are faster than the first number, 95% than the second.
async fn measure(name: &str, times: usize, mut work: impl AsyncFnMut(usize)) -> Duration {
    let mut took = vec![];
    for i in 0..times {
        let start = Instant::now();
        work(i).await;
        took.push(start.elapsed());
    }
    took.sort();
    let (half, most) = (took[times / 2], took[times * 95 / 100]);
    println!(
        "{name:<42} {:>8.1} ms {:>8.1} ms",
        half.as_secs_f64() * 1e3,
        most.as_secs_f64() * 1e3
    );
    half
}

/// A year of pallets: received, put away, and nine of ten gone again.
async fn fill(demo: &Demo, own: &PgPool) {
    let start = Instant::now();
    let mut one = own.acquire().await.unwrap();
    sqlx::query("SELECT set_config('app.organization_id', $1, false)")
        .bind(demo.org.0.to_string())
        .execute(&mut *one)
        .await
        .unwrap();
    for sql in [
        format!(
            "INSERT INTO material (organization_id, stock_owner_id, id, code, name)
             SELECT $1, $2, gen_random_uuid(), 'M-' || n, 'Material ' || n
             FROM generate_series(1, {MATERIALS}) n WHERE $3::uuid IS NOT NULL"
        ),
        format!(
            "INSERT INTO location (organization_id, warehouse_id, id, code)
             SELECT $1, $3, gen_random_uuid(), 'R-' || n
             FROM generate_series(1, {PLACES}) n WHERE $2::uuid IS NOT NULL"
        ),
        "CREATE TEMP TABLE m AS SELECT id, row_number() OVER () - 1 AS n FROM material
         WHERE code LIKE 'M-%' AND $1::uuid <> $2::uuid AND $3::uuid IS NOT NULL"
            .into(),
        "CREATE TEMP TABLE l AS SELECT id, row_number() OVER () - 1 AS n FROM location
         WHERE code LIKE 'R-%' AND $1::uuid <> $2::uuid AND $3::uuid IS NOT NULL"
            .into(),
        "INSERT INTO app_user (organization_id, id, login, name, role, password_hash)
         SELECT $1, gen_random_uuid(), 'user-' || n, 'User ' || n, 'operator', ''
         FROM generate_series(1, 20) n WHERE $2::uuid <> $3::uuid"
            .into(),
        "CREATE TEMP TABLE u AS SELECT id, row_number() OVER () - 1 AS n FROM app_user
         WHERE $1::uuid <> $2::uuid AND $3::uuid IS NOT NULL"
            .into(),
        "CREATE UNIQUE INDEX ON m (n)".into(),
        "CREATE UNIQUE INDEX ON l (n)".into(),
        "ANALYZE".into(),
        "ALTER TABLE movement DISABLE TRIGGER USER".into(),
    ] {
        let query = sqlx::query(sqlx::AssertSqlSafe(sql.clone()));
        let query = match sql.contains("$1") {
            true => query
                .bind(demo.org.0)
                .bind(demo.owner.id.0)
                .bind(demo.warehouse.0),
            false => query,
        };
        query.execute(&mut *one).await.unwrap();
    }
    const PART: i64 = 23_000;
    for part in 0..PALLETS / PART {
        sqlx::query(
            "INSERT INTO movement (organization_id, id, warehouse_id, kind, stock_owner_id,
                 material_id, hu, to_hu, from_location_id, to_location_id, quantity, reason,
                 actor, created_at)
             SELECT $1, gen_random_uuid(), $2, s.kind, $3, m.id,
                    CASE WHEN step > 1 THEN 'HU-' || p END, CASE WHEN step < 3 THEN 'HU-' || p END,
                    CASE step WHEN 2 THEN $4 WHEN 3 THEN l.id END,
                    CASE step WHEN 1 THEN $4 WHEN 2 THEN l.id END,
                    10 + p % 90, CASE step WHEN 3 THEN 'shipped before Stowra' END,
                    u.id,
                    now() - interval '1 year' * (1 - (p * 3 + step)::float8 / $5)
             FROM generate_series($6::bigint, $7::bigint) p
             JOIN m ON m.n = p % $8 JOIN l ON l.n = p % $9 JOIN u ON u.n = p % 20
             CROSS JOIN (VALUES (1, 'receipt'), (2, 'move'), (3, 'correction')) s (step, kind)
             WHERE step < 3 OR p % 10 > 0
             ORDER BY p, step",
        )
        .bind(demo.org.0)
        .bind(demo.warehouse.0)
        .bind(demo.owner.id.0)
        .bind(demo.receiving.0)
        .bind((PALLETS * 3 + 3) as f64)
        .bind(part * PART)
        .bind((part + 1) * PART - 1)
        .bind(MATERIALS)
        .bind(PLACES)
        .execute(&mut *one)
        .await
        .unwrap();
    }
    // Add up once at the end what the trigger would do a million times.
    for sql in [
        "ANALYZE movement",
        "INSERT INTO stock (organization_id, warehouse_id, location_id, stock_owner_id,
             material_id, hu, batch, expiry, quantity)
         SELECT organization_id, warehouse_id, location_id, stock_owner_id, material_id, hu, batch,
                expiry, sum(quantity)
         FROM (SELECT *, to_location_id AS location_id FROM movement) m
         WHERE kind = 'move' AND NOT EXISTS (
             SELECT FROM movement gone WHERE gone.kind = 'correction' AND gone.hu = m.hu)
         GROUP BY 1, 2, 3, 4, 5, 6, 7, 8",
        "ALTER TABLE movement ENABLE TRIGGER USER",
    ] {
        sqlx::query(sql).execute(&mut *one).await.unwrap();
    }
    drop(one);
    let took = start.elapsed();
    sqlx::query("VACUUM ANALYZE").execute(own).await.unwrap();
    let count: f32 =
        sqlx::query_scalar("SELECT reltuples FROM pg_class WHERE relname = 'movement'")
            .fetch_one(own)
            .await
            .unwrap();
    println!("{count} movements written in {took:.0?}");
    assert!(count > 990_000.0);
}

#[sqlx::test(migrations = false)]
#[ignore = "takes a minute"]
async fn a_million_movements(pool: PgPoolOptions, options: PgConnectOptions) {
    let db = Db::connect(options.clone()).await.unwrap();
    let own = pool.connect_with(options).await.unwrap();
    let demo = Demo::new(&db).await;
    fill(&demo, &own).await;

    let mut tx = db.begin(demo.org).await.unwrap();
    let places: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT location_id FROM stock WHERE quantity > 0 LIMIT 100")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    let materials: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT DISTINCT material_id FROM stock WHERE quantity > 0 LIMIT 100")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    // Every tenth pallet is still here, so these materials are.
    let codes: Vec<String> = sqlx::query_scalar("SELECT code FROM material WHERE id = ANY ($1)")
        .bind(&materials)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    drop(tx);

    println!("{:<42} {:>11} {:>11}", "", "half under", "95% under");
    let (db, org, wh) = (&demo.db, demo.org, demo.warehouse);
    let mut medians = vec![];
    medians.push(
        measure("what is at a location", 100, async |i| {
            let place = StockFilter::Location(LocationId(places[i % places.len()]));
            assert!(!db.stock(org, place).await.unwrap().is_empty());
        })
        .await,
    );
    medians.push(
        measure("where a material is", 100, async |i| {
            let material = StockFilter::Material(MaterialId(materials[i % materials.len()]));
            assert!(!db.stock(org, material).await.unwrap().is_empty());
        })
        .await,
    );
    medians.push(
        measure("receive goods", 200, async |i| {
            demo.put(demo.a, &format!("NEW-{i}"), "", 10).await;
        })
        .await,
    );
    medians.push(
        measure("move a pallet", 200, async |i| {
            let to_b = demo.a_to_b();
            demo.post_item(&format!("NEW-{i}"), "", 10, to_b)
                .await
                .unwrap();
        })
        .await,
    );
    let mut orders = vec![];
    medians.push(
        measure("import and reserve an order, 5 lines", 100, async |i| {
            let line = |n: usize| NewOrderLine {
                material: codes[(i + n) % codes.len()].clone(),
                quantity: 5,
                ..Default::default()
            };
            let lines: Vec<_> = (0..5).map(line).collect();
            orders.push(demo.order_lines(&format!("SO-{i}"), &lines).await.unwrap());
        })
        .await,
    );
    medians.push(
        measure("pick a line", 100, async |i| {
            let task = &orders[i].reservations[0];
            let request = demo.pick_of(task, task.quantity);
            db.pick(org, orders[i].id, &request).await.unwrap();
        })
        .await,
    );
    for order in &orders {
        demo.pick_all(&demo.reload(order).await).await;
    }
    medians.push(
        measure("issue an order", 100, async |i| {
            let all = IssueRequest::default();
            db.issue_order(org, orders[i].id, &all).await.unwrap();
        })
        .await,
    );
    medians.push(
        measure("list of orders", 50, async |_| {
            db.orders(org, wh, &OrderFilter::default()).await.unwrap();
        })
        .await,
    );
    medians.push(
        measure("newest 100 movements", 50, async |_| {
            let page = HistoryFilter::default();
            assert_eq!(db.movements(org, wh, &page).await.unwrap().len(), 100);
        })
        .await,
    );
    medians.push(
        measure("100 movements from the middle", 50, async |_| {
            let page = HistoryFilter {
                before: Some(500_000),
                ..Default::default()
            };
            assert_eq!(db.movements(org, wh, &page).await.unwrap().len(), 100);
        })
        .await,
    );
    medians.push(
        measure("movements of somebody without any", 50, async |_| {
            let page = HistoryFilter {
                actor: Some(uuid::Uuid::nil()),
                ..Default::default()
            };
            assert!(db.movements(org, wh, &page).await.unwrap().is_empty());
        })
        .await,
    );
    medians.push(
        measure("audit log", 50, async |_| {
            db.audit(org, &HistoryFilter::default()).await.unwrap();
        })
        .await,
    );
    let to = chrono::Utc::now().date_naive();
    for days in [1, 31] {
        // Reports may take longer; nobody holds a scanner meanwhile.
        measure(&format!("performance report, {days} days"), 5, async |_| {
            let from = to - chrono::Days::new(days);
            let people = db.performance(org, wh, Days { from, to }).await.unwrap();
            assert_eq!(people.len(), 20);
        })
        .await;
    }
    measure("compare all stock with the ledger", 1, async |_| {
        assert_eq!(db.stock_differences(org).await.unwrap(), []);
    })
    .await;

    // Eight operators at once, all with goods of the same stock owner.
    let start = Instant::now();
    let work = (0..8).map(|person| {
        let demo = &demo;
        async move {
            for i in 0..50 {
                demo.put(demo.c, &format!("P{person}-{i}"), "", 1).await;
            }
        }
    });
    futures_join(work.collect()).await;
    let each = 400.0 / start.elapsed().as_secs_f64();
    println!("eight operators at once: {each:.0} receipts per second");
    demo.assert_stock_agrees_with_ledger().await;
    assert!(medians.iter().all(|time| *time < LIMIT), "{medians:?}");
    own.close().await;
    demo.db.close().await;
}

async fn futures_join<F: Future<Output = ()>>(work: Vec<F>) {
    let mut work: Vec<_> = work.into_iter().map(Box::pin).collect();
    std::future::poll_fn(|cx| {
        work.retain_mut(|one| one.as_mut().poll(cx).is_pending());
        match work.is_empty() {
            true => std::task::Poll::Ready(()),
            false => std::task::Poll::Pending,
        }
    })
    .await;
}
