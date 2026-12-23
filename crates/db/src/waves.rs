use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stowra_domain::{
    Action, Error, Item, LocationId, MaterialId, Movement, MovementId, OrderId, OrganizationId,
    PickingMode, Quantity, ReservationId, StockOwnerId, WarehouseId, WaveId,
};
use uuid::Uuid;

use crate::{
    Db, DbError, Result,
    work::{Becomes, Work},
};

/// Orders of one stock owner to be collected in one go.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewWave {
    /// Chosen by the client, so that a repeated request counts once. It
    /// becomes the id of the wave.
    pub id: Option<WaveId>,
    pub stock_owner_id: StockOwnerId,
    pub order_ids: Vec<OrderId>,
}

/// Goods taken from one place for all orders of the wave together.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CollectRequest {
    pub id: Option<Uuid>,
    pub from_location_id: LocationId,
    pub material_id: MaterialId,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
    pub to_location_id: LocationId,
    pub to_hu: Option<String>,
}

/// Collected goods put with the rest of their order.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DistributeRequest {
    pub id: Option<Uuid>,
    pub reservation_id: ReservationId,
    pub quantity: i64,
    pub to_location_id: LocationId,
    pub to_hu: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct WaveView {
    pub id: WaveId,
    pub warehouse_id: WarehouseId,
    pub stock_owner_id: StockOwnerId,
    pub number: i64,
    /// `open` or `closed`.
    pub status: String,
    pub orders: Vec<WaveOrder>,
    /// What to take from where, for all orders together.
    pub to_collect: Vec<CollectLine>,
    /// Collected goods and the order each part is for.
    pub to_distribute: Vec<ToDistribute>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct WaveOrder {
    pub id: Uuid,
    pub number: String,
    pub recipient: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct CollectLine {
    pub location_id: Uuid,
    pub location_code: String,
    pub material_id: Uuid,
    pub material_code: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct ToDistribute {
    pub reservation_id: Uuid,
    pub order_id: Uuid,
    pub order_number: String,
    pub recipient: String,
    pub location_id: Uuid,
    pub location_code: String,
    pub material_id: Uuid,
    pub material_code: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
}

impl Db {
    pub async fn create_wave(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        new: &NewWave,
    ) -> Result<WaveId> {
        let id = new.id.unwrap_or_else(WaveId::new);
        let payload = json!({ "wave": new, "warehouse": warehouse });
        let Some(tx) = self.begin_once(org, new.id.map(|id| id.0), payload).await? else {
            return Ok(id);
        };
        let mut work = Work::start(tx, org, warehouse, new.stock_owner_id).await?;
        if work.owner.settings.process.picking == PickingMode::Order {
            return Err(DbError::Rule(Error::NotUsed { field: "wave" }));
        }
        if new.order_ids.is_empty() {
            return Err(DbError::Rule(Error::Required { field: "order_ids" }));
        }
        sqlx::query(
            "INSERT INTO wave (organization_id, id, warehouse_id, stock_owner_id, number)
             SELECT $1, $2, $3, $4, coalesce(max(number), 0) + 1 FROM wave
             WHERE stock_owner_id = $4",
        )
        .bind(org.0)
        .bind(id.0)
        .bind(warehouse.0)
        .bind(new.stock_owner_id.0)
        .execute(&mut *work.tx)
        .await?;
        for order in &new.order_ids {
            let added = sqlx::query(
                "UPDATE outbound_order o SET wave_id = $1
                 WHERE id = $2 AND warehouse_id = $3 AND stock_owner_id = $4
                   AND status = 'reserved' AND wave_id IS NULL
                   AND NOT EXISTS (
                       SELECT FROM reservation r JOIN order_line l ON l.id = r.order_line_id
                       WHERE l.order_id = o.id AND r.picked_from_location_id IS NOT NULL)",
            )
            .bind(id.0)
            .bind(order.0)
            .bind(warehouse.0)
            .bind(new.stock_owner_id.0)
            .execute(&mut *work.tx)
            .await?;
            if added.rows_affected() == 0 {
                return Err(DbError::Rule(Error::NotPossible {
                    problem: "a wave takes reserved orders of its stock owner and warehouse \
                              that are not picked yet and in no other wave",
                }));
            }
        }
        work.commit().await?;
        Ok(id)
    }

    /// Takes goods for the wave; the earliest planned orders are served first.
    pub async fn collect(
        &self,
        org: OrganizationId,
        wave: WaveId,
        request: &CollectRequest,
    ) -> Result<()> {
        let payload = json!({ "collect": request, "wave": wave });
        let Some(tx) = self.begin_once(org, request.id, payload).await? else {
            return Ok(());
        };
        let mut work = Work::on_wave(tx, org, wave).await?;
        let quantity = Quantity::new(request.quantity)?;
        let item = Item::new(
            work.owner.id,
            request.material_id,
            request.hu.as_deref().unwrap_or_default(),
            request.batch.as_deref().unwrap_or_default(),
            request.expiry,
        )?;
        let (stock_id, _) = work.stock_line(request.from_location_id, &item).await?;
        let promised: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT r.id, r.quantity FROM reservation r
             JOIN order_line l ON l.organization_id = r.organization_id AND l.id = r.order_line_id
             JOIN outbound_order o ON o.organization_id = l.organization_id AND o.id = l.order_id
             WHERE o.wave_id = $1 AND r.stock_id = $2 AND r.picked_from_location_id IS NULL
             ORDER BY o.planned_date, o.id, l.line, r.id",
        )
        .bind(wave.0)
        .bind(stock_id)
        .fetch_all(&mut *work.tx)
        .await?;
        let available = promised.iter().map(|(_, quantity)| quantity).sum();
        if quantity.get() > available {
            return Err(DbError::Rule(Error::InsufficientStock {
                requested: quantity.get(),
                available,
            }));
        }
        // Decided once for all: a whole pallet goes as it is, whoever it is for.
        let (from, to) = (request.from_location_id, request.to_location_id);
        let together = Movement::new(item.clone(), quantity, Action::Move { from, to })?
            .onto(request.to_hu.as_deref().unwrap_or_default())?;
        let hu = work.arrive_on(&together).await?.unwrap_or_default();
        let mut left = quantity.get();
        for (reservation, reserved) in promised {
            let taken = left.min(reserved);
            if taken == 0 {
                break;
            }
            left -= taken;
            let reservation = ReservationId(reservation);
            let action = if work.owner.settings.process.distribution {
                Action::Collect {
                    from,
                    to,
                    reservation,
                }
            } else {
                Action::Pick {
                    from,
                    to,
                    reservation,
                }
            };
            let movement = Movement::new(item.clone(), Quantity::new(taken)?, action)?.onto(&hu)?;
            work.apply(MovementId::new(), &movement).await?;
        }
        work.commit().await
    }

    pub async fn distribute(
        &self,
        org: OrganizationId,
        wave: WaveId,
        request: &DistributeRequest,
    ) -> Result<()> {
        let payload = json!({ "distribute": request, "wave": wave });
        let Some(tx) = self.begin_once(org, request.id, payload).await? else {
            return Ok(());
        };
        let mut work = Work::on_wave(tx, org, wave).await?;
        let part = to_distribute(&mut work.tx, wave)
            .await?
            .into_iter()
            .find(|part| part.reservation_id == request.reservation_id.0)
            .ok_or(DbError::NotFound("collected goods"))?;
        let item = Item {
            stock_owner_id: work.owner.id,
            material_id: MaterialId(part.material_id),
            hu: part.hu,
            batch: part.batch,
            expiry: part.expiry,
        };
        let quantity = Quantity::new(request.quantity)?;
        let action = Action::Distribute {
            from: LocationId(part.location_id),
            to: request.to_location_id,
            reservation: request.reservation_id,
        };
        let movement = Movement::new(item, quantity, action)?
            .onto(request.to_hu.as_deref().unwrap_or_default())?;
        let stays = part.location_id == request.to_location_id.0
            && (movement.to_hu.is_none() || movement.to_hu == movement.item.hu);
        if stays {
            // Split where the goods lie, e.g. into baskets on the packing table:
            // the stock does not change, only whose it is.
            if quantity.get() > part.quantity {
                return Err(DbError::Rule(Error::NotPossible {
                    problem: "that is more than was collected for this order",
                }));
            }
            let stock = sqlx::query_scalar("SELECT stock_id FROM reservation WHERE id = $1")
                .bind(part.reservation_id)
                .fetch_one(&mut *work.tx)
                .await?;
            work.carry(
                request.reservation_id,
                quantity.get(),
                Some(stock),
                Becomes::Distributed,
            )
            .await?;
            return work.commit().await;
        }
        work.apply(MovementId::new(), &movement).await?;
        work.commit().await
    }

    /// Ends collecting. From now on each order goes on by itself: it is issued
    /// in full or in part, and what was not collected can still be picked.
    pub async fn close_wave(&self, org: OrganizationId, wave: WaveId) -> Result<()> {
        let tx = self.begin(org).await?;
        let mut work = Work::on_wave(tx, org, wave).await?;
        if !to_distribute(&mut work.tx, wave).await?.is_empty() {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "collected goods still have to be distributed",
            }));
        }
        sqlx::query("UPDATE wave SET status = 'closed' WHERE id = $1")
            .bind(wave.0)
            .execute(&mut *work.tx)
            .await?;
        work.commit().await
    }

    pub async fn wave(&self, org: OrganizationId, id: WaveId) -> Result<WaveView> {
        let mut tx = self.begin(org).await?;
        let head: Option<(Uuid, Uuid, i64, String)> = sqlx::query_as(
            "SELECT warehouse_id, stock_owner_id, number, status FROM wave WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let (warehouse, owner, number, status) = head.ok_or(DbError::NotFound("wave"))?;
        let orders = sqlx::query_as(
            "SELECT id, number, recipient, status FROM outbound_order
             WHERE wave_id = $1 ORDER BY planned_date, id",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        let to_collect = sqlx::query_as(
            "SELECT s.location_id, c.code AS location_code, s.material_id,
                    m.code AS material_code, s.hu, s.batch, s.expiry,
                    sum(r.quantity)::bigint AS quantity
             FROM outbound_order o
             JOIN order_line l ON l.organization_id = o.organization_id AND l.order_id = o.id
             JOIN reservation r ON r.organization_id = l.organization_id AND r.order_line_id = l.id
             JOIN stock s ON s.organization_id = r.organization_id AND s.id = r.stock_id
             JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
             JOIN material m ON m.organization_id = s.organization_id AND m.id = s.material_id
             WHERE o.wave_id = $1 AND r.picked_from_location_id IS NULL
             GROUP BY s.organization_id, s.id, c.code, m.code
             ORDER BY c.code, m.code, s.hu",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        Ok(WaveView {
            id,
            warehouse_id: WarehouseId(warehouse),
            stock_owner_id: StockOwnerId(owner),
            number,
            status,
            orders,
            to_collect,
            to_distribute: to_distribute(&mut tx, id).await?,
        })
    }
}

