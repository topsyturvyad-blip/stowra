//! Users, their sessions, API keys, and who did what.

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use stowra_domain::{
    Error, OrganizationId, Permission, UserRole, WarehouseId, check_grant, clean_login, clean_name,
};
use uuid::Uuid;

use crate::{Db, DbError, Result};

const SESSION: TimeDelta = TimeDelta::hours(24);
const FAILED_LOGINS: i32 = 10;

/// The user or API key behind a request.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Actor {
    pub organization_id: OrganizationId,
    /// Of the user, or of the API key.
    pub id: Uuid,
    pub name: String,
    /// `None` for an API key.
    pub role: Option<UserRole>,
    pub permissions: Vec<Permission>,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct UserView {
    pub id: Uuid,
    pub login: String,
    pub name: String,
    pub role: UserRole,
    pub active: bool,
}

/// Fields left out stay as they are.
#[derive(Debug, Clone, Default)]
pub struct UserChange {
    pub name: Option<String>,
    pub role: Option<UserRole>,
    pub active: Option<bool>,
    pub password_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct ApiKeyView {
    pub id: Uuid,
    pub name: String,
    pub permissions: Vec<String>,
    pub created_at: DateTime<Utc>,
}

/// What to compare a typed password with.
pub struct LoginCheck {
    pub user: Uuid,
    pub password_hash: String,
}

/// The newest first.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryFilter {
    /// User or API key.
    pub actor: Option<Uuid>,
    /// Only for the audit log: e.g. the id of an order.
    pub record_id: Option<String>,
    /// The last `seq` of the previous page.
    pub before: Option<i64>,
    /// 100 if omitted, 1000 at most.
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct AuditRow {
    pub seq: i64,
    pub at: DateTime<Utc>,
    pub actor: Option<Uuid>,
    pub actor_name: Option<String>,
    /// `insert`, `update` or `delete`.
    pub action: String,
    pub record: String,
    pub record_id: Option<String>,
    pub changes: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct MovementRow {
    pub seq: i64,
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub actor: Option<Uuid>,
    pub actor_name: Option<String>,
    pub kind: String,
    pub stock_owner_id: Uuid,
    pub material_code: String,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
    pub from_location: Option<String>,
    pub hu: Option<String>,
    pub to_location: Option<String>,
    pub to_hu: Option<String>,
    pub order_number: Option<String>,
    pub reason: Option<String>,
}

impl HistoryFilter {
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(100).clamp(1, 1000)
    }
}

/// The names used in JSON are also those in the database.
fn text<T: Serialize>(value: T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        _ => String::new(),
    }
}

fn parse<T: serde::de::DeserializeOwned>(text: String) -> Option<T> {
    serde_json::from_value(Value::String(text)).ok()
}

type UserRow = (Uuid, String, String, String, bool);

fn user_view((id, login, name, role, active): UserRow) -> UserView {
    UserView {
        id,
        login,
        name,
        // The table allows no other text; if it ever did: the fewest rights.
        role: parse(role).unwrap_or(UserRole::Auditor),
        active,
    }
}

impl Db {
    /// The same database, with `actor` written down for everything that
    /// changes.
    pub fn acting_as(&self, actor: Uuid) -> Self {
        Self {
            actor: Some(actor),
            ..self.clone()
        }
    }

    /// Whose token is this? `None` when it is wrong, expired or taken back.
    pub async fn actor(&self, org: OrganizationId, token: &str) -> Result<Option<Actor>> {
        type Row = (
            Uuid,
            Option<String>,
            Option<Vec<String>>,
            Option<Uuid>,
            Option<String>,
            Option<String>,
        );
        let mut tx = self.begin(org).await?;
        let row: Option<Row> = sqlx::query_as(
            "SELECT c.id, c.name, c.permissions, u.id, u.name, u.role
             FROM credential c
             LEFT JOIN app_user u ON u.organization_id = c.organization_id AND u.id = c.user_id
             WHERE c.organization_id = $1 AND c.token_hash = sha256($2)
               AND (c.expires_at IS NULL OR c.expires_at > now())
               AND (c.user_id IS NULL OR u.active)",
        )
        .bind(org.0)
        .bind(token.as_bytes())
        .fetch_optional(&mut *tx)
        .await?;
        Ok(
            row.map(|(key, key_name, permissions, user, user_name, role)| {
                let role: Option<UserRole> = role.and_then(parse);
                let permissions = match role {
                    Some(role) => role.permissions().to_vec(),
                    None => permissions
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(parse)
                        .collect(),
                };
                Actor {
                    organization_id: org,
                    id: user.unwrap_or(key),
                    name: user_name.or(key_name).unwrap_or_default(),
                    role,
                    permissions,
                }
            }),
        )
    }

    pub async fn create_api_key(
        &self,
        by: &Actor,
        name: &str,
        permissions: &[Permission],
        token: &str,
    ) -> Result<ApiKeyView> {
        check_grant(&by.permissions, permissions)?;
        if permissions.is_empty() {
            return Err(DbError::Rule(Error::Required {
                field: "permissions",
            }));
        }
        let mut tx = self.begin(by.organization_id).await?;
        let key = insert_key(&mut tx, by.organization_id, name, permissions, token).await?;
        tx.commit().await?;
        Ok(key)
    }

