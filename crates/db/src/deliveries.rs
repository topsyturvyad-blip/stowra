use std::collections::HashMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::Json;
use stowra_domain::{
    Action, Delivery, DeliveryId, DeliveryLine, DeliveryLineId, Error, Item, LocationId,
    LocationKind, MaterialId, Movement, MovementId, NewDeliveryLine, OrganizationId, Quantity,
    ReceivedOn, StockOwnerId, Unit, WarehouseId, in_pieces,
};
use uuid::Uuid;

use crate::{Db, DbError, Result, work::Work};

/// Goods an operator has in front of them.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceiveRequest {
    /// Chosen by the client, so that a repeated request counts once.
    pub id: Option<Uuid>,
    pub to_location_id: LocationId,
    /// Omitted: everything still expected, exactly as announced.
    pub lines: Option<Vec<ReceiveLine>>,
}

/// Batch and expiry left out are taken from the announced line.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceiveLine {
    /// Omitted for goods nobody announced; then `material` is needed.
    pub delivery_line_id: Option<DeliveryLineId>,
    pub material: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub hu: Option<String>,
    pub quantity: i64,
    #[serde(default)]
    pub serials: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct DeliveryView {
    pub id: DeliveryId,
    pub warehouse_id: WarehouseId,
    pub stock_owner_id: StockOwnerId,
    pub number: String,
    pub supplier: Option<String>,
    pub planned_date: Option<NaiveDate>,
    /// `open` or `closed`.
    pub status: String,
    pub lines: Vec<DeliveryLineView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct DeliveryLineView {
    pub id: Uuid,
    pub line: i32,
    pub material_id: Uuid,
    pub material_code: String,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub hu: Option<String>,
    pub announced: i64,
    pub received: i64,
    /// Received minus announced.
    pub difference: i64,
    pub serials: Vec<String>,
    /// Announced serial numbers that have not arrived.
    pub missing_serials: Vec<String>,
}

/// Goods still standing in a receiving zone. A pallet is listed with all its
/// lines, also those already put away, for as long as anything is left on it.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct PutawayRow {
    pub location_id: Uuid,
    #[serde(skip)]
    location_code: String,
    pub stock_owner_id: Uuid,
    pub hu: Option<String>,
    pub material_id: Uuid,
    pub material_code: String,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    /// Pieces not put away yet.
    pub left: i64,
}

const CLOSED: DbError = DbError::Rule(Error::NotPossible {
    problem: "this delivery is already closed",
});

