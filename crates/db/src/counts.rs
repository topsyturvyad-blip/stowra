use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use stowra_domain::{
    Action, CountId, Error, Item, LocationId, MaterialId, Movement, MovementId, OrderLineId,
    OrganizationId, Quantity, SerialTracking, StockOwnerId, WarehouseId, clean_serial,
};
use uuid::Uuid;

use crate::{Db, DbError, Result, work::Work};

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewCount {
    /// Chosen by the client, so that a repeated request counts once. It
    /// becomes the id of the count.
    pub id: Option<CountId>,
    pub stock_owner_id: StockOwnerId,
    /// Omitted: everywhere this owner has goods now.
    pub location_ids: Option<Vec<LocationId>>,
}

/// Everything found on one location. Sending it again replaces the first count.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountedPlace {
    /// Chosen by the client, so that a repeated request counts once. A real
    /// second count needs a new one.
    pub id: Option<Uuid>,
    pub location_id: LocationId,
    /// Empty when the location is empty.
    pub lines: Vec<CountedLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountedLine {
    /// Material code as typed.
    pub material: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
    #[serde(default)]
    pub serials: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct CountView {
    pub id: CountId,
    pub warehouse_id: WarehouseId,
    pub stock_owner_id: StockOwnerId,
    pub number: i64,
    /// `open` or `closed`.
    pub status: String,
    pub places: Vec<CountPlaceView>,
    pub lines: Vec<CountLineView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct CountPlaceView {
    pub location_id: Uuid,
    pub location_code: String,
    pub counted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct CountLineView {
    pub location_id: Uuid,
    pub location_code: String,
    pub material_id: Uuid,
    pub material_code: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub expected: i64,
    pub counted: i64,
    /// Counted minus expected.
    pub difference: i64,
    pub serials: Vec<String>,
    /// Counted, but already issued according to the system.
    pub issued_serials: Vec<String>,
    /// Received on this pallet and never issued, but not counted. Known only
    /// for goods on pallets.
    pub missing_serials: Vec<String>,
}

impl CountLineView {
    pub fn is_right(&self) -> bool {
        self.difference == 0 && self.issued_serials.is_empty() && self.missing_serials.is_empty()
    }

    fn item(&self, owner: StockOwnerId) -> Item {
        Item {
            stock_owner_id: owner,
            material_id: MaterialId(self.material_id),
            hu: self.hu.clone(),
            batch: self.batch.clone(),
            expiry: self.expiry,
        }
    }
}

/// A promise whose goods turned out not to exist.
struct Broken {
    line: Uuid,
    quantity: i64,
    created_at: DateTime<Utc>,
}

impl Db {
    pub async fn open_count(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        new: &NewCount,
    ) -> Result<CountId> {
        let id = new.id.unwrap_or_else(CountId::new);
        let payload = json!({ "count": new, "warehouse": warehouse });
        let Some(tx) = self.begin_once(org, new.id.map(|id| id.0), payload).await? else {
            return Ok(id);
        };
        let mut work = Work::start(tx, org, warehouse, new.stock_owner_id).await?;
        sqlx::query(
            "INSERT INTO stock_count (organization_id, id, warehouse_id, stock_owner_id, number)
             SELECT $1, $2, $3, $4, coalesce(max(number), 0) + 1 FROM stock_count
             WHERE stock_owner_id = $4",
        )
        .bind(org.0)
        .bind(id.0)
        .bind(warehouse.0)
        .bind(new.stock_owner_id.0)
        .execute(&mut *work.tx)
        .await?;
        let chosen: Option<Vec<Uuid>> = new
            .location_ids
            .as_ref()
            .map(|ids| ids.iter().map(|id| id.0).collect());
        let places = sqlx::query(
            "INSERT INTO count_place (organization_id, count_id, location_id)
             SELECT organization_id, $1, id FROM location c
             WHERE warehouse_id = $2 AND CASE WHEN $3::uuid[] IS NULL
                 THEN EXISTS (SELECT FROM stock s
                              WHERE s.organization_id = c.organization_id
                                AND s.location_id = c.id AND s.stock_owner_id = $4
                                AND s.quantity > 0)
                 ELSE id = ANY ($3) END",
        )
        .bind(id.0)
        .bind(warehouse.0)
        .bind(&chosen)
        .bind(new.stock_owner_id.0)
        .execute(&mut *work.tx)
        .await?;
        if chosen.is_some_and(|ids| ids.len() as u64 != places.rows_affected()) {
            return Err(DbError::NotFound("location"));
        }
        if places.rows_affected() == 0 {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "there is nothing to count",
            }));
        }
        work.commit().await?;
        Ok(id)
    }

    pub async fn count_place(
        &self,
        org: OrganizationId,
        count: CountId,
        place: &CountedPlace,
    ) -> Result<()> {
        let payload = json!({ "counted": place, "count": count });
        let Some(tx) = self.begin_once(org, place.id, payload).await? else {
            return Ok(());
        };
        let mut work = Work::on_count(tx, org, count).await?;
        let marked = sqlx::query(
            "UPDATE count_place SET counted_at = now() WHERE count_id = $1 AND location_id = $2",
        )
        .bind(count.0)
        .bind(place.location_id.0)
        .execute(&mut *work.tx)
        .await?;
        if marked.rows_affected() == 0 {
            return Err(DbError::NotFound("location in this count"));
        }
        sqlx::query("DELETE FROM count_line WHERE count_id = $1 AND location_id = $2")
            .bind(count.0)
            .bind(place.location_id.0)
            .execute(&mut *work.tx)
            .await?;

        // item -> (expected, counted, serials)
        let mut lines: HashMap<Item, (i64, i64, Vec<String>)> = HashMap::new();
        #[derive(sqlx::FromRow)]
        struct Expected {
            material_id: Uuid,
            hu: Option<String>,
            batch: Option<String>,
            expiry: Option<NaiveDate>,
            quantity: i64,
        }
        let expected: Vec<Expected> = sqlx::query_as(
            "SELECT material_id, hu, batch, expiry, quantity FROM stock
             WHERE location_id = $1 AND stock_owner_id = $2 AND quantity > 0",
        )
        .bind(place.location_id.0)
        .bind(work.owner.id.0)
        .fetch_all(&mut *work.tx)
        .await?;
        for row in expected {
            let item = Item {
                stock_owner_id: work.owner.id,
                material_id: MaterialId(row.material_id),
                hu: row.hu,
                batch: row.batch,
                expiry: row.expiry,
            };
            lines.insert(item, (row.quantity, 0, vec![]));
        }
        for (number, line) in (1..).zip(&place.lines) {
            let code = work
                .owner
                .settings
                .material_code
                .normalize(&line.material)?;
            let material: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM material WHERE stock_owner_id = $1 AND code = $2",
            )
            .bind(work.owner.id.0)
            .bind(&code)
            .fetch_optional(&mut *work.tx)
            .await?;
            let material = material.ok_or(DbError::Rule(Error::UnknownMaterial {
                line: number,
                material: code,
            }))?;
            let item = Item::new(
                work.owner.id,
                MaterialId(material),
                line.hu.as_deref().unwrap_or_default(),
                line.batch.as_deref().unwrap_or_default(),
                line.expiry,
            )?;
            if !lines.contains_key(&item) {
                work.owner.settings.check_received(&item)?;
            }
            if line.quantity != 0 {
                Quantity::new(line.quantity)?;
            }
            if !line.serials.is_empty() && work.owner.settings.serials == SerialTracking::No {
                return Err(DbError::Rule(Error::NotUsed { field: "serial" }));
            }
            let entry = lines.entry(item).or_default();
            entry.1 += line.quantity;
            for serial in &line.serials {
                let serial = clean_serial(serial)?;
                if !entry.2.contains(&serial) {
                    entry.2.push(serial);
                }
            }
            if entry.2.len() as i64 > entry.1 {
                return Err(DbError::Rule(Error::SerialCount {
                    line: number,
                    issued: entry.1,
                    serials: entry.2.len() as i64,
                }));
            }
        }
        for (item, (expected, counted, serials)) in lines {
            sqlx::query(
                "INSERT INTO count_line (organization_id, id, count_id, location_id, material_id,
                     hu, batch, expiry, expected, counted, serials)
                 VALUES ($1, gen_random_uuid(), $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(org.0)
            .bind(count.0)
            .bind(place.location_id.0)
            .bind(item.material_id.0)
            .bind(&item.hu)
            .bind(&item.batch)
            .bind(item.expiry)
            .bind(expected)
            .bind(counted)
            .bind(&serials)
            .execute(&mut *work.tx)
            .await?;
        }
        work.commit().await
    }

    /// Corrects the stock by the differences. Orders whose goods turn out not
    /// to exist get others; if there are none, nothing is closed and the error
    /// names the orders.
    pub async fn close_count(&self, org: OrganizationId, count: CountId) -> Result<()> {
        let tx = self.begin(org).await?;
        let mut work = Work::on_count(tx, org, count).await?;
        let uncounted: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM count_place WHERE count_id = $1 AND counted_at IS NULL)",
        )
        .bind(count.0)
        .fetch_one(&mut *work.tx)
        .await?;
        if uncounted {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "some locations are not counted yet",
            }));
        }
        let number: i64 = sqlx::query_scalar("SELECT number FROM stock_count WHERE id = $1")
            .bind(count.0)
            .fetch_one(&mut *work.tx)
            .await?;
        let reason = format!("stock count {number}");
        // Missing goods first: a pallet found elsewhere must leave its old place.
        let mut lines = count_lines(&mut work.tx, count).await?;
        lines.sort_by_key(|line| line.difference);
        // Closed first: the corrections below undo what other open counts say.
        sqlx::query("UPDATE stock_count SET status = 'closed' WHERE id = $1")
            .bind(count.0)
            .execute(&mut *work.tx)
            .await?;
        let mut broken = vec![];
        for line in &lines {
            let at = LocationId(line.location_id);
            let item = line.item(work.owner.id);
            let action = match line.difference {
                0 => continue,
                ..0 => {
                    let missing = -line.difference;
                    broken.extend(work.break_promises(at, &item, missing).await?);
                    Action::CorrectionDown {
                        at,
                        reason: reason.clone(),
                    }
                }
                _ => {
                    work.check_pallet_not_elsewhere(at, &item).await?;
                    Action::CorrectionUp {
                        at,
                        reason: reason.clone(),
                    }
                }
            };
            let quantity = Quantity::new(line.difference.abs())?;
            let movement = Movement::new(item, quantity, action)?;
            work.apply(MovementId::new(), &movement).await?;
        }
        work.promise_again(broken).await?;
        for line in &lines {
            for serial in &line.serials {
                sqlx::query(
                    "INSERT INTO serial (organization_id, stock_owner_id, serial, material_id, hu,
                         received_at)
                     VALUES ($1, $2, $3, $4, $5, now())
                     ON CONFLICT (organization_id, stock_owner_id, serial)
                     DO UPDATE SET hu = excluded.hu, received_at = coalesce(serial.received_at, now())
                     WHERE serial.order_line_id IS NULL",
                )
                .bind(org.0)
                .bind(work.owner.id.0)
                .bind(serial)
                .bind(line.material_id)
                .bind(&line.hu)
                .execute(&mut *work.tx)
                .await?;
            }
        }
        work.commit().await
    }

    pub async fn count(&self, org: OrganizationId, id: CountId) -> Result<CountView> {
        let mut tx = self.begin(org).await?;
        let head: Option<(Uuid, Uuid, i64, String)> = sqlx::query_as(
            "SELECT warehouse_id, stock_owner_id, number, status FROM stock_count WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let (warehouse, owner, number, status) = head.ok_or(DbError::NotFound("stock count"))?;
        let places = sqlx::query_as(
            "SELECT p.location_id, c.code AS location_code, p.counted_at IS NOT NULL AS counted
             FROM count_place p
             JOIN location c ON c.organization_id = p.organization_id AND c.id = p.location_id
             WHERE p.count_id = $1 ORDER BY c.code",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        Ok(CountView {
            id,
            warehouse_id: WarehouseId(warehouse),
            stock_owner_id: StockOwnerId(owner),
            number,
            status,
            places,
            lines: count_lines(&mut tx, id).await?,
        })
    }
}

