//! Webhooks. The database writes an outbox row for every event together with
//! the change itself; a worker sends the rows and tries again until it works.

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use serde_json::Value;
use stowra_domain::{Error, OrganizationId};
use uuid::Uuid;

use crate::{Db, DbError, Result};

pub const EVENTS: [&str; 9] = [
    "order.new",
    "order.reserved",
    "order.issued",
    "order.cancelled",
    "delivery.open",
    "delivery.closed",
    "stock_count.open",
    "stock_count.closed",
    "stock.moved",
];

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct WebhookView {
    pub id: Uuid,
    pub url: String,
    pub events: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct WebhookDeliveryView {
    pub id: Uuid,
    pub event: String,
    pub data: Value,
    pub created_at: DateTime<Utc>,
    pub attempts: i32,
    /// `None` once delivered or given up.
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub delivered_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

/// An event to send now.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Outgoing {
    pub organization_id: Uuid,
    pub id: Uuid,
    pub event: String,
    pub data: Value,
    pub created_at: DateTime<Utc>,
    pub attempts: i32,
    pub url: String,
    pub secret: String,
}

/// Minutes to wait after the first, second ... failed attempt: about three
/// days in all.
const WAIT: [i64; 9] = [1, 5, 15, 60, 180, 360, 720, 1440, 1440];

impl Db {
    pub async fn create_webhook(
        &self,
        org: OrganizationId,
        url: &str,
        events: &[String],
        secret: &str,
    ) -> Result<WebhookView> {
        if events.is_empty() || !events.iter().all(|e| EVENTS.contains(&e.as_str())) {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "events must be some of order.new, order.reserved, order.issued, \
                          order.cancelled, delivery.open, delivery.closed, stock_count.open, \
                          stock_count.closed, stock.moved",
            }));
        }
        let mut tx = self.begin(org).await?;
        let webhook = sqlx::query_as(
            "INSERT INTO webhook (organization_id, id, url, secret, events)
             VALUES ($1, $2, $3, $4, $5) RETURNING id, url, events, created_at",
        )
        .bind(org.0)
        .bind(Uuid::now_v7())
        .bind(url)
        .bind(secret)
        .bind(events)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(webhook)
    }

    pub async fn webhooks(&self, org: OrganizationId) -> Result<Vec<WebhookView>> {
        let mut tx = self.begin(org).await?;
        Ok(
            sqlx::query_as("SELECT id, url, events, created_at FROM webhook ORDER BY created_at")
                .fetch_all(&mut *tx)
                .await?,
        )
    }

    /// Also forgets what was still to be sent to it.
    pub async fn delete_webhook(&self, org: OrganizationId, id: Uuid) -> Result<()> {
        let mut tx = self.begin(org).await?;
        let done = sqlx::query("DELETE FROM webhook WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() == 0 {
            return Err(DbError::NotFound("webhook"));
        }
        Ok(tx.commit().await?)
    }

    /// The last 100 events of a webhook, the newest first.
    pub async fn webhook_deliveries(
        &self,
        org: OrganizationId,
        webhook: Uuid,
    ) -> Result<Vec<WebhookDeliveryView>> {
        let mut tx = self.begin(org).await?;
        Ok(sqlx::query_as(
            "SELECT id, event, data, created_at, attempts, next_attempt_at, delivered_at,
                    last_error
             FROM webhook_delivery WHERE webhook_id = $1
             ORDER BY created_at DESC, id LIMIT 100",
        )
        .bind(webhook)
        .fetch_all(&mut *tx)
        .await?)
    }

    /// Sends an event again, from the first attempt.
    pub async fn retry_delivery(&self, org: OrganizationId, id: Uuid) -> Result<()> {
        let mut tx = self.begin(org).await?;
        let done = sqlx::query(
            "UPDATE webhook_delivery SET next_attempt_at = now(), attempts = 0 WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() == 0 {
            return Err(DbError::NotFound("event"));
        }
        Ok(tx.commit().await?)
    }

    /// Takes events that are due, for the worker. If it dies on the way, they
    /// are due again after two minutes; so an event may arrive twice.
    pub async fn take_outgoing(&self, most: i64) -> Result<Vec<Outgoing>> {
        Ok(sqlx::query_as(
            "UPDATE webhook_delivery d
             SET attempts = attempts + 1, next_attempt_at = now() + interval '2 minutes'
             FROM webhook w
             WHERE w.organization_id = d.organization_id AND w.id = d.webhook_id
               AND (d.organization_id, d.id) IN (
                   -- A share for each webhook, so that none keeps the others waiting.
                   SELECT due.organization_id, due.id FROM webhook h CROSS JOIN LATERAL (
                       SELECT organization_id, id FROM webhook_delivery
                       WHERE organization_id = h.organization_id AND webhook_id = h.id
                         AND next_attempt_at <= now()
                       ORDER BY next_attempt_at LIMIT 20 FOR UPDATE SKIP LOCKED) due
                   ORDER BY random() LIMIT $1)
             RETURNING d.organization_id, d.id, d.event, d.data, d.created_at, d.attempts,
                       w.url, w.secret",
        )
        .bind(most)
        .fetch_all(&self.worker)
        .await?)
    }

    /// Notes how sending went: `None` is success.
    pub async fn sent(&self, event: &Outgoing, error: Option<&str>) -> Result<()> {
        let wait = WAIT.get(event.attempts.max(1) as usize - 1);
        let next = error
            .and(wait)
            .map(|minutes| Utc::now() + TimeDelta::minutes(*minutes));
        sqlx::query(
            "UPDATE webhook_delivery
             SET next_attempt_at = $3, last_error = $4,
                 delivered_at = CASE WHEN $4 IS NULL THEN now() END
             WHERE organization_id = $1 AND id = $2",
        )
        .bind(event.organization_id)
        .bind(event.id)
        .bind(next)
        .bind(error)
        .execute(&self.worker)
        .await?;
        Ok(())
    }

    /// Forgets events that were done with 30 days ago.
    pub async fn forget_old_events(&self) -> Result<()> {
        sqlx::query(
            "DELETE FROM webhook_delivery
             WHERE next_attempt_at IS NULL AND created_at < now() - interval '30 days'",
        )
        .execute(&self.worker)
        .await?;
        Ok(())
    }
}