    pub async fn api_keys(&self, org: OrganizationId) -> Result<Vec<ApiKeyView>> {
        let mut tx = self.begin(org).await?;
        Ok(sqlx::query_as(
            "SELECT id, name, permissions, created_at FROM credential
             WHERE user_id IS NULL ORDER BY created_at",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The key stops working at once.
    pub async fn delete_api_key(&self, org: OrganizationId, id: Uuid) -> Result<()> {
        let mut tx = self.begin(org).await?;
        let done = sqlx::query("DELETE FROM credential WHERE id = $1 AND user_id IS NULL")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() == 0 {
            return Err(DbError::NotFound("API key"));
        }
        Ok(tx.commit().await?)
    }

    pub async fn create_user(
        &self,
        by: &Actor,
        login: &str,
        name: &str,
        role: UserRole,
        password_hash: &str,
    ) -> Result<UserView> {
        check_grant(&by.permissions, role.permissions())?;
        let mut tx = self.begin(by.organization_id).await?;
        let row: UserRow = sqlx::query_as(
            "INSERT INTO app_user (organization_id, id, login, name, role, password_hash)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id, login, name, role, active",
        )
        .bind(by.organization_id.0)
        .bind(Uuid::now_v7())
        .bind(clean_login(login)?)
        .bind(clean_name(name)?)
        .bind(text(role))
        .bind(password_hash)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(user_view(row))
    }

    pub async fn users(&self, org: OrganizationId) -> Result<Vec<UserView>> {
        let mut tx = self.begin(org).await?;
        let rows: Vec<UserRow> =
            sqlx::query_as("SELECT id, login, name, role, active FROM app_user ORDER BY login")
                .fetch_all(&mut *tx)
                .await?;
        Ok(rows.into_iter().map(user_view).collect())
    }

    /// A user who is switched off or gets a new password is logged out
    /// everywhere. The account always keeps an active owner.
    pub async fn change_user(&self, by: &Actor, id: Uuid, change: &UserChange) -> Result<UserView> {
        let mut tx = self.begin(by.organization_id).await?;
        // Two owners must not switch each other off at the same moment.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 2))")
            .bind(by.organization_id.0.to_string())
            .execute(&mut *tx)
            .await?;
        let old: Option<UserRow> =
            sqlx::query_as("SELECT id, login, name, role, active FROM app_user WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let old = user_view(old.ok_or(DbError::NotFound("user"))?);
        let role = change.role.unwrap_or(old.role);
        check_grant(&by.permissions, old.role.permissions())?;
        check_grant(&by.permissions, role.permissions())?;
        let name = match &change.name {
            Some(name) => clean_name(name)?,
            None => old.name.clone(),
        };
        let row: UserRow = sqlx::query_as(
            "UPDATE app_user SET name = $2, role = $3, active = $4,
                 password_hash = coalesce($5, password_hash),
                 failed_logins = 0, locked_until = NULL
             WHERE id = $1 RETURNING id, login, name, role, active",
        )
        .bind(id)
        .bind(name)
        .bind(text(role))
        .bind(change.active.unwrap_or(old.active))
        .bind(&change.password_hash)
        .fetch_one(&mut *tx)
        .await?;
        let new = user_view(row);
        let was_owner = old.active && old.role == UserRole::Owner;
        let owners: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app_user WHERE active AND role = 'owner'")
                .fetch_one(&mut *tx)
                .await?;
        if was_owner && owners == 0 {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "the account needs at least one active owner",
            }));
        }
        if !new.active || change.password_hash.is_some() {
            sqlx::query("DELETE FROM credential WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(new)
    }

    /// `None` for an unknown, inactive or locked user.
    pub async fn login_check(
        &self,
        org: OrganizationId,
        login: &str,
    ) -> Result<Option<LoginCheck>> {
        let mut tx = self.begin(org).await?;
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, password_hash FROM app_user
             WHERE login = $1 AND active AND coalesce(locked_until < now(), true)",
        )
        .bind(login.trim().to_lowercase())
        .fetch_optional(&mut *tx)
        .await?;
        Ok(row.map(|(user, password_hash)| LoginCheck {
            user,
            password_hash,
        }))
    }

    /// To check the old password before it is changed.
    pub async fn password_hash(&self, org: OrganizationId, user: Uuid) -> Result<String> {
        let mut tx = self.begin(org).await?;
        sqlx::query_scalar("SELECT password_hash FROM app_user WHERE id = $1")
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(DbError::NotFound("user"))
    }

    /// After 10 wrong passwords in a row the user has to wait 15 minutes.
    pub async fn login_failed(&self, org: OrganizationId, user: Uuid) -> Result<()> {
        let mut tx = self.begin(org).await?;
        sqlx::query(
            "UPDATE app_user SET failed_logins = (failed_logins + 1) % $2,
                 locked_until = CASE WHEN failed_logins + 1 >= $2
                                     THEN now() + interval '15 minutes' END
             WHERE id = $1",
        )
        .bind(user)
        .bind(FAILED_LOGINS)
        .execute(&mut *tx)
        .await?;
        Ok(tx.commit().await?)
    }

    /// Opens a session for `token`; returns when it ends.
    pub async fn open_session(
        &self,
        org: OrganizationId,
        user: Uuid,
        token: &str,
    ) -> Result<DateTime<Utc>> {
        let mut tx = self.acting_as(user).begin(org).await?;
        sqlx::query("UPDATE app_user SET failed_logins = 0 WHERE id = $1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM credential WHERE user_id = $1 AND expires_at < now()")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        let ends = Utc::now() + SESSION;
        sqlx::query(
            "INSERT INTO credential (organization_id, id, token_hash, user_id, expires_at)
             VALUES ($1, $2, sha256($3), $4, $5)",
        )
        .bind(org.0)
        .bind(Uuid::now_v7())
        .bind(token.as_bytes())
        .bind(user)
        .bind(ends)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ends)
    }

    pub async fn close_session(&self, org: OrganizationId, token: &str) -> Result<()> {
        let mut tx = self.begin(org).await?;
        sqlx::query("DELETE FROM credential WHERE user_id IS NOT NULL AND token_hash = sha256($1)")
            .bind(token.as_bytes())
            .execute(&mut *tx)
            .await?;
        Ok(tx.commit().await?)
    }

    pub async fn audit(
        &self,
        org: OrganizationId,
        filter: &HistoryFilter,
    ) -> Result<Vec<AuditRow>> {
        let mut tx = self.begin(org).await?;
        Ok(sqlx::query_as(
            "SELECT a.seq, a.at, a.actor, coalesce(u.name, k.name) AS actor_name, a.action,
                    a.record, a.record_id, a.changes
             FROM audit a
             LEFT JOIN app_user u ON u.organization_id = a.organization_id AND u.id = a.actor
             LEFT JOIN credential k ON k.organization_id = a.organization_id AND k.id = a.actor
             WHERE a.organization_id = $1
               AND ($2::uuid IS NULL OR a.actor = $2)
               AND ($3::text IS NULL OR a.record_id = $3)
               AND ($4::bigint IS NULL OR a.seq < $4)
             ORDER BY a.seq DESC LIMIT $5",
        )
        .bind(org.0)
        .bind(filter.actor)
        .bind(&filter.record_id)
        .bind(filter.before)
        .bind(filter.limit())
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The stock ledger of a warehouse.
    pub async fn movements(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        filter: &HistoryFilter,
    ) -> Result<Vec<MovementRow>> {
        let mut tx = self.begin(org).await?;
        Ok(sqlx::query_as(
            "SELECT v.seq, v.id, v.created_at, v.actor, coalesce(u.name, k.name) AS actor_name,
                    v.kind, v.stock_owner_id, m.code AS material_code, v.batch, v.expiry,
                    v.quantity, f.code AS from_location, v.hu, t.code AS to_location, v.to_hu,
                    o.number AS order_number, v.reason
             FROM (SELECT * FROM movement
                   WHERE organization_id = $1 AND warehouse_id = $2
                     AND ($3::uuid IS NULL OR actor = $3)
                     AND ($4::bigint IS NULL OR seq < $4)
                   ORDER BY seq DESC LIMIT $5) v
             JOIN material m ON m.organization_id = v.organization_id AND m.id = v.material_id
             LEFT JOIN location f ON f.organization_id = v.organization_id
                                 AND f.id = v.from_location_id
             LEFT JOIN location t ON t.organization_id = v.organization_id
                                 AND t.id = v.to_location_id
             LEFT JOIN order_line l ON l.organization_id = v.organization_id
                                   AND l.id = v.order_line_id
             LEFT JOIN outbound_order o ON o.organization_id = l.organization_id
                                       AND o.id = l.order_id
             LEFT JOIN app_user u ON u.organization_id = v.organization_id AND u.id = v.actor
             LEFT JOIN credential k ON k.organization_id = v.organization_id AND k.id = v.actor
             ORDER BY v.seq DESC",
        )
        .bind(org.0)
        .bind(warehouse.0)
        .bind(filter.actor)
        .bind(filter.before)
        .bind(filter.limit())
        .fetch_all(&mut *tx)
        .await?)
    }
}

/// Only a hash of `token` is stored.
pub(crate) async fn insert_key(
    tx: &mut PgConnection,
    org: OrganizationId,
    name: &str,
    permissions: &[Permission],
    token: &str,
) -> Result<ApiKeyView> {
    let names: Vec<String> = permissions.iter().map(text).collect();
    Ok(sqlx::query_as(
        "INSERT INTO credential (organization_id, id, token_hash, name, permissions)
         VALUES ($1, $2, sha256($3), $4, $5) RETURNING id, name, permissions, created_at",
    )
    .bind(org.0)
    .bind(Uuid::now_v7())
    .bind(token.as_bytes())
    .bind(clean_name(name)?)
    .bind(names)
    .fetch_one(tx)
    .await?)
}