impl Db {
    /// Saves an announced delivery and any materials not known yet. A number
    /// the owner already used is skipped, as with orders.
    pub async fn import_delivery(
        &self,
        org: OrganizationId,
        delivery: &Delivery,
    ) -> Result<(DeliveryId, bool)> {
        let tx = self.begin(org).await?;
        let (warehouse, owner) = (delivery.warehouse_id, delivery.stock_owner_id);
        let mut work = Work::start(tx, org, warehouse, owner).await?;
        if !work.owner.settings.process.advance_notice {
            return Err(DbError::Rule(Error::NotUsed { field: "delivery" }));
        }
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM delivery WHERE stock_owner_id = $1 AND number = $2")
                .bind(owner.0)
                .bind(&delivery.number)
                .fetch_optional(&mut *work.tx)
                .await?;
        if let Some(id) = existing {
            return Ok((DeliveryId(id), false));
        }
        sqlx::query(
            "INSERT INTO delivery (organization_id, id, warehouse_id, stock_owner_id, number,
                 supplier, planned_date)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(org.0)
        .bind(delivery.id.0)
        .bind(warehouse.0)
        .bind(owner.0)
        .bind(&delivery.number)
        .bind(&delivery.supplier)
        .bind(delivery.planned_date)
        .execute(&mut *work.tx)
        .await?;
        for (number, line) in (1..).zip(&delivery.lines) {
            let material = work.insert_delivery_line(delivery.id, number, line).await?;
            for serial in &line.serials {
                let new = sqlx::query(
                    "INSERT INTO serial (organization_id, stock_owner_id, serial, material_id,
                         delivery_line_id, hu)
                     VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
                )
                .bind(org.0)
                .bind(owner.0)
                .bind(serial)
                .bind(material.0)
                .bind(line.id.0)
                .bind(&line.hu)
                .execute(&mut *work.tx)
                .await?;
                if new.rows_affected() == 0 {
                    return Err(DbError::Rule(Error::SerialUsed {
                        serial: serial.clone(),
                    }));
                }
            }
        }
        work.commit().await?;
        Ok((delivery.id, true))
    }

    pub async fn receive(
        &self,
        org: OrganizationId,
        delivery: DeliveryId,
        request: &ReceiveRequest,
    ) -> Result<()> {
        let payload = json!({ "receive": request, "delivery": delivery });
        let Some(tx) = self.begin_once(org, request.id, payload).await? else {
            return Ok(());
        };
        let mut work = Work::on_delivery(tx, org, delivery).await?;
        let announced: Vec<DeliveryLineView> = delivery_lines(&mut work.tx, delivery).await?;
        let everything: Vec<ReceiveLine>;
        let lines = match &request.lines {
            Some(lines) => lines,
            None => {
                everything = announced
                    .iter()
                    .filter(|line| line.difference < 0)
                    .map(|line| ReceiveLine {
                        delivery_line_id: Some(DeliveryLineId(line.id)),
                        material: None,
                        batch: None,
                        expiry: None,
                        hu: None,
                        quantity: -line.difference,
                        serials: line.missing_serials.clone(),
                    })
                    .collect();
                &everything
            }
        };
        if lines.is_empty() {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "nothing left to receive",
            }));
        }
        // Announced pallet number -> the number the system gave it.
        let mut numbered: HashMap<String, String> = HashMap::new();
        for received in lines {
            let known = match received.delivery_line_id {
                Some(id) => Some(
                    announced
                        .iter()
                        .find(|line| line.id == id.0)
                        .ok_or(DbError::NotFound("delivery line"))?,
                ),
                None => None,
            };
            // Checked and tidied like an announced line.
            let goods = DeliveryLine::new(
                &work.owner,
                &NewDeliveryLine {
                    material: match (known, &received.material) {
                        (Some(line), None) => line.material_code.clone(),
                        (None, Some(material)) => material.clone(),
                        _ => {
                            return Err(DbError::Rule(Error::Required {
                                field: "either delivery_line_id or material",
                            }));
                        }
                    },
                    name: None,
                    batch: received
                        .batch
                        .clone()
                        .or(known.and_then(|k| k.batch.clone())),
                    expiry: received.expiry.or(known.and_then(|k| k.expiry)),
                    hu: received.hu.clone(),
                    quantity: Some(received.quantity),
                    unit: None,
                    serials: received.serials.clone(),
                },
            )?;
            if goods.serials.len() as i64 > goods.quantity {
                return Err(DbError::Rule(Error::SerialCount {
                    line: known.map_or(0, |line| line.line),
                    issued: goods.quantity,
                    serials: goods.serials.len() as i64,
                }));
            }
            let (line_id, material) = match known {
                Some(line) => (line.id, MaterialId(line.material_id)),
                None => {
                    let extra = DeliveryLine {
                        quantity: 0,
                        ..goods.clone()
                    };
                    let next = 1 + delivery_lines(&mut work.tx, delivery).await?.len() as i32;
                    let material = work.insert_delivery_line(delivery, next, &extra).await?;
                    (goods.id.0, material)
                }
            };
            let on_paper = known.and_then(|line| line.hu.as_deref());
            let hu = match work
                .owner
                .settings
                .received_on(on_paper, goods.hu.as_deref())?
            {
                ReceivedOn::Loose => None,
                ReceivedOn::Pallet(hu) => Some(hu),
                ReceivedOn::NewPallet => Some(match on_paper {
                    Some(on_paper) => match numbered.get(on_paper) {
                        Some(hu) => hu.clone(),
                        None => {
                            let hu = work
                                .number_for(delivery, on_paper, request.to_location_id)
                                .await?;
                            numbered.insert(on_paper.to_owned(), hu.clone());
                            hu
                        }
                    },
                    None => work.new_pallet_number().await?,
                }),
            };
            let item = Item {
                stock_owner_id: work.owner.id,
                material_id: material,
                hu: hu.clone(),
                batch: goods.batch,
                expiry: goods.expiry,
            };
            work.owner.settings.check_received(&item)?;
            let action = Action::Receipt {
                to: request.to_location_id,
            };
            let mut movement = Movement::new(item, Quantity::new(goods.quantity)?, action)?;
            movement.delivery_line_id = Some(DeliveryLineId(line_id));
            work.apply(MovementId::new(), &movement).await?;
            for serial in goods.serials {
                work.receive_serial(material, line_id, &serial, hu.as_deref())
                    .await?;
            }
        }
        work.commit().await
    }

    /// Nothing more is coming; what differs from the announcement stays
    /// visible in the delivery.
    pub async fn close_delivery(&self, org: OrganizationId, delivery: DeliveryId) -> Result<()> {
        let tx = self.begin(org).await?;
        let mut work = Work::on_delivery(tx, org, delivery).await?;
        sqlx::query("UPDATE delivery SET status = 'closed' WHERE id = $1")
            .bind(delivery.0)
            .execute(&mut *work.tx)
            .await?;
        // Serial numbers that never came may come with another delivery.
        sqlx::query(
            "DELETE FROM serial WHERE received_at IS NULL AND order_line_id IS NULL
               AND delivery_line_id IN (SELECT id FROM delivery_line WHERE delivery_id = $1)",
        )
        .bind(delivery.0)
        .execute(&mut *work.tx)
        .await?;
        work.commit().await
    }

    pub async fn delivery(&self, org: OrganizationId, id: DeliveryId) -> Result<DeliveryView> {
        type Head = (
            Uuid,
            Uuid,
            String,
            Option<String>,
            Option<NaiveDate>,
            String,
        );
        let mut tx = self.begin(org).await?;
        let head: Option<Head> = sqlx::query_as(
            "SELECT warehouse_id, stock_owner_id, number, supplier, planned_date, status
             FROM delivery WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let (warehouse, owner, number, supplier, planned_date, status) =
            head.ok_or(DbError::NotFound("delivery"))?;
        Ok(DeliveryView {
            id,
            warehouse_id: WarehouseId(warehouse),
            stock_owner_id: StockOwnerId(owner),
            number,
            supplier,
            planned_date,
            status,
            lines: delivery_lines(&mut tx, id).await?,
        })
    }

    /// What still has to be put away, pallet by pallet.
    pub async fn putaway(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
    ) -> Result<Vec<PutawayRow>> {
        let settings = self.warehouse(org, warehouse).await?.settings;
        let mut tx = self.begin(org).await?;
        let mut rows: Vec<PutawayRow> = sqlx::query_as(
            "SELECT s.location_id, c.code AS location_code, s.stock_owner_id, s.hu,
                    s.material_id, m.code AS material_code, s.batch, s.expiry, s.quantity AS left
             FROM stock s
             JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
             JOIN material m ON m.organization_id = s.organization_id AND m.id = s.material_id
             WHERE s.warehouse_id = $1 AND (s.quantity > 0 OR EXISTS (
                 SELECT FROM stock o WHERE o.organization_id = s.organization_id
                    AND o.stock_owner_id = s.stock_owner_id AND o.hu = s.hu
                    AND o.location_id = s.location_id AND o.quantity > 0))
             ORDER BY c.code, s.stock_owner_id, s.hu, m.code, s.expiry, s.batch",
        )
        .bind(warehouse.0)
        .fetch_all(&mut *tx)
        .await?;
        rows.retain(|row| {
            settings
                .resolve(&row.location_code)
                .is_ok_and(|place| place.kind == LocationKind::Receiving)
        });
        Ok(rows)
    }
}

