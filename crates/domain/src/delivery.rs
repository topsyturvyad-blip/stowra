use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::{
    BatchTracking, DeliveryId, DeliveryLineId, Error, ExpiryTracking, PalletNumberSource,
    PalletUse, SerialTracking, StockOwner, StockOwnerId, StockOwnerSettings, WarehouseId, text,
};

/// Goods a stock owner has announced.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub id: DeliveryId,
    pub warehouse_id: WarehouseId,
    pub stock_owner_id: StockOwnerId,
    /// The owner's own number, unique among this owner's deliveries.
    pub number: String,
    pub supplier: Option<String>,
    pub planned_date: Option<NaiveDate>,
    pub lines: Vec<DeliveryLine>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeliveryLine {
    pub id: DeliveryLineId,
    pub material_code: String,
    /// Used when the material is not known yet.
    pub material_name: String,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub hu: Option<String>,
    pub quantity: i64,
    /// What `quantity` counts; `None` for pieces.
    pub unit: Option<String>,
    pub serials: Vec<String>,
}

/// A delivery line as typed, pasted or sent by another system.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NewDeliveryLine {
    pub material: String,
    pub name: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    pub hu: Option<String>,
    /// May be left out when serials are listed: one piece each.
    pub quantity: Option<i64>,
    /// One of the material's units; pieces if omitted.
    pub unit: Option<String>,
    pub serials: Vec<String>,
}

impl DeliveryLine {
    pub fn new(owner: &StockOwner, line: &NewDeliveryLine) -> Result<Self, Error> {
        let settings = &owner.settings;
        let field = |name, value: &Option<String>| {
            text::optional_upper(name, value.as_deref().unwrap_or_default())
        };
        let material_code = settings.material_code.normalize(&line.material)?;
        let name = text::optional("name", line.name.as_deref().unwrap_or_default())?;
        let serials: Vec<String> = line
            .serials
            .iter()
            .map(|serial| crate::clean_serial(serial))
            .collect::<Result<_, _>>()?;
        let unit = settings.clean_unit(line.unit.as_deref())?;
        if unit.is_some() && line.quantity.is_none() {
            return Err(Error::Required { field: "quantity" });
        }
        let quantity = line.quantity.unwrap_or(serials.len() as i64);
        let parsed = Self {
            id: DeliveryLineId::new(),
            material_name: name.unwrap_or_else(|| material_code.clone()),
            material_code,
            batch: field("batch", &line.batch)?,
            expiry: line.expiry,
            hu: field("hu", &line.hu)?,
            quantity: crate::Quantity::new(quantity)?.get(),
            unit,
            serials,
        };
        for (field, given, used) in [
            (
                "batch",
                parsed.batch.is_some(),
                settings.batches != BatchTracking::No,
            ),
            (
                "expiry",
                parsed.expiry.is_some(),
                settings.expiry != ExpiryTracking::No,
            ),
            (
                "hu",
                parsed.hu.is_some(),
                settings.pallets != PalletUse::None,
            ),
            (
                "serial",
                !parsed.serials.is_empty(),
                settings.serials != SerialTracking::No,
            ),
        ] {
            if given && !used {
                return Err(Error::NotUsed { field });
            }
        }
        Ok(parsed)
    }

    fn same_goods(&self, other: &Self) -> bool {
        (&self.material_code, &self.batch, self.expiry)
            == (&other.material_code, &other.batch, other.expiry)
            && (&self.hu, &self.unit) == (&other.hu, &other.unit)
    }
}

impl Delivery {
    /// Rows for the same goods on the same pallet become one line, because
    /// files often have one row per serial number.
    pub fn new(
        warehouse_id: WarehouseId,
        owner: &StockOwner,
        number: &str,
        supplier: &str,
        planned_date: Option<NaiveDate>,
        rows: &[NewDeliveryLine],
    ) -> Result<Self, Error> {
        text::check_rows(rows.len())?;
        let mut lines: Vec<DeliveryLine> = vec![];
        for (row, new) in (1..).zip(rows) {
            let new = DeliveryLine::new(owner, new).map_err(|error| Error::BadRow {
                row,
                problem: error.to_string(),
            })?;
            match lines.iter_mut().find(|line| line.same_goods(&new)) {
                Some(line) => {
                    line.quantity += new.quantity;
                    line.serials.extend(new.serials);
                }
                None => lines.push(new),
            }
        }
        if lines.is_empty() {
            return Err(Error::Required { field: "lines" });
        }
        // Quantities in packs are checked once the packs are known.
        let in_pieces = (1..).zip(&lines).filter(|(_, line)| line.unit.is_none());
        for (number, line) in in_pieces {
            if line.serials.len() as i64 > line.quantity {
                return Err(Error::SerialCount {
                    line: number,
                    issued: line.quantity,
                    serials: line.serials.len() as i64,
                });
            }
        }
        Ok(Self {
            id: DeliveryId::new(),
            warehouse_id,
            stock_owner_id: owner.id,
            number: text::required("number", number)?,
            supplier: text::optional("supplier", supplier)?,
            planned_date,
            lines,
        })
    }
}