async fn to_distribute(tx: &mut sqlx::PgConnection, wave: WaveId) -> Result<Vec<ToDistribute>> {
    Ok(sqlx::query_as(
        "SELECT r.id AS reservation_id, o.id AS order_id, o.number AS order_number, o.recipient,
                s.location_id, c.code AS location_code, s.material_id, m.code AS material_code,
                s.hu, s.batch, s.expiry, r.quantity
         FROM outbound_order o
         JOIN order_line l ON l.organization_id = o.organization_id AND l.order_id = o.id
         JOIN reservation r ON r.organization_id = l.organization_id AND r.order_line_id = l.id
         JOIN stock s ON s.organization_id = r.organization_id AND s.id = r.stock_id
         JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
         JOIN material m ON m.organization_id = s.organization_id AND m.id = s.material_id
         WHERE o.wave_id = $1 AND NOT r.distributed
         ORDER BY o.planned_date, o.id, m.code, r.id",
    )
    .bind(wave.0)
    .fetch_all(tx)
    .await?)
}

impl Work {
    /// Work on a wave that is still open.
    async fn on_wave(
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        org: OrganizationId,
        wave: WaveId,
    ) -> Result<Self> {
        let (warehouse, owner): (Uuid, Uuid) =
            sqlx::query_as("SELECT warehouse_id, stock_owner_id FROM wave WHERE id = $1")
                .bind(wave.0)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(DbError::NotFound("wave"))?;
        let mut work = Self::start(tx, org, WarehouseId(warehouse), StockOwnerId(owner)).await?;
        let status: String = sqlx::query_scalar("SELECT status FROM wave WHERE id = $1")
            .bind(wave.0)
            .fetch_one(&mut *work.tx)
            .await?;
        if status == "closed" {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "this wave is already closed",
            }));
        }
        Ok(work)
    }
}