async fn delivery_lines(
    tx: &mut sqlx::PgConnection,
    delivery: DeliveryId,
) -> Result<Vec<DeliveryLineView>> {
    Ok(sqlx::query_as(
        "SELECT l.id, l.line, l.material_id, m.code AS material_code, l.batch, l.expiry, l.hu,
                l.quantity AS announced, r.received, r.received - l.quantity AS difference,
                ARRAY(SELECT s.serial FROM serial s WHERE s.delivery_line_id = l.id
                      AND s.received_at IS NOT NULL ORDER BY s.serial) AS serials,
                ARRAY(SELECT s.serial FROM serial s WHERE s.delivery_line_id = l.id
                      AND s.received_at IS NULL ORDER BY s.serial) AS missing_serials
         FROM delivery_line l
         JOIN material m ON m.organization_id = l.organization_id AND m.id = l.material_id
         CROSS JOIN LATERAL (SELECT coalesce(sum(v.quantity), 0)::bigint AS received
                             FROM movement v WHERE v.delivery_line_id = l.id) r
         WHERE l.delivery_id = $1 ORDER BY l.line",
    )
    .bind(delivery.0)
    .fetch_all(tx)
    .await?)
}

impl Work {
    /// Work on a delivery that is still open.
    async fn on_delivery(
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        org: OrganizationId,
        delivery: DeliveryId,
    ) -> Result<Self> {
        let (warehouse, owner): (Uuid, Uuid) =
            sqlx::query_as("SELECT warehouse_id, stock_owner_id FROM delivery WHERE id = $1")
                .bind(delivery.0)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(DbError::NotFound("delivery"))?;
        let mut work = Self::start(tx, org, WarehouseId(warehouse), StockOwnerId(owner)).await?;
        let status: String = sqlx::query_scalar("SELECT status FROM delivery WHERE id = $1")
            .bind(delivery.0)
            .fetch_one(&mut *work.tx)
            .await?;
        if status == "closed" {
            return Err(CLOSED);
        }
        Ok(work)
    }