async fn count_lines(tx: &mut sqlx::PgConnection, count: CountId) -> Result<Vec<CountLineView>> {
    Ok(sqlx::query_as(
        "SELECT l.location_id, c.code AS location_code, l.material_id, m.code AS material_code,
                l.hu, l.batch, l.expiry, l.expected, l.counted,
                l.counted - l.expected AS difference, l.serials,
                ARRAY(SELECT s.serial FROM serial s JOIN order_line ol ON ol.id = s.order_line_id
                      JOIN outbound_order o ON o.id = ol.order_id
                      WHERE s.stock_owner_id = m.stock_owner_id AND s.serial = ANY (l.serials)
                        AND o.status = 'issued' ORDER BY s.serial) AS issued_serials,
                ARRAY(SELECT s.serial FROM serial s
                      LEFT JOIN order_line ol ON ol.id = s.order_line_id
                      LEFT JOIN outbound_order o ON o.id = ol.order_id
                      WHERE s.stock_owner_id = m.stock_owner_id AND s.material_id = l.material_id
                        AND s.hu = l.hu AND s.received_at IS NOT NULL
                        AND o.status IS DISTINCT FROM 'issued'
                        AND (cardinality(l.serials) > 0 OR l.counted = 0)
                        AND s.serial <> ALL (l.serials) ORDER BY s.serial) AS missing_serials
         FROM count_line l
         JOIN location c ON c.organization_id = l.organization_id AND c.id = l.location_id
         JOIN material m ON m.organization_id = l.organization_id AND m.id = l.material_id
         WHERE l.count_id = $1 ORDER BY c.code, m.code, l.hu, l.expiry, l.batch",
    )
    .bind(count.0)
    .fetch_all(tx)
    .await?)
}

