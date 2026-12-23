use chrono::NaiveDate;
use serde::Serialize;
use sqlx::PgConnection;
use stowra_domain::{
    Action, Item, LocationId, MaterialId, Movement, MovementId, OrganizationId, Quantity,
    Reservation, ReservationId, StockLine, WarehouseId,
};
use uuid::Uuid;

use crate::{Db, DbError, Result};

#[derive(Debug, Clone, Copy)]
pub enum StockFilter {
    Location(LocationId),
    Material(MaterialId),
}

/// One line of current stock, as shown to people.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct StockRow {
    pub warehouse_id: Uuid,
    pub location_id: Uuid,
    pub location_code: String,
    pub stock_owner_id: Uuid,
    pub material_id: Uuid,
    pub material_code: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
    /// Part of `quantity` that is promised to orders.
    pub reserved: i64,
}

impl Db {
    /// Writes one movement to the ledger; the database updates current stock in
    /// the same transaction and the reservations follow the goods.
    ///
    /// Safe to repeat: the same movement sent again with the same `id` (a phone
    /// with weak signal) changes nothing.
    pub async fn post_movement(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        id: MovementId,
        movement: &Movement,
    ) -> Result<()> {
        let item = &movement.item;
        let (from, to) = (movement.action.from(), movement.action.to());
        let (kind, order_ref, reason) = match &movement.action {
            Action::Receipt { .. } => ("receipt", None, None),
            Action::Move { .. } => ("move", None, None),
            Action::Pick { order_ref, .. } => ("pick", Some(order_ref), None),
            Action::Issue { order_ref, .. } => ("issue", Some(order_ref), None),
            Action::CorrectionUp { reason, .. } | Action::CorrectionDown { reason, .. } => {
                ("correction", None, Some(reason))
            }
        };

        let owner = self.stock_owner(org, item.stock_owner_id).await?;
        let mut tx = self.begin(org).await?;
        lock_material(&mut tx, item.material_id).await?;

        let same: Option<bool> = sqlx::query_scalar(
            "SELECT (warehouse_id, kind, stock_owner_id, material_id, hu, batch, expiry,
                     from_location_id, to_location_id, quantity, order_ref, reason)
                 IS NOT DISTINCT FROM ($2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             FROM movement WHERE id = $1",
        )
        .bind(id.0)
        .bind(warehouse.0)
        .bind(kind)
        .bind(item.stock_owner_id.0)
        .bind(item.material_id.0)
        .bind(&item.hu)
        .bind(&item.batch)
        .bind(item.expiry)
        .bind(from.map(|id| id.0))
        .bind(to.map(|id| id.0))
        .bind(movement.quantity.get())
        .bind(order_ref)
        .bind(reason)
        .fetch_optional(&mut *tx)
        .await?;
        match same {
            Some(true) => return Ok(()),
            Some(false) => return Err(DbError::AlreadyExists("a different movement with this id")),
            None => {}
        }

        if matches!(movement.action, Action::Receipt { .. }) {
            owner.settings.check_received(item)?;
        }
        let leaving = match from {
            Some(from) => {
                let (_, source) = stock_line(&mut tx, from, item).await?;
                movement.leave(&source)?
            }
            None => vec![],
        };

        sqlx::query(
            "INSERT INTO movement (organization_id, id, warehouse_id, kind, stock_owner_id,
                 material_id, hu, batch, expiry, from_location_id, to_location_id, quantity,
                 order_ref, reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(org.0)
        .bind(id.0)
        .bind(warehouse.0)
        .bind(kind)
        .bind(item.stock_owner_id.0)
        .bind(item.material_id.0)
        .bind(&item.hu)
        .bind(&item.batch)
        .bind(item.expiry)
        .bind(from.map(|id| id.0))
        .bind(to.map(|id| id.0))
        .bind(movement.quantity.get())
        .bind(order_ref)
        .bind(reason)
        .execute(&mut *tx)
        .await?;

        if !leaving.is_empty() {
            let destination = match to {
                Some(to) => stock_line(&mut tx, to, item).await?.0,
                None => None,
            };
            for (reservation, quantity) in leaving {
                carry(&mut tx, reservation, quantity, destination).await?;
            }
        }
        Ok(tx.commit().await?)
    }

    /// Promises free pieces on one location to an order.
    pub async fn reserve(
        &self,
        org: OrganizationId,
        location: LocationId,
        item: &Item,
        quantity: Quantity,
        order_ref: &str,
    ) -> Result<ReservationId> {
        let mut tx = self.begin(org).await?;
        lock_material(&mut tx, item.material_id).await?;
        let (stock_id, line) = stock_line(&mut tx, location, item).await?;
        line.check_reserve(quantity)?;
        let id = ReservationId::new();
        sqlx::query(
            "INSERT INTO reservation (organization_id, id, stock_id, order_ref, quantity)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(org.0)
        .bind(id.0)
        .bind(stock_id)
        .bind(order_ref)
        .bind(quantity.get())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Current stock on a location or of a material; empty lines are left out.
    pub async fn stock(&self, org: OrganizationId, filter: StockFilter) -> Result<Vec<StockRow>> {
        let mut tx = self.begin(org).await?;
        let (location, material, exists, what) = match filter {
            StockFilter::Location(id) => (
                Some(id.0),
                None,
                "SELECT EXISTS (SELECT FROM location WHERE id = $1)",
                "location",
            ),
            StockFilter::Material(id) => (
                None,
                Some(id.0),
                "SELECT EXISTS (SELECT FROM material WHERE id = $1)",
                "material",
            ),
        };
        let found: bool = sqlx::query_scalar(exists)
            .bind(location.or(material))
            .fetch_one(&mut *tx)
            .await?;
        if !found {
            return Err(DbError::NotFound(what));
        }
        Ok(sqlx::query_as(
            "SELECT s.warehouse_id, s.location_id, l.code AS location_code, s.stock_owner_id,
                    s.material_id, m.code AS material_code, s.hu, s.batch, s.expiry, s.quantity,
                    (SELECT coalesce(sum(r.quantity), 0)::bigint FROM reservation r
                     WHERE r.organization_id = s.organization_id AND r.stock_id = s.id) AS reserved
             FROM stock s
             JOIN location l ON l.organization_id = s.organization_id AND l.id = s.location_id
             JOIN material m ON m.organization_id = s.organization_id AND m.id = s.material_id
             WHERE s.quantity > 0
               AND ($1::uuid IS NULL OR s.location_id = $1)
               AND ($2::uuid IS NULL OR s.material_id = $2)
             ORDER BY l.code, m.code, s.expiry, s.batch, s.hu, s.id",
        )
        .bind(location)
        .bind(material)
        .fetch_all(&mut *tx)
        .await?)
    }
}

/// Makes everything that changes one material's stock wait in line, so two
/// phones cannot take or reserve the same pieces.
async fn lock_material(tx: &mut PgConnection, material: MaterialId) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(material.0.to_string())
        .execute(tx)
        .await?;
    Ok(())
}

/// The stock line of `item` on `location`: its id, if it exists, and content.
async fn stock_line(
    tx: &mut PgConnection,
    location: LocationId,
    item: &Item,
) -> Result<(Option<Uuid>, StockLine)> {
    let line: Option<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, quantity FROM stock
         WHERE location_id = $1 AND stock_owner_id = $2 AND material_id = $3
           AND hu IS NOT DISTINCT FROM $4 AND batch IS NOT DISTINCT FROM $5
           AND expiry IS NOT DISTINCT FROM $6",
    )
    .bind(location.0)
    .bind(item.stock_owner_id.0)
    .bind(item.material_id.0)
    .bind(&item.hu)
    .bind(&item.batch)
    .bind(item.expiry)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, on_hand)) = line else {
        return Ok((None, StockLine::default()));
    };
    let reservations: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT id, order_ref, quantity FROM reservation
         WHERE stock_id = $1 ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(tx)
    .await?;
    let reservations = reservations
        .into_iter()
        .map(|(id, order_ref, quantity)| Reservation {
            id: ReservationId(id),
            order_ref,
            quantity,
        })
        .collect();
    Ok((
        Some(id),
        StockLine {
            on_hand,
            reservations,
        },
    ))
}

/// Takes `quantity` off a reservation and puts it on the `destination` stock
/// line; without a destination the goods have left and it is fulfilled.
async fn carry(
    tx: &mut PgConnection,
    reservation: ReservationId,
    quantity: i64,
    destination: Option<Uuid>,
) -> Result<()> {
    if let Some(stock_id) = destination {
        sqlx::query(
            "INSERT INTO reservation
                 (organization_id, id, stock_id, order_ref, quantity, created_at)
             SELECT organization_id, $2, $3, order_ref, $4, created_at
             FROM reservation WHERE id = $1",
        )
        .bind(reservation.0)
        .bind(ReservationId::new().0)
        .bind(stock_id)
        .bind(quantity)
        .execute(&mut *tx)
        .await?;
    }
    let emptied = sqlx::query("DELETE FROM reservation WHERE id = $1 AND quantity = $2")
        .bind(reservation.0)
        .bind(quantity)
        .execute(&mut *tx)
        .await?;
    if emptied.rows_affected() == 0 {
        sqlx::query("UPDATE reservation SET quantity = quantity - $2 WHERE id = $1")
            .bind(reservation.0)
            .bind(quantity)
            .execute(tx)
            .await?;
    }
    Ok(())
}
