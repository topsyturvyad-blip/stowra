use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::{
    BatchTracking, Error, OrderId, OrderLineId, Quantity, SerialScanner, SerialTracking,
    StockOwner, StockOwnerId, WarehouseId, text,
};

/// Goods a stock owner wants sent out of one warehouse.
#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    pub id: OrderId,
    pub warehouse_id: WarehouseId,
    pub stock_owner_id: StockOwnerId,
    /// The owner's own number, unique among this owner's orders.
    pub number: String,
    pub recipient: String,
    pub planned_date: NaiveDate,
    pub lines: Vec<OrderLine>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderLine {
    pub id: OrderLineId,
    pub material_code: String,
    pub batch: Option<String>,
    pub quantity: Quantity,
    /// What `quantity` counts; `None` for pieces.
    pub unit: Option<String>,
}

/// An order line as typed or sent by another system.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewOrderLine {
    pub material: String,
    pub batch: Option<String>,
    pub quantity: i64,
    /// One of the material's units; pieces if omitted.
    pub unit: Option<String>,
}

impl Order {
    pub fn new(
        warehouse_id: WarehouseId,
        owner: &StockOwner,
        number: &str,
        recipient: &str,
        planned_date: NaiveDate,
        lines: &[NewOrderLine],
    ) -> Result<Self, Error> {
        if lines.is_empty() {
            return Err(Error::Required { field: "lines" });
        }
        text::check_rows(lines.len())?;
        let line = |line: &NewOrderLine| {
            let batch = text::optional_upper("batch", line.batch.as_deref().unwrap_or_default())?;
            if batch.is_some() && owner.settings.batches == BatchTracking::No {
                return Err(Error::NotUsed { field: "batch" });
            }
            Ok(OrderLine {
                id: OrderLineId::new(),
                material_code: owner.settings.material_code.normalize(&line.material)?,
                batch,
                quantity: Quantity::new(line.quantity)?,
                unit: owner.settings.clean_unit(line.unit.as_deref())?,
            })
        };
        Ok(Self {
            id: OrderId::new(),
            warehouse_id,
            stock_owner_id: owner.id,
            number: text::required("number", number)?,
            recipient: text::required("recipient", recipient)?,
            planned_date,
            lines: lines.iter().map(line).collect::<Result<_, _>>()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// Imported, nothing reserved yet.
    New,
    Reserved,
    /// The goods have left; the order is closed.
    Issued,
    Cancelled,
}

impl OrderStatus {
    /// Nothing more can happen to the order.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Issued | Self::Cancelled)
    }
}

/// Who is scanning serial numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Operator,
    Admin,
}

pub fn clean_note(note: Option<&str>) -> Result<Option<String>, Error> {
    text::optional("note", note.unwrap_or_default())
}

pub fn clean_serial(serial: &str) -> Result<String, Error> {
    text::optional_upper("serial", serial)?.ok_or(Error::Required { field: "serial" })
}

impl crate::StockOwnerSettings {
    pub fn check_scanner(&self, role: Role) -> Result<(), Error> {
        if self.serials == SerialTracking::No {
            return Err(Error::NotUsed { field: "serial" });
        }
        match (self.serials_scanned_by, role) {
            (SerialScanner::Both, _)
            | (SerialScanner::Operator, Role::Operator)
            | (SerialScanner::Admin, Role::Admin) => Ok(()),
            _ => Err(Error::WrongScanner),
        }
    }

    /// Can `issued` of `ordered` pieces leave with this many serials scanned?
    pub fn check_issue(
        &self,
        line: i32,
        ordered: i64,
        issued: i64,
        serials: i64,
    ) -> Result<(), Error> {
        if issued < ordered && !self.partial_issue {
            return Err(Error::PartialIssue {
                line,
                ordered,
                issued,
            });
        }
        let missing = self.serials == SerialTracking::RequiredAtIssue && serials < issued;
        if missing || serials > issued {
            return Err(Error::SerialCount {
                line,
                issued,
                serials,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OrganizationId, StockOwnerSettings};

    #[test]
    fn order_lines_are_checked_and_normalized() {
        let owner = StockOwner::new(
            OrganizationId::new(),
            "Demo Shop",
            StockOwnerSettings::default(),
        )
        .unwrap();
        let order = |lines: &[NewOrderLine]| {
            let date = NaiveDate::from_ymd_opt(2030, 1, 1).unwrap();
            Order::new(
                WarehouseId::new(),
                &owner,
                " SO-1 ",
                "Demo Client",
                date,
                lines,
            )
        };
        let mut line = NewOrderLine {
            material: "chair-1".into(),
            batch: Some(" ".into()),
            quantity: 2,
            unit: None,
        };
        let good = order(std::slice::from_ref(&line)).unwrap();
        assert_eq!(
            (&*good.number, &*good.lines[0].material_code),
            ("SO-1", "CHAIR-1")
        );
        assert_eq!(order(&[]), Err(Error::Required { field: "lines" }));
        line.batch = Some("b1".into());
        assert_eq!(order(&[line]), Err(Error::NotUsed { field: "batch" }));
    }

    #[test]
    fn scanner_and_serial_count_follow_the_settings() {
        let with = |serials, serials_scanned_by| StockOwnerSettings {
            serials,
            serials_scanned_by,
            ..Default::default()
        };
        let none = with(SerialTracking::No, SerialScanner::Both);
        assert!(none.check_scanner(Role::Admin).is_err());
        let optional = with(SerialTracking::Optional, SerialScanner::Admin);
        assert!(optional.check_scanner(Role::Admin).is_ok());
        assert_eq!(
            optional.check_scanner(Role::Operator),
            Err(Error::WrongScanner)
        );
        assert!(optional.check_issue(1, 2, 2, 1).is_ok());
        assert!(optional.check_issue(1, 2, 2, 3).is_err());

        let mut required = with(SerialTracking::RequiredAtIssue, SerialScanner::Both);
        assert!(required.check_scanner(Role::Operator).is_ok());
        assert!(required.check_issue(1, 2, 2, 1).is_err());
        assert!(required.check_issue(1, 2, 2, 2).is_ok());
        assert!(matches!(
            required.check_issue(1, 2, 1, 1),
            Err(Error::PartialIssue { .. })
        ));
        required.partial_issue = true;
        assert!(required.check_issue(1, 2, 1, 1).is_ok());
    }
}
