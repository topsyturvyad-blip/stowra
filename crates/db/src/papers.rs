//! Data for pallet labels and delivery notes.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::Serialize;
use stowra_domain::{Error, OrderId, OrderStatus, OrganizationId};
use uuid::Uuid;

use crate::{Db, DbError, OrderView, Result, load_stock_owner, load_warehouse, orders::NOT_PICKED};

/// Package `package` of `packages`: a pallet, or everything loose together.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Label {
    pub order_number: String,
    pub stock_owner: String,
    pub recipient: String,
    pub planned_date: NaiveDate,
    pub package: usize,
    pub packages: usize,
    pub hu: Option<String>,
    pub goods: Vec<Goods>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, schemars::JsonSchema)]
pub struct Goods {
    #[serde(skip)]
    order_line_id: Uuid,
    pub material_code: String,
    pub material_name: String,
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub quantity: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct DeliveryNote {
    pub order_number: String,
    pub warehouse: String,
    pub stock_owner: String,
    pub recipient: String,
    pub planned_date: NaiveDate,
    /// The goods have left; until then the note shows what is picked.
    pub issued: bool,
    pub packages: usize,
    pub lines: Vec<NoteLine>,
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct NoteLine {
    pub line: i32,
    pub material_code: String,
    pub ordered: i64,
    pub delivered: i64,
    pub goods: Vec<Goods>,
    pub serials: Vec<String>,
}

impl Db {
    pub async fn labels(&self, org: OrganizationId, order: OrderId) -> Result<Vec<Label>> {
        let order = self.order(org, order).await?;
        let mut tx = self.begin(org).await?;
        let owner = load_stock_owner(&mut tx, org, order.stock_owner_id).await?;
        if !owner.settings.labels {
            return Err(DbError::Rule(Error::NotUsed { field: "labels" }));
        }
        let packages = packages(outgoing(&mut tx, &order).await?);
        let count = packages.len();
        let label = |(package, (hu, goods))| Label {
            order_number: order.number.clone(),
            stock_owner: owner.name.clone(),
            recipient: order.recipient.clone(),
            planned_date: order.planned_date,
            package,
            packages: count,
            hu,
            goods,
        };
        Ok((1..).zip(packages).map(label).collect())
    }

    pub async fn delivery_note(&self, org: OrganizationId, order: OrderId) -> Result<DeliveryNote> {
        let order = self.order(org, order).await?;
        let mut tx = self.begin(org).await?;
        let owner = load_stock_owner(&mut tx, org, order.stock_owner_id).await?;
        if !owner.settings.process.delivery_note {
            return Err(DbError::Rule(Error::NotUsed {
                field: "delivery_note",
            }));
        }
        let warehouse = load_warehouse(&mut tx, org, order.warehouse_id).await?;
        let goods = outgoing(&mut tx, &order).await?;
        let packages = packages(goods.clone()).len();
        let line = |line: crate::LineView| {
            let goods: Vec<Goods> = goods
                .iter()
                .filter(|goods| goods.order_line_id == line.id)
                .cloned()
                .collect();
            NoteLine {
                line: line.line,
                material_code: line.material_code,
                ordered: line.quantity,
                delivered: goods.iter().map(|goods| goods.quantity).sum(),
                goods,
                serials: line.serials,
            }
        };
        Ok(DeliveryNote {
            order_number: order.number,
            warehouse: warehouse.name,
            stock_owner: owner.name,
            recipient: order.recipient,
            planned_date: order.planned_date,
            issued: order.status == OrderStatus::Issued,
            packages,
            lines: order.lines.into_iter().map(line).collect(),
        })
    }
}

/// What is picked for the order, or has left with it.
async fn outgoing(tx: &mut sqlx::PgConnection, order: &OrderView) -> Result<Vec<Goods>> {
    let goods: Vec<Goods> = sqlx::query_as(
        "SELECT g.order_line_id, m.code AS material_code, m.name AS material_name, g.hu, g.batch,
                g.expiry, sum(g.quantity)::bigint AS quantity
         FROM order_line l
         CROSS JOIN LATERAL (
             SELECT r.order_line_id, s.hu, s.batch, s.expiry, r.quantity
             FROM reservation r
             JOIN stock s ON s.organization_id = r.organization_id AND s.id = r.stock_id
             WHERE r.order_line_id = l.id AND r.picked_from_location_id IS NOT NULL
             UNION ALL
             SELECT v.order_line_id, v.hu, v.batch, v.expiry, v.quantity
             FROM movement v WHERE v.order_line_id = l.id AND v.kind = 'issue') g
         JOIN material m ON m.organization_id = l.organization_id AND m.id = l.material_id
         WHERE l.order_id = $1
         GROUP BY g.order_line_id, l.line, m.code, m.name, g.hu, g.batch, g.expiry
         ORDER BY l.line, g.hu, g.expiry, g.batch",
    )
    .bind(order.id.0)
    .fetch_all(tx)
    .await?;
    if goods.is_empty() {
        return Err(NOT_PICKED);
    }
    Ok(goods)
}

/// Pallets by number, loose goods first.
fn packages(goods: Vec<Goods>) -> BTreeMap<Option<String>, Vec<Goods>> {
    let mut packages: BTreeMap<_, Vec<Goods>> = BTreeMap::new();
    for goods in goods {
        packages.entry(goods.hu.clone()).or_default().push(goods);
    }
    packages
}
