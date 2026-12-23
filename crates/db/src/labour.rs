use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stowra_domain::{
    Error, OrganizationId, Performance, Record, Span, UserRole, WarehouseId, WorkKind, clean_name,
    percent_of_average,
};
use uuid::Uuid;

use crate::{Db, DbError, Result, load_warehouse};

/// Local days of the warehouse, both included.
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Days {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct PersonPerformance {
    pub user_id: Uuid,
    pub name: String,
    pub role: UserRole,
    #[serde(flatten)]
    pub performance: Performance,
    /// Pace compared with everybody in the same role: 100 is the average.
    pub percent_of_role: Option<i64>,
}

/// Work that leaves no other record, e.g. cleaning.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewWorkLog {
    /// Chosen by the client, so that a repeated request counts once.
    pub id: Option<Uuid>,
    pub work: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
}

/// One request is one transaction, and so one task, whatever it moved.
/// Corrections are no work, and neither is stock sent to or from the lost goods.
const RECORDS: &str = "
    SELECT v.actor, v.created_at AS at, v.kind AS work, sum(v.quantity)::bigint AS pieces
    FROM movement v
    WHERE v.organization_id = $1 AND v.warehouse_id = $2
      AND v.created_at >= $3 AND v.created_at < $4 AND v.kind <> 'correction'
      AND NOT (v.kind = 'move' AND EXISTS (
          SELECT FROM location c WHERE c.organization_id = v.organization_id AND c.code = $5
             AND c.id IN (v.from_location_id, v.to_location_id)))
      -- What is not issued goes back by itself.
      AND NOT (v.kind = 'move' AND EXISTS (
          SELECT FROM movement i WHERE i.organization_id = v.organization_id
             AND i.warehouse_id = v.warehouse_id AND i.created_at = v.created_at
             AND i.actor = v.actor AND i.kind = 'issue'))
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT a.actor, a.at, a.changes ->> 'step', 1
    FROM audit a JOIN outbound_order o ON o.organization_id = a.organization_id
                                      AND o.id = a.record_id::uuid
    WHERE a.organization_id = $1 AND a.at >= $3 AND a.at < $4 AND a.record = 'order_step'
      AND a.action = 'insert' AND o.warehouse_id = $2
    UNION ALL
    SELECT a.actor, a.at, 'serial_scan', count(*)
    FROM audit a JOIN order_line l ON l.organization_id = a.organization_id
                                  AND l.id = (a.changes ->> 'order_line_id')::uuid
                 JOIN outbound_order o ON o.organization_id = l.organization_id
                                      AND o.id = l.order_id
    WHERE a.organization_id = $1 AND a.at >= $3 AND a.at < $4 AND a.record = 'serial'
      AND a.action IN ('insert', 'update') AND o.warehouse_id = $2
    GROUP BY 1, 2
    UNION ALL
    SELECT a.actor, a.at, 'count', 1
    FROM audit a JOIN stock_count c ON c.organization_id = a.organization_id
                                   AND c.id = a.record_id::uuid
    WHERE a.organization_id = $1 AND a.at >= $3 AND a.at < $4 AND a.record = 'count_place'
      AND a.changes ->> 'counted_at' IS NOT NULL AND c.warehouse_id = $2";

