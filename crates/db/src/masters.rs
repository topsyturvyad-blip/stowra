//! Reading and changing what the warehouse is made of.

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use stowra_domain::{
    LocationId, MaterialId, OrganizationId, ResolvedLocation, StockOwner, StockOwnerId,
    StockOwnerSettings, Unit, Warehouse, WarehouseId, WarehouseSettings,
};
use uuid::Uuid;

use crate::{Db, DbError, Result, load_stock_owner, load_warehouse, work::Work};

/// A page of a long list, sorted by code.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Page {
    /// The last code of the previous page.
    pub after: Option<String>,
    /// 1000 if omitted, which is also the most.
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct LocationRow {
    pub id: Uuid,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct MaterialRow {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    #[sqlx(json)]
    pub units: Vec<Unit>,
}

/// The size of a pallet, one of the warehouse's `pallet_sizes`.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PalletSizeRequest {
    pub stock_owner_id: StockOwnerId,
    pub hu: String,
    pub size: String,
}

impl Page {
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(1000).clamp(1, 1000)
    }
}

impl Db {
    pub async fn warehouses(&self, org: OrganizationId) -> Result<Vec<Warehouse>> {
        let mut tx = self.begin(org).await?;
        let rows: Vec<(Uuid, String, Json<WarehouseSettings>)> =
            sqlx::query_as("SELECT id, name, settings FROM warehouse ORDER BY name")
                .fetch_all(&mut *tx)
                .await?;
        let warehouse = |(id, name, Json(settings))| Warehouse {
            id: WarehouseId(id),
            organization_id: org,
            name,
            settings,
        };
        Ok(rows.into_iter().map(warehouse).collect())
    }

    pub async fn stock_owners(&self, org: OrganizationId) -> Result<Vec<StockOwner>> {
        let mut tx = self.begin(org).await?;
        let rows: Vec<(Uuid, String, Json<StockOwnerSettings>)> =
            sqlx::query_as("SELECT id, name, settings FROM stock_owner ORDER BY name")
                .fetch_all(&mut *tx)
                .await?;
        let owner = |(id, name, Json(settings))| StockOwner {
            id: StockOwnerId(id),
            organization_id: org,
            name,
            settings,
        };
        Ok(rows.into_iter().map(owner).collect())
    }

