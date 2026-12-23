//! PostgreSQL storage. Every query runs inside [`Db::begin`], which tells the
//! database whose data the transaction may touch.

mod access;
mod counts;
mod deliveries;
mod labour;
mod masters;
mod orders;
mod papers;
mod stock;
mod waves;
mod webhooks;
mod work;

use sqlx::{
    Connection, PgConnection, PgPool, Postgres, Transaction,
    postgres::{PgConnectOptions, PgPoolOptions},
    types::Json,
};
use stowra_domain::{
    Location, Material, Organization, OrganizationId, Permission, StockOwner, StockOwnerId,
    StockOwnerSettings, Warehouse, WarehouseId, WarehouseSettings,
};

pub use access::{
    Actor, ApiKeyView, AuditRow, HistoryFilter, LoginCheck, MovementRow, UserChange, UserView,
};
pub use counts::{CountLineView, CountPlaceView, CountView, CountedLine, CountedPlace, NewCount};
pub use deliveries::{DeliveryLineView, DeliveryView, PutawayRow, ReceiveLine, ReceiveRequest};
pub use labour::{Days, NewWorkLog, PersonPerformance};
pub use masters::{LocationRow, MaterialRow, Page, PalletSizeRequest};
pub use orders::{
    FoundRequest, IssueLine, IssueRequest, LineView, NotHereRequest, OrderFilter, OrderSummary,
    OrderView, PickFrom, PickRequest, ReservationView, ScanRequest, StepRequest, StepView,
};
pub use papers::{DeliveryNote, Goods, Label, NoteLine};
pub use stock::{PalletMove, StockDifference, StockFilter, StockRow};
pub use waves::{
    CollectLine, CollectRequest, DistributeRequest, NewWave, ToDistribute, WaveOrder, WaveView,
};
pub use webhooks::{EVENTS, Outgoing, WebhookDeliveryView, WebhookView};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    Rule(#[from] stowra_domain::Error),
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{0} already exists")]
    AlreadyExists(&'static str),
    #[error("somebody else is working on this; try again")]
    Busy,
    #[error(transparent)]
    Sqlx(sqlx::Error),
}

impl From<sqlx::Error> for DbError {
    fn from(error: sqlx::Error) -> Self {
        let Some(db) = error.as_database_error() else {
            return Self::Sqlx(error);
        };
        if db.is_unique_violation() {
            Self::AlreadyExists(match db.table() {
                Some("warehouse") => "warehouse",
                Some("stock_owner") => "stock owner",
                Some("location") => "location",
                Some("material") => "material",
                Some("app_user") => "login",
                Some("movement") => "a movement with this id",
                _ => "record",
            })
        } else if db.is_foreign_key_violation() {
            Self::NotFound("warehouse, location, stock owner or material")
        } else if db.constraint() == Some("pallet_in_one_place") {
            Self::Rule(stowra_domain::Error::PalletElsewhere)
        } else {
            match db.code().as_deref() {
                Some("55P03") => Self::Busy,
                // Characters, dates or numbers that PostgreSQL cannot store.
                Some("22021" | "22P05" | "22008" | "22003") => {
                    Self::Rule(stowra_domain::Error::InvalidText { field: "request" })
                }
                _ => Self::Sqlx(error),
            }
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, DbError>;

#[derive(Clone)]
pub struct Db {
    pool: PgPool,
    /// Sends webhooks for all organizations and can do nothing else.
    worker: PgPool,
    /// Written down as the author of every change.
    actor: Option<uuid::Uuid>,
}

impl Db {
    /// Brings the schema up to date as the connecting (owner) user, then opens
    /// a pool that works only as the restricted `stowra_app` role.
    pub async fn connect(options: PgConnectOptions) -> Result<Self> {
        let mut owner = PgConnection::connect_with(&options).await?;
        sqlx::migrate!()
            .run(&mut owner)
            .await
            .map_err(|e| DbError::Sqlx(e.into()))?;
        owner.close().await?;
        let worker = PgPoolOptions::new()
            .max_connections(2)
            .connect_lazy_with(options.clone().options([("role", "stowra_worker")]));
        let pool = PgPoolOptions::new()
            .max_connections(20)
            .connect_with(options.options([
                ("role", "stowra_app"),
                ("jit", "off"),
                // Waiting longer would use up the connections of everybody else.
                ("lock_timeout", "5s"),
            ]))
            .await?;
        Ok(Self {
            pool,
            worker,
            actor: None,
        })
    }

    pub async fn close(&self) {
        self.worker.close().await;
        self.pool.close().await;
    }

    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// A transaction that sees and writes only this organization's rows.
    pub async fn begin(&self, org: OrganizationId) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "SELECT set_config('app.organization_id', $1, true), set_config('app.actor', $2, true)",
        )
        .bind(org.0.to_string())
        .bind(self.actor.map(|id| id.to_string()).unwrap_or_default())
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }

    /// `api_key` gets all rights in the new organization.
    pub async fn create_organization(&self, org: &Organization, api_key: &str) -> Result<()> {
        let mut tx = self.begin(org.id).await?;
        sqlx::query("INSERT INTO organization (organization_id, name) VALUES ($1, $2)")
            .bind(org.id.0)
            .bind(&org.name)
            .execute(&mut *tx)
            .await?;
        access::insert_key(&mut tx, org.id, "first key", &Permission::ALL, api_key).await?;
        Ok(tx.commit().await?)
    }

    pub async fn create_warehouse(&self, warehouse: &Warehouse) -> Result<()> {
        let mut tx = self.begin(warehouse.organization_id).await?;
        sqlx::query(
            "INSERT INTO warehouse (organization_id, id, name, settings) VALUES ($1, $2, $3, $4)",
        )
        .bind(warehouse.organization_id.0)
        .bind(warehouse.id.0)
        .bind(&warehouse.name)
        .bind(Json(&warehouse.settings))
        .execute(&mut *tx)
        .await?;
        Ok(tx.commit().await?)
    }

    pub async fn warehouse(&self, org: OrganizationId, id: WarehouseId) -> Result<Warehouse> {
        load_warehouse(&mut *self.begin(org).await?, org, id).await
    }

    pub async fn create_stock_owner(&self, owner: &StockOwner) -> Result<()> {
        let mut tx = self.begin(owner.organization_id).await?;
        sqlx::query(
            "INSERT INTO stock_owner (organization_id, id, name, settings) VALUES ($1, $2, $3, $4)",
        )
        .bind(owner.organization_id.0)
        .bind(owner.id.0)
        .bind(&owner.name)
        .bind(Json(&owner.settings))
        .execute(&mut *tx)
        .await?;
        Ok(tx.commit().await?)
    }

    pub async fn stock_owner(&self, org: OrganizationId, id: StockOwnerId) -> Result<StockOwner> {
        load_stock_owner(&mut *self.begin(org).await?, org, id).await
    }

    pub async fn create_location(&self, location: &Location) -> Result<()> {
        let mut tx = self.begin(location.organization_id).await?;
        sqlx::query(
            "INSERT INTO location (organization_id, warehouse_id, id, code) VALUES ($1, $2, $3, $4)",
        )
        .bind(location.organization_id.0)
        .bind(location.warehouse_id.0)
        .bind(location.id.0)
        .bind(&location.code)
        .execute(&mut *tx)
        .await?;
        Ok(tx.commit().await?)
    }

    pub async fn create_material(&self, material: &Material) -> Result<()> {
        let mut tx = self.begin(material.organization_id).await?;
        sqlx::query(
            "INSERT INTO material (organization_id, stock_owner_id, id, code, name)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(material.organization_id.0)
        .bind(material.stock_owner_id.0)
        .bind(material.id.0)
        .bind(&material.code)
        .bind(&material.name)
        .execute(&mut *tx)
        .await?;
        Ok(tx.commit().await?)
    }
}

async fn load_warehouse(
    tx: &mut PgConnection,
    org: OrganizationId,
    id: WarehouseId,
) -> Result<Warehouse> {
    let (name, Json(settings)): (String, Json<WarehouseSettings>) =
        sqlx::query_as("SELECT name, settings FROM warehouse WHERE id = $1")
            .bind(id.0)
            .fetch_optional(tx)
            .await?
            .ok_or(DbError::NotFound("warehouse"))?;
    Ok(Warehouse {
        id,
        organization_id: org,
        name,
        settings,
    })
}

async fn load_stock_owner(
    tx: &mut PgConnection,
    org: OrganizationId,
    id: StockOwnerId,
) -> Result<StockOwner> {
    let (name, Json(settings)): (String, Json<StockOwnerSettings>) =
        sqlx::query_as("SELECT name, settings FROM stock_owner WHERE id = $1")
            .bind(id.0)
            .fetch_optional(tx)
            .await?
            .ok_or(DbError::NotFound("stock owner"))?;
    Ok(StockOwner {
        id,
        organization_id: org,
        name,
        settings,
    })
}
