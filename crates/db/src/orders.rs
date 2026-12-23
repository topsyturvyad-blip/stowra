use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};
use stowra_domain::{
    Action, Candidate, Error, Item, LocationId, LocationKind, MaterialId, Movement, MovementId,
    Order, OrderId, OrderLineId, OrderStatus, OrganizationId, Packs, PalletUse, PickingMode,
    Quantity, ReservationId, ReserveAt, Role, Shortage, Step, StockOwnerId, Unit, WarehouseId,
    clean_note, clean_serial, in_pieces,
};
use uuid::Uuid;

use crate::{
    Db, DbError, Result, load_stock_owner,
    work::{Becomes, Work},
};

/// An operator confirms taking goods for a reservation.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PickRequest {
    /// Chosen by the client, so that a repeated request counts once.
    pub id: Option<Uuid>,
    pub reservation_id: ReservationId,
    pub quantity: i64,
    /// Where the picked goods are put down, e.g. the shipping zone.
    pub to_location_id: LocationId,
    pub to_hu: Option<String>,
    /// Set when the operator took other goods than the reserved ones.
    pub from: Option<PickFrom>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PickFrom {
    pub location_id: LocationId,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
}

/// "Not here": the reserved goods are not where they should be.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotHereRequest {
    pub id: Option<Uuid>,
    pub reservation_id: ReservationId,
}

/// Lost goods turned up: some are picked now, some stay where they were found.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FoundRequest {
    pub id: Option<Uuid>,
    /// A reservation on the lost-stock location.
    pub reservation_id: ReservationId,
    pub found_at_location_id: LocationId,
    /// Pieces taken for the order.
    pub quantity: i64,
    /// Pieces left where they were found.
    pub stays: i64,
    pub to_location_id: LocationId,
    pub to_hu: Option<String>,
}