    pub async fn locations(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        page: &Page,
    ) -> Result<Vec<LocationRow>> {
        let mut tx = self.begin(org).await?;
        load_warehouse(&mut tx, org, warehouse).await?;
        Ok(sqlx::query_as(
            "SELECT id, code FROM location
             WHERE warehouse_id = $1 AND ($2::text IS NULL OR code > $2)
             ORDER BY code LIMIT $3",
        )
        .bind(warehouse.0)
        .bind(&page.after)
        .bind(page.limit())
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn materials(
        &self,
        org: OrganizationId,
        owner: StockOwnerId,
        page: &Page,
    ) -> Result<Vec<MaterialRow>> {
        let mut tx = self.begin(org).await?;
        load_stock_owner(&mut tx, org, owner).await?;
        Ok(sqlx::query_as(
            "SELECT id, code, name, units FROM material
             WHERE stock_owner_id = $1 AND ($2::text IS NULL OR code > $2)
             ORDER BY code LIMIT $3",
        )
        .bind(owner.0)
        .bind(&page.after)
        .bind(page.limit())
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The location an operator scanned or typed.
    pub async fn find_location(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        code: &str,
        scanned: bool,
    ) -> Result<(LocationId, ResolvedLocation)> {
        let mut tx = self.begin(org).await?;
        let warehouse = load_warehouse(&mut tx, org, warehouse).await?;
        warehouse.settings.check_entry(scanned)?;
        let place = warehouse.settings.resolve(code)?;
        let id: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM location WHERE warehouse_id = $1 AND code = $2")
                .bind(warehouse.id.0)
                .bind(&place.code)
                .fetch_optional(&mut *tx)
                .await?;
        let id = id.ok_or(DbError::NotFound("location"))?;
        Ok((LocationId(id), place))
    }

    /// Codes already stored are brought in line with the new rules; if two
    /// materials would become one, nothing changes.
    pub async fn change_stock_owner_settings(
        &self,
        org: OrganizationId,
        id: StockOwnerId,
        settings: &StockOwnerSettings,
    ) -> Result<()> {
        settings.validate()?;
        let mut tx = self.begin(org).await?;
        // The same lock as for work with stock, see `Work`.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(id.0.to_string())
            .execute(&mut *tx)
            .await?;
        let old = load_stock_owner(&mut tx, org, id).await?.settings;
        sqlx::query("UPDATE stock_owner SET settings = $2 WHERE id = $1")
            .bind(id.0)
            .bind(Json(settings))
            .execute(&mut *tx)
            .await?;
        if old.material_code != settings.material_code {
            let materials: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT id, code FROM material WHERE stock_owner_id = $1")
                    .bind(id.0)
                    .fetch_all(&mut *tx)
                    .await?;
            for (material, code) in materials {
                let new = settings.material_code.normalize(&code)?;
                if new != code {
                    sqlx::query("UPDATE material SET code = $2 WHERE id = $1")
                        .bind(material)
                        .bind(&new)
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }
        Ok(tx.commit().await?)
    }

    /// Refused while goods stand, or are to return to, where the new settings
    /// have no place.
    pub async fn change_warehouse_settings(
        &self,
        org: OrganizationId,
        id: WarehouseId,
        settings: &WarehouseSettings,
    ) -> Result<()> {
        settings.validate()?;
        let mut tx = self.begin(org).await?;
        // Waits for work that began with the old settings.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 3))")
            .bind(id.0.to_string())
            .execute(&mut *tx)
            .await?;
        load_warehouse(&mut tx, org, id).await?;
        let used: Vec<String> = sqlx::query_scalar(
            "SELECT code FROM location c WHERE warehouse_id = $1 AND (
                 EXISTS (SELECT FROM stock s WHERE s.organization_id = c.organization_id
                         AND s.location_id = c.id AND s.quantity > 0)
                 OR id IN (SELECT picked_from_location_id FROM reservation))
             ORDER BY code",
        )
        .bind(id.0)
        .fetch_all(&mut *tx)
        .await?;
        for code in used {
            settings.resolve(&code)?;
        }
        sqlx::query("UPDATE warehouse SET settings = $2 WHERE id = $1")
            .bind(id.0)
            .bind(Json(settings))
            .execute(&mut *tx)
            .await?;
        Ok(tx.commit().await?)
    }

    pub async fn change_material_units(
        &self,
        org: OrganizationId,
        id: MaterialId,
        units: &[Unit],
    ) -> Result<Vec<Unit>> {
        let mut tx = self.begin(org).await?;
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT stock_owner_id FROM material WHERE id = $1")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let owner = StockOwnerId(owner.ok_or(DbError::NotFound("material"))?);
        let settings = load_stock_owner(&mut tx, org, owner).await?.settings;
        let units = settings.check_units(units)?;
        sqlx::query("UPDATE material SET units = $2 WHERE id = $1")
            .bind(id.0)
            .bind(Json(&units))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(units)
    }

    pub async fn set_pallet_size(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        request: &PalletSizeRequest,
    ) -> Result<()> {
        let tx = self.begin(org).await?;
        let mut work = Work::start(tx, org, warehouse, request.stock_owner_id).await?;
        let sizes = &work.warehouse.settings.pallet_sizes;
        if !sizes.iter().any(|size| size.name == request.size) {
            return Err(DbError::NotFound("pallet size"));
        }
        let hu = request.hu.trim().to_uppercase();
        let code: Option<String> = sqlx::query_scalar(
            "SELECT c.code FROM stock s
             JOIN location c ON c.organization_id = s.organization_id AND c.id = s.location_id
             WHERE s.stock_owner_id = $1 AND s.hu = $2 AND s.quantity > 0
               AND s.warehouse_id = $3 LIMIT 1",
        )
        .bind(request.stock_owner_id.0)
        .bind(&hu)
        .bind(warehouse.0)
        .fetch_optional(&mut *work.tx)
        .await?;
        let code = code.ok_or(DbError::NotFound("pallet"))?;
        sqlx::query(
            "INSERT INTO pallet (organization_id, stock_owner_id, hu, size)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (organization_id, stock_owner_id, hu)
             DO UPDATE SET size = excluded.size",
        )
        .bind(org.0)
        .bind(request.stock_owner_id.0)
        .bind(&hu)
        .bind(&request.size)
        .execute(&mut *work.tx)
        .await?;
        let place = work.warehouse.settings.resolve(&code)?;
        work.check_neighbours(&place, Some(&hu)).await?;
        work.commit().await
    }
}
