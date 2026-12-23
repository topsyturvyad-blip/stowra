//! A database made by an older version, with data in it, must survive the
//! migrations. Add data here for every migration that changes existing rows.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use stowra_db::{Db, StockFilter};
use stowra_domain::{MaterialId, OrganizationId};
use uuid::Uuid;

/// An order with a scanned serial number, half of the goods still on the place
/// `a`, and nothing left on the place `b`.
const OLD_DATA: &str = "
DO $$
DECLARE
    org uuid := '00000000-0000-7000-8000-000000000001';
    x uuid := '00000000-0000-7000-8000-000000000002';
    a uuid := gen_random_uuid();
    b uuid := gen_random_uuid();
BEGIN
    PERFORM set_config('app.organization_id', org::text, true);
    INSERT INTO organization VALUES (org, 'Old', sha256('stw_old'));
    INSERT INTO warehouse VALUES (org, x, 'Main', '{}');
    INSERT INTO stock_owner VALUES (org, x, 'Demo', '{}');
    INSERT INTO material (organization_id, stock_owner_id, id, code, name)
        VALUES (org, x, x, 'LAMP', 'Lamp');
    INSERT INTO location (organization_id, warehouse_id, id, code)
        VALUES (org, x, a, 'A-01-00-1'), (org, x, b, 'A-01-10-1');
    INSERT INTO outbound_order (organization_id, id, warehouse_id, stock_owner_id, number,
                                recipient, planned_date, status)
        VALUES (org, x, x, x, 'SO-1', 'Client', '2030-01-01', 'issued');
    INSERT INTO order_line (organization_id, id, order_id, line, material_id, quantity)
        VALUES (org, x, x, 1, x, 1);
    INSERT INTO serial (organization_id, stock_owner_id, serial, order_line_id, scanned_by)
        VALUES (org, x, 'S1', x, 'operator');
    INSERT INTO movement (organization_id, id, warehouse_id, kind, stock_owner_id, material_id,
                          hu, to_hu, from_location_id, to_location_id, quantity)
        VALUES (org, gen_random_uuid(), x, 'receipt', x, x, NULL, 'P1', NULL, b, 8);
    INSERT INTO movement (organization_id, id, warehouse_id, kind, stock_owner_id, material_id,
                          hu, to_hu, from_location_id, to_location_id, quantity)
        VALUES (org, gen_random_uuid(), x, 'move', x, x, 'P1', 'P1', b, a, 8);
END $$";

#[sqlx::test(migrations = false)]
async fn old_data_survives(pool: PgPoolOptions, options: PgConnectOptions) {
    let own = pool.connect_with(options.clone()).await.unwrap();
    sqlx::migrate!().run_to(2, &own).await.unwrap();
    sqlx::query(OLD_DATA).execute(&own).await.unwrap();
    own.close().await;

    let db = Db::connect(options).await.unwrap();
    let id = |n: u128| Uuid::from_u128(0x7000_8000_0000_0000_0000 + n);
    let org = OrganizationId(id(1));
    // The key still opens the door, with all rights.
    let actor = db.actor(org, "stw_old").await.unwrap().unwrap();
    assert_eq!(actor.permissions, stowra_domain::Permission::ALL);
    let mut tx = db.begin(org).await.unwrap();
    let of_serial: Uuid = sqlx::query_scalar("SELECT material_id FROM serial")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(of_serial, id(2));
    let lines: i64 = sqlx::query_scalar("SELECT count(*) FROM stock")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(lines, 1); // the empty one is gone
    drop(tx);
    let stock = db.stock(org, StockFilter::Material(MaterialId(id(2))));
    assert_eq!(stock.await.unwrap()[0].quantity, 8);
    assert_eq!(db.stock_differences(org).await.unwrap(), []);
    db.close().await;
}