/// Scanning the same serial again for the same line changes nothing.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanRequest {
    pub order_line_id: OrderLineId,
    pub scanned_by: Role,
    pub serials: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct IssueRequest {
    pub id: Option<Uuid>,
    /// Omitted: everything that is picked. A line left out is not issued.
    pub lines: Option<Vec<IssueLine>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueLine {
    pub order_line_id: OrderLineId,
    pub quantity: i64,
}

/// An order with its progress.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct OrderView {
    pub id: OrderId,
    pub warehouse_id: WarehouseId,
    pub stock_owner_id: StockOwnerId,
    pub number: String,
    pub recipient: String,
    pub planned_date: NaiveDate,
    pub status: OrderStatus,
    /// Steps between picking and issue that are done.
    pub steps: Vec<StepView>,
    /// The step to do next; none when the goods may be issued.
    pub next_step: Option<Step>,
    pub lines: Vec<LineView>,
    /// What to take from where, and what is already picked.
    pub reservations: Vec<ReservationView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct LineView {
    pub id: Uuid,
    pub line: i32,
    pub material_id: Uuid,
    pub material_code: String,
    pub batch: Option<String>,
    pub quantity: i64,
    pub issued: i64,
    pub serials: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct ReservationView {
    pub id: Uuid,
    pub order_line_id: Uuid,
    pub location_id: Uuid,
    pub location_code: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
    /// The same quantity in the material's units, for owners that use packs.
    #[sqlx(skip)]
    pub packs: Vec<Packs>,
    pub picked: bool,
    #[serde(skip)]
    #[sqlx(json)]
    units: Vec<Unit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct StepView {
    pub step: String,
    pub note: Option<String>,
    pub done_at: DateTime<Utc>,
}

/// A step between picking and issue is done.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepRequest {
    pub step: Step,
    /// E.g. the courier's tracking number or the number in the other system.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OrderFilter {
    /// `new`, `reserved`, `issued` or `cancelled`.
    pub status: Option<String>,
    pub stock_owner_id: Option<StockOwnerId>,
    /// The last order of the previous page.
    pub before: Option<OrderId>,
    /// 100 if omitted, 1000 at most.
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct OrderSummary {
    pub id: Uuid,
    pub stock_owner_id: Uuid,
    pub number: String,
    pub recipient: String,
    pub planned_date: NaiveDate,
    pub status: String,
    pub wave_id: Option<Uuid>,
    pub pieces: i64,
}

/// A reservation together with the goods it points at.
#[derive(sqlx::FromRow)]
struct Task {
    id: Uuid,
    quantity: i64,
    order_line_id: Uuid,
    wanted_batch: Option<String>,
    stock_id: Uuid,
    location_id: Uuid,
    material_id: Uuid,
    hu: Option<String>,
    batch: Option<String>,
    expiry: Option<NaiveDate>,
    picked_from_location_id: Option<Uuid>,
    picked_from_hu: Option<String>,
}

impl Task {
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

/// What an order line still needs.
#[derive(sqlx::FromRow)]
struct Need {
    id: Uuid,
    line: i32,
    material_id: Uuid,
    material_code: String,
    batch: Option<String>,
    quantity: i64,
}

impl Db {
    /// Saves an order, and reserves its goods when the owner's settings say so;
    /// if they are too few, nothing is saved. An order number the owner already
    /// used is skipped: the answer is the existing order and `false`.
    pub async fn import_order(
        &self,
        org: OrganizationId,
        order: &Order,
    ) -> Result<(OrderId, bool)> {
        let tx = self.begin(org).await?;
        let mut work = Work::start(tx, org, order.warehouse_id, order.stock_owner_id).await?;
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM outbound_order WHERE stock_owner_id = $1 AND number = $2",
        )
        .bind(order.stock_owner_id.0)
        .bind(&order.number)
        .fetch_optional(&mut *work.tx)
        .await?;
        if let Some(id) = existing {
            return Ok((OrderId(id), false));
        }
        sqlx::query(
            "INSERT INTO outbound_order (organization_id, id, warehouse_id, stock_owner_id,
                 number, recipient, planned_date)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(org.0)
        .bind(order.id.0)
        .bind(order.warehouse_id.0)
        .bind(order.stock_owner_id.0)
        .bind(&order.number)
        .bind(&order.recipient)
        .bind(order.planned_date)
        .execute(&mut *work.tx)
        .await?;
        for (number, line) in (1..).zip(&order.lines) {
            let material: Option<(Uuid, Json<Vec<Unit>>)> = sqlx::query_as(
                "SELECT id, units FROM material WHERE stock_owner_id = $1 AND code = $2",
            )
            .bind(order.stock_owner_id.0)
            .bind(&line.material_code)
            .fetch_optional(&mut *work.tx)
            .await?;
            let (material, Json(units)) = material.ok_or_else(|| {
                DbError::Rule(Error::UnknownMaterial {
                    line: number,
                    material: line.material_code.clone(),
                })
            })?;
            sqlx::query(
                "INSERT INTO order_line
                     (organization_id, id, order_id, line, material_id, batch, quantity)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(org.0)
            .bind(line.id.0)
            .bind(order.id.0)
            .bind(number)
            .bind(material)
            .bind(&line.batch)
            .bind(in_pieces(
                line.quantity.get(),
                line.unit.as_deref(),
                &units,
            )?)
            .execute(&mut *work.tx)
            .await?;
        }
        if work.owner.settings.reserve_at == ReserveAt::OrderImport {
            work.reserve_order(order.id).await?;
        }
        work.commit().await?;
        Ok((order.id, true))
    }

    /// Reserves the goods of an order that was imported without reserving.
    pub async fn release_order(&self, org: OrganizationId, order: OrderId) -> Result<()> {
        let tx = self.begin(org).await?;
        let (mut work, status) = Work::on_order(tx, org, order).await?;
        match status {
            OrderStatus::New => work.reserve_order(order).await?,
            OrderStatus::Reserved => return Ok(()),
            OrderStatus::Issued | OrderStatus::Cancelled => return Err(FINISHED),
        }
        work.commit().await
    }

    pub async fn pick(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: &PickRequest,
    ) -> Result<()> {
        let payload = json!({ "pick": request, "order": order });
        let Some((mut work, _)) = self.order_work(org, order, request.id, payload).await? else {
            return Ok(());
        };
        let quantity = Quantity::new(request.quantity)?;
        work.check_may_pick(order).await?;
        let task = work.open_task(order, request.reservation_id).await?;
        let mut item = task.item(work.owner.id);
        let mut from = LocationId(task.location_id);
        let mut reservation = request.reservation_id;

        if let Some(other) = &request.from {
            item = Item::new(
                work.owner.id,
                item.material_id,
                other.hu.as_deref().unwrap_or_default(),
                other.batch.as_deref().unwrap_or_default(),
                other.expiry,
            )?;
            from = other.location_id;
            work.owner.settings.check_suits(
                task.wanted_batch.as_deref(),
                item.batch.as_deref(),
                item.expiry,
                work.today(),
            )?;
            let (stock_id, line) = work.stock_line(from, &item).await?;
            if stock_id != Some(task.stock_id) {
                line.check_reserve(quantity)?;
                if quantity.get() > task.quantity {
                    return Err(DbError::Rule(Error::InsufficientStock {
                        requested: quantity.get(),
                        available: task.quantity,
                    }));
                }
                // The promise moves to the goods in the operator's hands.
                let moved = work
                    .carry(reservation, quantity.get(), stock_id, Becomes::Same)
                    .await?;
                reservation = moved.unwrap_or(reservation);
            }
        }
        let action = Action::Pick {
            from,
            to: request.to_location_id,
            reservation,
        };
        let movement = Movement::new(item, quantity, action)?
            .onto(request.to_hu.as_deref().unwrap_or_default())?;
        work.apply(MovementId::new(), &movement).await?;
        work.commit().await
    }

    /// The operator found nothing: all the system believes to be left there
    /// goes to the lost-stock location, and every reservation on it, of this
    /// order or another, looks for goods elsewhere. One that finds none stays
    /// with the lost goods.
    pub async fn not_here(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: &NotHereRequest,
    ) -> Result<()> {
        let payload = json!({ "not_here": request, "order": order });
        let Some((mut work, _)) = self.order_work(org, order, request.id, payload).await? else {
            return Ok(());
        };
        let task = work.open_task(order, request.reservation_id).await?;
        let (from, to) = (LocationId(task.location_id), work.lost_location().await?);
        if from == to {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "these goods are already lost; find them or correct the stock",
            }));
        }
        let item = task.item(work.owner.id);
        let (_, line) = work.stock_line(from, &item).await?;
        // Goods already picked for an order are in somebody's hands, not lost.
        let picked: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(p.quantity), 0)::bigint FROM reservation r
             JOIN reservation p ON p.organization_id = r.organization_id
                               AND p.stock_id = r.stock_id
             WHERE r.id = $1 AND p.picked_from_location_id IS NOT NULL",
        )
        .bind(request.reservation_id.0)
        .fetch_one(&mut *work.tx)
        .await?;
        let missing = Quantity::new(line.on_hand - picked)?;
        let movement = Movement::new(item, missing, Action::Move { from, to })?;
        let moved = work.apply(MovementId::new(), &movement).await?;
        for reservation in moved.carried {
            work.reserve_elsewhere(reservation).await?;
        }
        work.commit().await
    }

    /// Picks lost goods from where they were found and books what stays there.
    /// Together that can be no more than is lost.
    pub async fn found(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: &FoundRequest,
    ) -> Result<()> {
        let payload = json!({ "found": request, "order": order });
        let Some((mut work, _)) = self.order_work(org, order, request.id, payload).await? else {
            return Ok(());
        };
        work.check_may_pick(order).await?;
        let task = work.open_task(order, request.reservation_id).await?;
        let lost = work.lost_location().await?;
        if task.location_id != lost.0 {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "these goods are not lost",
            }));
        }
        work.place(request.found_at_location_id).await?;
        let picked = Quantity::new(request.quantity)?;
        let item = task.item(work.owner.id);
        let (_, line) = work.stock_line(lost, &item).await?;
        if request.stays < 0 {
            return Err(DbError::Rule(Error::InvalidQuantity));
        }
        let found = picked.get().saturating_add(request.stays);
        if found > line.on_hand {
            return Err(DbError::Rule(Error::InsufficientStock {
                requested: found,
                available: line.on_hand,
            }));
        }
        let action = Action::Pick {
            from: lost,
            to: request.to_location_id,
            reservation: request.reservation_id,
        };
        let movement = Movement::new(item.clone(), picked, action)?
            .onto(request.to_hu.as_deref().unwrap_or_default())?;
        let moved = work.apply(MovementId::new(), &movement).await?;
        let found_at = request.found_at_location_id;
        for reservation in moved.carried {
            // If not issued, the goods return there and not to the lost ones.
            sqlx::query("UPDATE reservation SET picked_from_location_id = $2 WHERE id = $1")
                .bind(reservation.0)
                .bind(found_at.0)
                .execute(&mut *work.tx)
                .await?;
        }
        if request.stays > 0 {
            let action = Action::Move {
                from: lost,
                to: found_at,
            };
            let movement = Movement::new(item, Quantity::new(request.stays)?, action)?;
            work.apply(MovementId::new(), &movement).await?;
        }
        work.commit().await
    }

    pub async fn scan_serials(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: &ScanRequest,
    ) -> Result<()> {
        let tx = self.begin(org).await?;
        let (mut work, status) = Work::on_order(tx, org, order).await?;
        work.owner.settings.check_scanner(request.scanned_by)?;
        if status.is_final() {
            return Err(FINISHED);
        }
        let (line, ordered, material): (i32, i64, Uuid) = sqlx::query_as(
            "SELECT line, quantity, material_id FROM order_line WHERE id = $1 AND order_id = $2",
        )
        .bind(request.order_line_id.0)
        .bind(order.0)
        .fetch_optional(&mut *work.tx)
        .await?
        .ok_or(DbError::NotFound("order line"))?;
        for serial in &request.serials {
            let serial = clean_serial(serial)?;
            let taken = sqlx::query(
                "INSERT INTO serial (organization_id, stock_owner_id, serial, material_id,
                     order_line_id, scanned_by)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (organization_id, stock_owner_id, serial)
                 DO UPDATE SET order_line_id = excluded.order_line_id,
                               scanned_by = excluded.scanned_by
                 WHERE serial.order_line_id IS NULL
                   AND serial.material_id = excluded.material_id",
            )
            .bind(org.0)
            .bind(work.owner.id.0)
            .bind(&serial)
            .bind(material)
            .bind(request.order_line_id.0)
            .bind(match request.scanned_by {
                Role::Operator => "operator",
                Role::Admin => "admin",
            })
            .execute(&mut *work.tx)
            .await?;
            if taken.rows_affected() == 1 {
                continue;
            }
            let used_by: Option<Uuid> = sqlx::query_scalar(
                "SELECT order_line_id FROM serial WHERE stock_owner_id = $1 AND serial = $2",
            )
            .bind(work.owner.id.0)
            .bind(&serial)
            .fetch_one(&mut *work.tx)
            .await?;
            match used_by {
                Some(line) if line == request.order_line_id.0 => {}
                Some(_) => return Err(DbError::Rule(Error::SerialUsed { serial })),
                None => {
                    return Err(DbError::Rule(Error::NotPossible {
                        problem: "this serial number belongs to another material",
                    }));
                }
            }
        }
        let serials: i64 =
            sqlx::query_scalar("SELECT count(*) FROM serial WHERE order_line_id = $1")
                .bind(request.order_line_id.0)
                .fetch_one(&mut *work.tx)
                .await?;
        if serials > ordered {
            return Err(DbError::Rule(Error::SerialCount {
                line,
                issued: ordered,
                serials,
            }));
        }
        work.commit().await
    }

    /// Takes back a serial scanned by mistake.
    pub async fn remove_serial(
        &self,
        org: OrganizationId,
        order: OrderId,
        serial: &str,
    ) -> Result<()> {
        let tx = self.begin(org).await?;
        let (mut work, status) = Work::on_order(tx, org, order).await?;
        if status.is_final() {
            return Err(FINISHED);
        }
        let removed = work
            .free_serials(order, Some(clean_serial(serial)?))
            .await?;
        if removed == 0 {
            return Err(DbError::NotFound("serial number"));
        }
        work.commit().await
    }

    /// The picked goods leave the warehouse and the order is closed. Picked
    /// goods that are not issued return to where they were taken from, and what
    /// was never picked is free again.
    pub async fn issue_order(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: &IssueRequest,
    ) -> Result<()> {
        let payload = json!({ "issue": request, "order": order });
        let Some((mut work, status)) = self.order_work(org, order, request.id, payload).await?
        else {
            return Ok(());
        };
        if status.is_final() {
            return Err(FINISHED);
        }
        work.check_no_open_wave(order).await?;
        let done = work.steps_done(order).await?;
        if let Some(step) = work.owner.settings.next_step(&done) {
            return Err(DbError::Rule(Error::StepMissing { step }));
        }
        let lines: Vec<(Uuid, i32, i64, i64, i64)> = sqlx::query_as(
            "SELECT id, line, quantity,
                    (SELECT coalesce(sum(r.quantity), 0)::bigint FROM reservation r
                     WHERE r.order_line_id = l.id AND r.picked_from_location_id IS NOT NULL),
                    (SELECT count(*) FROM serial s WHERE s.order_line_id = l.id)
             FROM order_line l WHERE order_id = $1 ORDER BY line",
        )
        .bind(order.0)
        .fetch_all(&mut *work.tx)
        .await?;

        let mut asked = HashMap::new();
        for line in request.lines.iter().flatten() {
            if !lines.iter().any(|(id, ..)| *id == line.order_line_id.0) {
                return Err(DbError::NotFound("order line"));
            }
            if line.quantity < 0 || asked.insert(line.order_line_id.0, line.quantity).is_some() {
                return Err(DbError::Rule(Error::InvalidQuantity));
            }
        }
        let mut left_to_issue = HashMap::new();
        for (id, line, ordered, picked, serials) in lines {
            let issued = match request.lines {
                Some(_) => asked.get(&id).copied().unwrap_or(0),
                None => picked,
            };
            if issued > picked {
                return Err(DbError::Rule(Error::InsufficientStock {
                    requested: issued,
                    available: picked,
                }));
            }
            work.owner
                .settings
                .check_issue(line, ordered, issued, serials)?;
            left_to_issue.insert(id, issued);
        }
        if left_to_issue.values().all(|quantity| *quantity == 0) {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "nothing to issue",
            }));
        }

        for task in tasks(&mut work.tx, order).await? {
            let reservation = ReservationId(task.id);
            let left = left_to_issue.entry(task.order_line_id).or_default();
            let issued = match task.picked_from_location_id {
                Some(_) => task.quantity.min(*left),
                None => 0,
            };
            *left -= issued;
            if issued > 0 {
                let from = LocationId(task.location_id);
                let action = Action::Issue { from, reservation };
                let item = task.item(work.owner.id);
                let movement = Movement::new(item, Quantity::new(issued)?, action)?;
                work.apply(MovementId::new(), &movement).await?;
            }
            if issued < task.quantity {
                work.release(&task, task.quantity - issued).await?;
            }
        }
        work.set_status(order, "issued").await?;
        work.commit().await
    }

    /// Notes that a step between picking and issue is done. Doing it again
    /// changes nothing.
    pub async fn do_step(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: &StepRequest,
    ) -> Result<()> {
        let tx = self.begin(org).await?;
        let (mut work, status) = Work::on_order(tx, org, order).await?;
        let done = work.steps_done(order).await?;
        if done.contains(&request.step) {
            return Ok(());
        }
        if status.is_final() {
            return Err(FINISHED);
        }
        work.check_no_open_wave(order).await?;
        work.owner.settings.check_step(request.step, &done)?;
        let tasks = tasks(&mut work.tx, order).await?;
        if !tasks.iter().any(|t| t.picked_from_location_id.is_some()) {
            return Err(NOT_PICKED);
        }
        sqlx::query(
            "INSERT INTO order_step (organization_id, order_id, step, note)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(org.0)
        .bind(order.0)
        .bind(request.step.name())
        .bind(clean_note(request.note.as_deref())?)
        .execute(&mut *work.tx)
        .await?;
        work.commit().await
    }

    /// Takes back a step and those done after it, e.g. to pick something more.
    pub async fn undo_step(&self, org: OrganizationId, order: OrderId, step: Step) -> Result<()> {
        let tx = self.begin(org).await?;
        let (mut work, status) = Work::on_order(tx, org, order).await?;
        if status.is_final() {
            return Err(FINISHED);
        }
        let from_here = Step::ALL.into_iter().filter(|other| *other >= step);
        let names: Vec<&str> = from_here.map(Step::name).collect();
        sqlx::query("DELETE FROM order_step WHERE order_id = $1 AND step = ANY ($2)")
            .bind(order.0)
            .bind(names)
            .execute(&mut *work.tx)
            .await?;
        work.commit().await
    }

    /// Nothing of the order leaves: picked goods go back, reserved ones are
    /// free, scanned serials can be sold again. Its number stays used.
    pub async fn cancel_order(&self, org: OrganizationId, order: OrderId) -> Result<()> {
        let tx = self.begin(org).await?;
        let (mut work, status) = Work::on_order(tx, org, order).await?;
        if status == OrderStatus::Cancelled {
            return Ok(());
        }
        if status == OrderStatus::Issued {
            return Err(FINISHED);
        }
        for task in tasks(&mut work.tx, order).await? {
            work.release(&task, task.quantity).await?;
        }
        work.free_serials(order, None).await?;
        sqlx::query("UPDATE outbound_order SET wave_id = NULL WHERE id = $1")
            .bind(order.0)
            .execute(&mut *work.tx)
            .await?;
        work.set_status(order, "cancelled").await?;
        work.commit().await
    }

    /// Orders of a warehouse, the latest imported first.
    pub async fn orders(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        filter: &OrderFilter,
    ) -> Result<Vec<OrderSummary>> {
        let mut tx = self.begin(org).await?;
        Ok(sqlx::query_as(
            "SELECT o.id, o.stock_owner_id, o.number, o.recipient, o.planned_date, o.status,
                    o.wave_id,
                    (SELECT coalesce(sum(l.quantity), 0)::bigint FROM order_line l
                     WHERE l.organization_id = o.organization_id AND l.order_id = o.id) AS pieces
             FROM outbound_order o
             WHERE o.warehouse_id = $1
               AND ($2::text IS NULL OR o.status = $2)
               AND ($3::uuid IS NULL OR o.stock_owner_id = $3)
               AND ($4::uuid IS NULL OR o.id < $4)
             ORDER BY o.id DESC LIMIT $5",
        )
        .bind(warehouse.0)
        .bind(&filter.status)
        .bind(filter.stock_owner_id.map(|id| id.0))
        .bind(filter.before.map(|id| id.0))
        .bind(filter.limit.unwrap_or(100).clamp(1, 1000))
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn order(&self, org: OrganizationId, id: OrderId) -> Result<OrderView> {
        let mut tx = self.begin(org).await?;
        let head: Option<(Uuid, Uuid, String, String, NaiveDate, String)> = sqlx::query_as(
            "SELECT warehouse_id, stock_owner_id, number, recipient, planned_date, status
             FROM outbound_order WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let (warehouse, owner, number, recipient, planned_date, status) =
            head.ok_or(DbError::NotFound("order"))?;
        let lines = sqlx::query_as(
            "SELECT l.id, l.line, l.material_id, m.code AS material_code, l.batch, l.quantity,
                    (SELECT coalesce(sum(v.quantity), 0)::bigint FROM movement v
                     WHERE v.order_line_id = l.id AND v.kind = 'issue') AS issued,
                    ARRAY(SELECT s.serial FROM serial s
                          WHERE s.order_line_id = l.id ORDER BY s.serial) AS serials
             FROM order_line l
             JOIN material m ON m.organization_id = l.organization_id AND m.id = l.material_id
             WHERE l.order_id = $1 ORDER BY l.line",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        let mut reservations: Vec<ReservationView> = sqlx::query_as(
            "SELECT r.id, r.order_line_id, s.location_id, c.code AS location_code, s.hu, s.batch,
                    s.expiry, r.quantity, r.picked_from_location_id IS NOT NULL AS picked, m.units
             FROM reservation r
             JOIN order_line l ON l.organization_id = r.organization_id AND l.id = r.order_line_id
             JOIN stock s ON s.organization_id = r.organization_id AND s.id = r.stock_id
             JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
             JOIN material m ON m.organization_id = s.organization_id AND m.id = s.material_id
             WHERE l.order_id = $1
             ORDER BY picked, c.code, l.line, s.hu, r.id",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        let settings = load_stock_owner(&mut tx, org, StockOwnerId(owner))
            .await?
            .settings;
        for row in &mut reservations {
            row.packs = settings.in_packs(row.quantity, &row.units);
        }
        let steps: Vec<StepView> = sqlx::query_as(
            "SELECT step, note, done_at FROM order_step WHERE order_id = $1 ORDER BY done_at",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        let done: Vec<Step> = steps.iter().filter_map(|s| Step::parse(&s.step)).collect();
        let status = parse_status(&status);
        Ok(OrderView {
            id,
            warehouse_id: WarehouseId(warehouse),
            stock_owner_id: StockOwnerId(owner),
            number,
            recipient,
            planned_date,
            status,
            next_step: settings.next_step(&done).filter(|_| !status.is_final()),
            steps,
            lines,
            reservations,
        })
    }

    async fn order_work(
        &self,
        org: OrganizationId,
        order: OrderId,
        request: Option<Uuid>,
        payload: Value,
    ) -> Result<Option<(Work, OrderStatus)>> {
        match self.begin_once(org, request, payload).await? {
            Some(tx) => Ok(Some(Work::on_order(tx, org, order).await?)),
            None => Ok(None),
        }
    }
}

const FINISHED: DbError = DbError::Rule(Error::NotPossible {
    problem: "this order is already issued or cancelled",
});

pub(crate) const NOT_PICKED: DbError = DbError::Rule(Error::NotPossible {
    problem: "nothing of this order is picked yet",
});

pub(crate) fn parse_status(status: &str) -> OrderStatus {
    match status {
        "new" => OrderStatus::New,
        "reserved" => OrderStatus::Reserved,
        "issued" => OrderStatus::Issued,
        _ => OrderStatus::Cancelled,
    }
}

/// An order's reservations, the oldest first.
async fn tasks(tx: &mut PgConnection, order: OrderId) -> Result<Vec<Task>> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.quantity, r.order_line_id, l.batch AS wanted_batch, r.stock_id,
                s.location_id, s.material_id, s.hu, s.batch, s.expiry,
                r.picked_from_location_id, r.picked_from_hu
         FROM reservation r
         JOIN order_line l ON l.organization_id = r.organization_id AND l.id = r.order_line_id
         JOIN stock s ON s.organization_id = r.organization_id AND s.id = r.stock_id
         WHERE l.order_id = $1 ORDER BY r.created_at, r.id",
    )
    .bind(order.0)
    .fetch_all(tx)
    .await?)
}

impl Work {
    async fn on_order(
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        org: OrganizationId,
        order: OrderId,
    ) -> Result<(Self, OrderStatus)> {
        let (warehouse, owner): (Uuid, Uuid) =
            sqlx::query_as("SELECT warehouse_id, stock_owner_id FROM outbound_order WHERE id = $1")
                .bind(order.0)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(DbError::NotFound("order"))?;
        let mut work = Self::start(tx, org, WarehouseId(warehouse), StockOwnerId(owner)).await?;
        // Read only now, under the lock.
        let status: String = sqlx::query_scalar("SELECT status FROM outbound_order WHERE id = $1")
            .bind(order.0)
            .fetch_one(&mut *work.tx)
            .await?;
        Ok((work, parse_status(&status)))
    }

    async fn steps_done(&mut self, order: OrderId) -> Result<Vec<Step>> {
        let names: Vec<String> =
            sqlx::query_scalar("SELECT step FROM order_step WHERE order_id = $1")
                .bind(order.0)
                .fetch_all(&mut *self.tx)
                .await?;
        Ok(names.iter().filter_map(|name| Step::parse(name)).collect())
    }

    async fn check_no_open_wave(&mut self, order: OrderId) -> Result<()> {
        let in_open_wave: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM outbound_order o JOIN wave w ON w.id = o.wave_id
                            WHERE o.id = $1 AND w.status = 'open')",
        )
        .bind(order.0)
        .fetch_one(&mut *self.tx)
        .await?;
        if in_open_wave {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "close the wave of this order first",
            }));
        }
        Ok(())
    }

    /// May goods be picked for this order by itself?
    async fn check_may_pick(&mut self, order: OrderId) -> Result<()> {
        if !self.steps_done(order).await?.is_empty() {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "this order is already being packed or loaded; undo that first",
            }));
        }
        let waves_only = self.owner.settings.process.picking == PickingMode::Wave;
        let wave: Option<Uuid> =
            sqlx::query_scalar("SELECT wave_id FROM outbound_order WHERE id = $1")
                .bind(order.0)
                .fetch_one(&mut *self.tx)
                .await?;
        if waves_only && wave.is_none() {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "this stock owner's orders are picked in waves only",
            }));
        }
        Ok(())
    }

    async fn set_status(&mut self, order: OrderId, status: &str) -> Result<()> {
        sqlx::query("UPDATE outbound_order SET status = $2 WHERE id = $1")
            .bind(order.0)
            .bind(status)
            .execute(&mut *self.tx)
            .await?;
        Ok(())
    }

    /// Today where the warehouse is.
    fn today(&self) -> NaiveDate {
        let zone = &self.warehouse.settings.time_zone;
        Utc::now().with_timezone(zone).date_naive()
    }

    /// A reservation of this order that still waits to be picked.
    async fn open_task(&mut self, order: OrderId, id: ReservationId) -> Result<Task> {
        let task = tasks(&mut self.tx, order)
            .await?
            .into_iter()
            .find(|task| task.id == id.0)
            .ok_or(DbError::NotFound("reservation"))?;
        if task.picked_from_location_id.is_some() {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "these goods are already picked",
            }));
        }
        Ok(task)
    }

    /// Reserves every line in full, or fails naming all lines that fall short.
    async fn reserve_order(&mut self, order: OrderId) -> Result<()> {
        let needs: Vec<Need> = sqlx::query_as(
            "SELECT l.id, l.line, l.material_id, m.code AS material_code, l.batch, l.quantity
             FROM order_line l
             JOIN material m ON m.organization_id = l.organization_id AND m.id = l.material_id
             WHERE l.order_id = $1 ORDER BY l.line",
        )
        .bind(order.0)
        .fetch_all(&mut *self.tx)
        .await?;
        let mut short = vec![];
        for need in needs {
            let (material, line) = (MaterialId(need.material_id), OrderLineId(need.id));
            let plan = self
                .find_goods(material, need.quantity, need.batch.as_deref())
                .await?;
            match plan {
                Ok(plan) => {
                    for (stock_id, quantity) in plan {
                        self.insert_reservation(line, stock_id, quantity, None)
                            .await?;
                    }
                }
                Err(available) => short.push(Shortage {
                    line: need.line,
                    material: need.material_code,
                    batch: need.batch,
                    requested: need.quantity,
                    available,
                }),
            }
        }
        if !short.is_empty() {
            return Err(DbError::Rule(Error::NotEnoughStock { lines: short }));
        }
        self.set_status(order, "reserved").await
    }

    async fn reserve_elsewhere(&mut self, reservation: ReservationId) -> Result<()> {
        let (stock_id, line, quantity, created_at): (Uuid, Uuid, i64, DateTime<Utc>) =
            sqlx::query_as(
                "DELETE FROM reservation WHERE id = $1
                 RETURNING stock_id, order_line_id, quantity, created_at",
            )
            .bind(reservation.0)
            .fetch_one(&mut *self.tx)
            .await?;
        let (material, batch): (Uuid, Option<String>) =
            sqlx::query_as("SELECT material_id, batch FROM order_line WHERE id = $1")
                .bind(line)
                .fetch_one(&mut *self.tx)
                .await?;
        let plan = self
            .find_goods(MaterialId(material), quantity, batch.as_deref())
            .await?
            .unwrap_or_else(|_| vec![(stock_id, quantity)]);
        for (stock_id, quantity) in plan {
            self.insert_reservation(OrderLineId(line), stock_id, quantity, Some(created_at))
                .await?;
        }
        Ok(())
    }

    /// Stock lines and pieces chosen by the owner's settings, or how many
    /// suitable pieces there are when they are too few.
    pub async fn find_goods(
        &mut self,
        material: MaterialId,
        wanted: i64,
        batch: Option<&str>,
    ) -> Result<std::result::Result<Vec<(Uuid, i64)>, i64>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            id: Uuid,
            location_code: String,
            hu: Option<String>,
            batch: Option<String>,
            expiry: Option<NaiveDate>,
            quantity: i64,
            reserved: i64,
            alone: bool,
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT s.id, c.code AS location_code, s.hu, s.batch, s.expiry, s.quantity,
                    (SELECT coalesce(sum(r.quantity), 0)::bigint FROM reservation r
                     WHERE r.organization_id = s.organization_id AND r.stock_id = s.id) AS reserved,
                    -- Not EXISTS: PostgreSQL would read the whole stock for it. And the
                    -- + 0 keeps it off the index of the constraint, which is slow to search.
                    (SELECT true FROM stock o
                     WHERE o.organization_id = s.organization_id
                       AND o.stock_owner_id = s.stock_owner_id
                       AND o.hu = s.hu AND o.id <> s.id AND o.quantity + 0 > 0
                     LIMIT 1) IS NULL AS alone
             FROM stock s
             JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
             WHERE s.warehouse_id = $1 AND s.material_id = $2 AND s.quantity > 0",
        )
        .bind(self.warehouse.id.0)
        .bind(material.0)
        .fetch_all(&mut *self.tx)
        .await?;
        let (ids, candidates): (Vec<Uuid>, Vec<Candidate>) = rows
            .into_iter()
            .map(|row| {
                let place = self.warehouse.settings.resolve(&row.location_code).ok();
                let candidate = Candidate {
                    level: place.as_ref().and_then(|p| p.parts.as_ref()?.level),
                    lost: place.is_some_and(|p| p.kind == LocationKind::Lost),
                    location_code: row.location_code,
                    whole_pallet: row.hu.is_some() && row.alone && row.reserved == 0,
                    hu: row.hu,
                    batch: row.batch,
                    expiry: row.expiry,
                    free: row.quantity - row.reserved,
                };
                (row.id, candidate)
            })
            .unzip();
        let plan = self
            .owner
            .settings
            .plan_picks(wanted, batch, self.today(), &candidates);
        Ok(plan.map(|plan| plan.into_iter().map(|(i, take)| (ids[i], take)).collect()))
    }

    /// Unties scanned serials (all, or one) from an order. One known from a
    /// delivery goes back to stock, any other is forgotten.
    async fn free_serials(&mut self, order: OrderId, serial: Option<String>) -> Result<u64> {
        let mut freed = 0;
        for sql in [
            "UPDATE serial SET order_line_id = NULL, scanned_by = NULL
             WHERE stock_owner_id = $1 AND ($2::text IS NULL OR serial = $2)
               AND received_at IS NOT NULL
               AND order_line_id IN (SELECT id FROM order_line WHERE order_id = $3)",
            "DELETE FROM serial
             WHERE stock_owner_id = $1 AND ($2::text IS NULL OR serial = $2)
               AND order_line_id IN (SELECT id FROM order_line WHERE order_id = $3)",
        ] {
            let done = sqlx::query(sql)
                .bind(self.owner.id.0)
                .bind(&serial)
                .bind(order.0)
                .execute(&mut *self.tx)
                .await?;
            freed += done.rows_affected();
        }
        Ok(freed)
    }

    /// Ends a reservation of which `quantity` is left, and puts the goods back
    /// if they were picked.
    async fn release(&mut self, task: &Task, quantity: i64) -> Result<()> {
        sqlx::query("DELETE FROM reservation WHERE id = $1")
            .bind(task.id)
            .execute(&mut *self.tx)
            .await?;
        self.put_back(task, quantity).await
    }

    /// Returns picked goods to where they were taken from; onto their old
    /// pallet, if it is still there. Goods never picked are where they belong.
    async fn put_back(&mut self, task: &Task, quantity: i64) -> Result<()> {
        let from = LocationId(task.location_id);
        let Some(home) = task.picked_from_location_id.map(LocationId) else {
            return Ok(());
        };
        if from == home {
            return Ok(());
        }
        let pallet_at: Option<Uuid> = sqlx::query_scalar(
            "SELECT location_id FROM stock
             WHERE stock_owner_id = $1 AND hu = $2 AND quantity > 0 LIMIT 1",
        )
        .bind(self.owner.id.0)
        .bind(&task.picked_from_hu)
        .fetch_optional(&mut *self.tx)
        .await?;
        let old_pallet = match pallet_at {
            Some(place) if place != home.0 => None,
            _ if self.owner.settings.pallets == PalletUse::None => None,
            _ => task.picked_from_hu.as_deref(),
        };
        let action = Action::Move { from, to: home };
        let movement = Movement::new(task.item(self.owner.id), Quantity::new(quantity)?, action)?
            .onto(old_pallet.unwrap_or_default())?;
        self.apply(MovementId::new(), &movement).await?;
        Ok(())
    }
}
