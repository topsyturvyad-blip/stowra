use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stowra_domain::{
    Action, Item, LocationId, MaterialId, Movement, MovementId, OrganizationId, Quantity,
    ReceivedOn, StockOwnerId, WarehouseId,
};
use uuid::Uuid;

use crate::{Db, DbError, Result, work::Work};

/// Request to move a whole pallet.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PalletMove {
    /// Chosen by the client, so that a repeated request counts once.
    pub id: Option<Uuid>,
    pub stock_owner_id: StockOwnerId,
    pub hu: String,
    pub to_location_id: LocationId,
}

#[derive(Debug, Clone, Copy)]
pub enum StockFilter {
    Location(LocationId),
    Material(MaterialId),
}

/// One line of current stock, as shown to people.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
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

/// A line of the stock that is not what the ledger says.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct StockDifference {
    pub location_id: Uuid,
    pub location_code: String,
    pub material_id: Uuid,
    pub material_code: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub in_stock: i64,
    pub in_ledger: i64,
}

impl Db {
    /// Posts a receipt, move or correction and returns the pallet the goods
    /// arrived on.
    ///
    /// Safe to repeat: the same movement sent again with the same `id` (a phone
    /// with weak signal) changes nothing.
    pub async fn post_movement(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        id: MovementId,
        movement: &Movement,
    ) -> Result<Option<String>> {
        let payload = json!({ "movement": movement, "warehouse": warehouse });
        let Some(tx) = self.begin_once(org, Some(id.0), payload).await? else {
            let mut tx = self.begin(org).await?;
            return Ok(
                sqlx::query_scalar("SELECT to_hu FROM movement WHERE id = $1")
                    .bind(id.0)
                    .fetch_one(&mut *tx)
                    .await?,
            );
        };
        let mut work = Work::start(tx, org, warehouse, movement.item.stock_owner_id).await?;
        let mut movement = movement.clone();
        if let Action::Receipt { .. } = movement.action {
            let typed = movement.item.hu.as_deref();
            movement.item.hu = match work.owner.settings.received_on(None, typed)? {
                ReceivedOn::Pallet(hu) => Some(hu),
                ReceivedOn::NewPallet => Some(work.new_pallet_number().await?),
                ReceivedOn::Loose => None,
            };
        }
        if movement.action.from().is_none() {
            work.owner.settings.check_received(&movement.item)?;
        }
        let moved = work.apply(id, &movement).await?;
        work.commit().await?;
        Ok(moved.to_hu)
    }

    /// Moves a pallet with everything on it.
    pub async fn move_pallet(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        request: &PalletMove,
    ) -> Result<()> {
        let payload = json!({ "pallet_move": request, "warehouse": warehouse });
        let Some(tx) = self.begin_once(org, request.id, payload).await? else {
            return Ok(());
        };
        let mut work = Work::start(tx, org, warehouse, request.stock_owner_id).await?;
        let hu = request.hu.trim().to_uppercase();
        #[derive(sqlx::FromRow)]
        struct Line {
            location_id: Uuid,
            material_id: Uuid,
            batch: Option<String>,
            expiry: Option<NaiveDate>,
            quantity: i64,
        }
        let lines: Vec<Line> = sqlx::query_as(
            "SELECT location_id, material_id, batch, expiry, quantity FROM stock
             WHERE warehouse_id = $1 AND stock_owner_id = $2 AND hu = $3 AND quantity > 0",
        )
        .bind(warehouse.0)
        .bind(request.stock_owner_id.0)
        .bind(&hu)
        .fetch_all(&mut *work.tx)
        .await?;
        if lines.is_empty() {
            return Err(DbError::NotFound("pallet"));
        }
        for line in lines {
            let item = Item {
                stock_owner_id: request.stock_owner_id,
                material_id: MaterialId(line.material_id),
                hu: Some(hu.clone()),
                batch: line.batch,
                expiry: line.expiry,
            };
            let action = Action::Move {
                from: LocationId(line.location_id),
                to: request.to_location_id,
            };
            let movement = Movement::new(item, Quantity::new(line.quantity)?, action)?.onto(&hu)?;
            work.apply(MovementId::new(), &movement).await?;
        }
        work.commit().await
    }

    /// Adds the whole ledger up again and compares it with the current stock,
    /// line by line. The answer is always empty, or somebody has changed the
    /// database by hand.
    pub async fn stock_differences(&self, org: OrganizationId) -> Result<Vec<StockDifference>> {
        let mut tx = self.begin(org).await?;
        // One statement sees one moment, also while others are working.
        Ok(sqlx::query_as(
            "SELECT location_id, l.code AS location_code, material_id, m.code AS material_code,
                    d.hu, d.batch, d.expiry, d.in_stock, d.in_ledger
             FROM (SELECT location_id, material_id, hu, batch, expiry,
                          sum(stock)::bigint AS in_stock, sum(ledger)::bigint AS in_ledger
                   FROM (SELECT to_location_id AS location_id, material_id, to_hu AS hu, batch,
                                expiry, 0 AS stock, quantity AS ledger
                         FROM movement WHERE to_location_id IS NOT NULL
                         UNION ALL
                         SELECT from_location_id, material_id, hu, batch, expiry, 0, -quantity
                         FROM movement WHERE from_location_id IS NOT NULL
                         UNION ALL
                         SELECT location_id, material_id, hu, batch, expiry, quantity, 0
                         FROM stock) legs
                   GROUP BY 1, 2, 3, 4, 5
                   HAVING sum(stock) <> sum(ledger)) d
             JOIN location l ON l.id = d.location_id
             JOIN material m ON m.id = d.material_id
             ORDER BY l.code, m.code",
        )
        .fetch_all(&mut *tx)
        .await?)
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