/// The pallet number received goods get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceivedOn {
    Pallet(String),
    /// The system gives the number; goods announced on one pallet share it.
    NewPallet,
    Loose,
}

impl StockOwnerSettings {
    /// `announced` is the number in the delivery, `typed` what the operator
    /// entered. Who decides is the owner's `pallet_number_source`.
    pub fn received_on(
        &self,
        announced: Option<&str>,
        typed: Option<&str>,
    ) -> Result<ReceivedOn, Error> {
        let field = "hu";
        let pallet = |hu: &str| Ok(ReceivedOn::Pallet(hu.to_owned()));
        let must = self.pallets == PalletUse::Required || announced.is_some();
        match (self.pallets, self.pallet_number_source) {
            (PalletUse::None, _) if typed.is_some() => Err(Error::NotUsed { field }),
            (PalletUse::None, _) => Ok(ReceivedOn::Loose),
            (_, PalletNumberSource::Generated) => match typed {
                Some(_) => Err(Error::NotPossible {
                    problem: "pallet numbers are given by the system for this stock owner",
                }),
                None if must => Ok(ReceivedOn::NewPallet),
                None => Ok(ReceivedOn::Loose),
            },
            (_, PalletNumberSource::Delivery) => match (announced, typed) {
                (Some(announced), Some(typed)) if announced != typed => Err(Error::NotPossible {
                    problem: "this is not the pallet number in the delivery",
                }),
                (Some(hu), _) | (None, Some(hu)) => pallet(hu),
                (None, None) if must => Err(Error::Required { field }),
                (None, None) => Ok(ReceivedOn::Loose),
            },
            (_, PalletNumberSource::Manual) => match typed {
                Some(hu) => pallet(hu),
                None if must => Err(Error::Required { field }),
                None => Ok(ReceivedOn::Loose),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OrganizationId;

    #[test]
    fn rows_with_one_serial_each_become_one_line_per_pallet() {
        let settings = StockOwnerSettings {
            serials: SerialTracking::Optional,
            ..Default::default()
        };
        let owner = StockOwner::new(OrganizationId::new(), "Demo", settings).unwrap();
        let row = |hu: &str, serial: &str| NewDeliveryLine {
            material: "tv-1".into(),
            hu: Some(hu.into()),
            serials: vec![serial.into()],
            ..Default::default()
        };
        let new = |rows: &[NewDeliveryLine]| {
            Delivery::new(WarehouseId::new(), &owner, "D-1", "", None, rows)
        };
        let delivery = new(&[row("P1", "s1"), row("P2", "s2"), row("p1", "s3")]).unwrap();
        let lines: Vec<_> = delivery
            .lines
            .iter()
            .map(|l| (l.hu.as_deref().unwrap(), l.quantity, l.serials.join(",")))
            .collect();
        assert_eq!(lines, [("P1", 2, "S1,S3".into()), ("P2", 1, "S2".into())]);

        let mut bad = row("P1", "S1");
        bad.batch = Some("B".into());
        assert!(matches!(
            new(&[row("P1", "S1"), bad]),
            Err(Error::BadRow { row: 2, .. })
        ));
        let mut few = row("P1", "S1");
        few.serials.push("S2".into());
        few.quantity = Some(1);
        assert!(matches!(new(&[few]), Err(Error::SerialCount { .. })));
    }

    #[test]
    fn pallet_number_comes_from_where_the_settings_say() {
        use PalletNumberSource::*;
        let on = |pallets, source, announced, typed| {
            StockOwnerSettings {
                pallets,
                pallet_number_source: source,
                ..Default::default()
            }
            .received_on(announced, typed)
        };
        let pallet = |hu: &str| Ok(ReceivedOn::Pallet(hu.into()));
        let (some, required) = (PalletUse::Optional, PalletUse::Required);
        assert_eq!(on(some, Delivery, Some("P1"), None), pallet("P1"));
        assert!(on(some, Delivery, Some("P1"), Some("P2")).is_err());
        assert!(on(required, Delivery, None, None).is_err());
        assert_eq!(
            on(some, Generated, Some("P1"), None),
            Ok(ReceivedOn::NewPallet)
        );
        assert_eq!(on(some, Generated, None, None), Ok(ReceivedOn::Loose));
        assert_eq!(
            on(required, Generated, None, None),
            Ok(ReceivedOn::NewPallet)
        );
        assert!(on(some, Generated, None, Some("P1")).is_err());
        assert_eq!(on(some, Manual, Some("P1"), Some("X")), pallet("X"));
        assert!(on(some, Manual, Some("P1"), None).is_err());
        assert_eq!(on(some, Manual, None, None), Ok(ReceivedOn::Loose));
        assert!(on(PalletUse::None, Manual, None, Some("X")).is_err());
    }
}