    async fn insert_delivery_line(
        &mut self,
        delivery: DeliveryId,
        number: i32,
        line: &DeliveryLine,
    ) -> Result<MaterialId> {
        let material = self
            .material_or_new(&line.material_code, &line.material_name)
            .await?;
        let Json(units): Json<Vec<Unit>> =
            sqlx::query_scalar("SELECT units FROM material WHERE id = $1")
                .bind(material.0)
                .fetch_one(&mut *self.tx)
                .await?;
        let quantity = match &line.unit {
            Some(unit) => in_pieces(line.quantity, Some(unit), &units)?,
            None => line.quantity,
        };
        if quantity > 0 && line.serials.len() as i64 > quantity {
            return Err(DbError::Rule(Error::SerialCount {
                line: number,
                issued: quantity,
                serials: line.serials.len() as i64,
            }));
        }
        sqlx::query(
            "INSERT INTO delivery_line (organization_id, id, delivery_id, line, material_id,
                 batch, expiry, hu, quantity)
             VALUES ($1, $2, $3, $9, $4, $5, $6, $7, $8)",
        )
        .bind(self.org.0)
        .bind(line.id.0)
        .bind(delivery.0)
        .bind(material.0)
        .bind(&line.batch)
        .bind(line.expiry)
        .bind(&line.hu)
        .bind(quantity)
        .bind(number)
        .execute(&mut *self.tx)
        .await?;
        Ok(material)
    }

    /// The owner's material with this (normalized) code, created if unknown.
    pub async fn material_or_new(&mut self, code: &str, name: &str) -> Result<MaterialId> {
        sqlx::query(
            "INSERT INTO material (organization_id, stock_owner_id, id, code, name)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(self.org.0)
        .bind(self.owner.id.0)
        .bind(MaterialId::new().0)
        .bind(code)
        .bind(name)
        .execute(&mut *self.tx)
        .await?;
        let id =
            sqlx::query_scalar("SELECT id FROM material WHERE stock_owner_id = $1 AND code = $2")
                .bind(self.owner.id.0)
                .bind(code)
                .fetch_one(&mut *self.tx)
                .await?;
        Ok(MaterialId(id))
    }

    /// The number the system gave an announced pallet when the first part of it
    /// was received, if that still stands here; otherwise a new one.
    async fn number_for(
        &mut self,
        delivery: DeliveryId,
        on_paper: &str,
        at: LocationId,
    ) -> Result<String> {
        let known: Option<String> = sqlx::query_scalar(
            "SELECT s.hu FROM movement v
             JOIN delivery_line l ON l.organization_id = v.organization_id
                                 AND l.id = v.delivery_line_id
             JOIN stock s ON s.organization_id = v.organization_id
                         AND s.stock_owner_id = v.stock_owner_id AND s.hu = v.to_hu
             WHERE l.delivery_id = $1 AND l.hu = $2 AND s.location_id = $3 AND s.quantity > 0
             LIMIT 1",
        )
        .bind(delivery.0)
        .bind(on_paper)
        .bind(at.0)
        .fetch_optional(&mut *self.tx)
        .await?;
        match known {
            Some(hu) => Ok(hu),
            None => self.new_pallet_number().await,
        }
    }

    async fn receive_serial(
        &mut self,
        material: MaterialId,
        line: Uuid,
        serial: &str,
        hu: Option<&str>,
    ) -> Result<()> {
        let received = sqlx::query(
            "INSERT INTO serial (organization_id, stock_owner_id, serial, material_id,
                 delivery_line_id, hu, received_at)
             VALUES ($1, $2, $3, $4, $5, $6, now())
             ON CONFLICT (organization_id, stock_owner_id, serial)
             DO UPDATE SET received_at = now(), hu = excluded.hu
             WHERE serial.received_at IS NULL AND serial.delivery_line_id = excluded.delivery_line_id",
        )
        .bind(self.org.0)
        .bind(self.owner.id.0)
        .bind(serial)
        .bind(material.0)
        .bind(line)
        .bind(hu)
        .execute(&mut *self.tx)
        .await?;
        if received.rows_affected() == 0 {
            return Err(DbError::Rule(Error::SerialUsed {
                serial: serial.to_owned(),
            }));
        }
        Ok(())
    }
}