impl Db {
    /// How much everybody worked in a warehouse, by name.
    pub async fn performance(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        days: Days,
    ) -> Result<Vec<PersonPerformance>> {
        let years = 1900..=9999;
        if !years.contains(&days.from.year())
            || !years.contains(&days.to.year())
            || days.to < days.from
            || days.to - days.from > TimeDelta::days(92)
        {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "choose from 1 to 93 days",
            }));
        }
        let mut tx = self.begin(org).await?;
        let settings = load_warehouse(&mut tx, org, warehouse).await?.settings;
        let shifts = settings.shifts_between(days.from, days.to);
        let from = settings.day_start(days.from);
        // A night shift of the last day ends on the next one.
        let midnight = settings.day_start(days.to + TimeDelta::days(1));
        let ends = shifts.iter().flat_map(|s| &s.spans).map(|span| span.1);
        let to = ends.max().unwrap_or(midnight).max(midnight);
        // And the last night shift of the day before is not ours.
        let earlier = settings.shifts_between(days.from - TimeDelta::days(1), days.from);
        let earlier = &earlier[..settings.shifts.len()];
        let theirs = |at| {
            let inside = |shift: &stowra_domain::WorkingTime| {
                shift.spans.iter().any(|s| s.0 <= at && at < s.1)
            };
            let ours = shifts.iter().any(inside);
            !ours && (at >= midnight || earlier.iter().any(inside))
        };

        type Row = (Uuid, DateTime<Utc>, String, i64);
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT actor, at, work, pieces FROM ({RECORDS}) r WHERE actor IS NOT NULL"
        )))
        .bind(org.0)
        .bind(warehouse.0)
        .bind(from)
        .bind(to)
        .bind(settings.lost_stock_location.trim().to_uppercase())
        .fetch_all(&mut *tx)
        .await?;
        let mut done: BTreeMap<Uuid, (Vec<Record>, Vec<Span>)> = BTreeMap::new();
        for (actor, at, work, pieces) in rows {
            let work: Option<WorkKind> = serde_json::from_value(Value::String(work)).ok();
            if let Some(work) = work.filter(|_| !theirs(at)) {
                done.entry(actor)
                    .or_default()
                    .0
                    .push(Record { at, work, pieces });
            }
        }
        let logs: Vec<(Uuid, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT user_id, started_at, ended_at FROM work_log
             WHERE warehouse_id = $1 AND started_at < $3 AND ended_at > $2",
        )
        .bind(warehouse.0)
        .bind(from)
        .bind(to)
        .fetch_all(&mut *tx)
        .await?;
        for (user, start, end) in logs {
            done.entry(user).or_default().1.push((start, end));
        }

        let people: Vec<(Uuid, String, String)> =
            sqlx::query_as("SELECT id, name, role FROM app_user ORDER BY name, id")
                .fetch_all(&mut *tx)
                .await?;
        let now = Utc::now();
        let mut result: Vec<PersonPerformance> = vec![];
        for (user_id, name, role) in people {
            // API keys do no work of their own, so they are not among users.
            let Some((records, logged)) = done.remove(&user_id) else {
                continue;
            };
            result.push(PersonPerformance {
                user_id,
                name,
                role: serde_json::from_value(Value::String(role)).unwrap_or(UserRole::Auditor),
                performance: settings.measure(records, logged, &shifts, now),
                percent_of_role: None,
            });
        }
        for role in [UserRole::Owner, UserRole::Admin, UserRole::Operator] {
            let of_role: Vec<usize> = (0..result.len())
                .filter(|i| result[*i].role == role)
                .collect();
            let performances: Vec<&Performance> =
                of_role.iter().map(|i| &result[*i].performance).collect();
            for (i, percent) in of_role.iter().zip(percent_of_average(&performances)) {
                result[*i].percent_of_role = percent;
            }
        }
        Ok(result)
    }

    pub async fn log_work(
        &self,
        org: OrganizationId,
        warehouse: WarehouseId,
        user: Uuid,
        new: &NewWorkLog,
    ) -> Result<Uuid> {
        let id = new.id.unwrap_or_else(Uuid::now_v7);
        let payload = json!({ "work_log": new, "warehouse": warehouse, "user": user });
        let Some(mut tx) = self.begin_once(org, new.id, payload).await? else {
            return Ok(id);
        };
        let length = new.ended_at - new.started_at;
        if length <= TimeDelta::zero() || length > TimeDelta::hours(16) {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "work lasts from a moment to 16 hours",
            }));
        }
        if new.ended_at < Utc::now() - TimeDelta::days(366) {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "this is too long ago",
            }));
        }
        // A phone's clock may be a little ahead.
        if new.ended_at > Utc::now() + TimeDelta::minutes(5) {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "write work down when it is done, not before",
            }));
        }
        load_warehouse(&mut tx, org, warehouse).await?;
        sqlx::query(
            "INSERT INTO work_log (organization_id, id, warehouse_id, user_id, work, started_at,
                 ended_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(org.0)
        .bind(id)
        .bind(warehouse.0)
        .bind(user)
        .bind(clean_name(&new.work)?)
        .bind(new.started_at)
        .bind(new.ended_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Only one's own, written down by mistake.
    pub async fn delete_work_log(&self, org: OrganizationId, user: Uuid, id: Uuid) -> Result<()> {
        let mut tx = self.begin(org).await?;
        let done = sqlx::query("DELETE FROM work_log WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() == 0 {
            return Err(DbError::NotFound("work log"));
        }
        Ok(tx.commit().await?)
    }
}