impl Work {
    /// Work on a stock count that is still open.
    async fn on_count(
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        org: OrganizationId,
        count: CountId,
    ) -> Result<Self> {
        let (warehouse, owner): (Uuid, Uuid) =
            sqlx::query_as("SELECT warehouse_id, stock_owner_id FROM stock_count WHERE id = $1")
                .bind(count.0)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(DbError::NotFound("stock count"))?;
        let mut work = Self::start(tx, org, WarehouseId(warehouse), StockOwnerId(owner)).await?;
        let status: String = sqlx::query_scalar("SELECT status FROM stock_count WHERE id = $1")
            .bind(count.0)
            .fetch_one(&mut *work.tx)
            .await?;
        if status == "closed" {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "this stock count is already closed",
            }));
        }
        Ok(work)
    }

    /// Frees `missing` pieces of a stock line, taking them from the latest
    /// reservations that are not picked yet.
    async fn break_promises(
        &mut self,
        at: LocationId,
        item: &Item,
        missing: i64,
    ) -> Result<Vec<Broken>> {
        let (stock_id, line) = self.stock_line(at, item).await?;
        let mut left = missing - line.free();
        let promises: Vec<(Uuid, Uuid, i64, DateTime<Utc>)> = sqlx::query_as(
            "SELECT id, order_line_id, quantity, created_at FROM reservation
             WHERE stock_id = $1 AND picked_from_location_id IS NULL
             ORDER BY created_at DESC, id DESC",
        )
        .bind(stock_id)
        .fetch_all(&mut *self.tx)
        .await?;
        let mut broken = vec![];
        for (id, line, quantity, created_at) in promises {
            if left <= 0 {
                break;
            }
            let taken = left.min(quantity);
            left -= taken;
            self.shrink_reservation(id, taken).await?;
            broken.push(Broken {
                line,
                quantity: taken,
                created_at,
            });
        }
        Ok(broken)
    }

    /// Finds other goods for broken promises, the oldest first.
    async fn promise_again(&mut self, mut broken: Vec<Broken>) -> Result<()> {
        broken.sort_by_key(|promise| promise.created_at);
        let mut orders: Vec<String> = vec![];
        for promise in broken {
            let (material, batch, order): (Uuid, Option<String>, String) = sqlx::query_as(
                "SELECT l.material_id, l.batch, o.number FROM order_line l
                 JOIN outbound_order o ON o.organization_id = l.organization_id
                                      AND o.id = l.order_id
                 WHERE l.id = $1",
            )
            .bind(promise.line)
            .fetch_one(&mut *self.tx)
            .await?;
            let plan = self
                .find_goods(MaterialId(material), promise.quantity, batch.as_deref())
                .await?;
            let Ok(plan) = plan else {
                if !orders.contains(&order) {
                    orders.push(order);
                }
                continue;
            };
            for (stock_id, quantity) in plan {
                let line = OrderLineId(promise.line);
                self.insert_reservation(line, stock_id, quantity, Some(promise.created_at))
                    .await?;
            }
        }
        if orders.is_empty() {
            Ok(())
        } else {
            Err(DbError::Rule(Error::PromisedGoodsMissing { orders }))
        }
    }

    async fn check_pallet_not_elsewhere(&mut self, at: LocationId, item: &Item) -> Result<()> {
        let elsewhere: Option<String> = sqlx::query_scalar(
            "SELECT c.code FROM stock s
             JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
             WHERE s.stock_owner_id = $1 AND s.hu = $2 AND s.quantity > 0 AND s.location_id <> $3
             LIMIT 1",
        )
        .bind(self.owner.id.0)
        .bind(&item.hu)
        .bind(at.0)
        .fetch_optional(&mut *self.tx)
        .await?;
        match elsewhere {
            Some(location) => Err(DbError::Rule(Error::PalletCountedElsewhere {
                hu: item.hu.clone().unwrap_or_default(),
                location,
            })),
            None => Ok(()),
        }
    }
}
