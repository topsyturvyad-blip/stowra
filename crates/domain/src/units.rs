use serde::{Deserialize, Serialize};

use crate::{Error, Quantity, StockOwnerSettings, Units, text};

/// A way a material is packed, e.g. a box of 12. Stock is always in pieces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub code: String,
    pub pieces: i64,
}

/// So many of one unit; `unit` is empty for single pieces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Packs {
    pub count: i64,
    pub unit: Option<String>,
}

impl StockOwnerSettings {
    /// Tidies the units of a material and puts the largest first.
    pub fn check_units(&self, units: &[Unit]) -> Result<Vec<Unit>, Error> {
        if self.units == Units::PiecesOnly && !units.is_empty() {
            return Err(Error::NotUsed { field: "units" });
        }
        let mut tidy: Vec<Unit> = vec![];
        for unit in units {
            let code = text::required("unit", &unit.code)?.to_uppercase();
            let pieces = Quantity::new(unit.pieces)?.get();
            if tidy.iter().any(|other| other.code == code) {
                return Err(Error::NotPossible {
                    problem: "each unit can be listed only once",
                });
            }
            tidy.push(Unit { code, pieces });
        }
        tidy.sort_by_key(|unit| std::cmp::Reverse(unit.pieces));
        Ok(tidy)
    }

    /// The unit a quantity is given in, as typed; `None` for pieces.
    pub(crate) fn clean_unit(&self, unit: Option<&str>) -> Result<Option<String>, Error> {
        let unit = text::optional_upper("unit", unit.unwrap_or_default())?;
        if unit.is_some() && self.units == Units::PiecesOnly {
            return Err(Error::NotUsed { field: "unit" });
        }
        Ok(unit)
    }

    /// How an operator takes `quantity` pieces with the fewest grips.
    pub fn in_packs(&self, quantity: i64, units: &[Unit]) -> Vec<Packs> {
        let mut left = quantity;
        let mut packs = vec![];
        if self.units == Units::Packs {
            for unit in units.iter().filter(|unit| unit.pieces <= quantity) {
                if left >= unit.pieces {
                    packs.push(Packs {
                        count: left / unit.pieces,
                        unit: Some(unit.code.clone()),
                    });
                    left %= unit.pieces;
                }
            }
        }
        if left > 0 {
            packs.push(Packs {
                count: left,
                unit: None,
            });
        }
        packs
    }
}

/// `quantity` of `unit` in pieces.
pub fn in_pieces(quantity: i64, unit: Option<&str>, units: &[Unit]) -> Result<i64, Error> {
    let pieces = match unit {
        None => 1,
        Some(code) => {
            let unit = units.iter().find(|unit| unit.code == code);
            unit.ok_or_else(|| Error::UnknownUnit { unit: code.into() })?
                .pieces
        }
    };
    Ok(Quantity::new(quantity.saturating_mul(pieces))?.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_there_and_back() {
        let settings = StockOwnerSettings {
            units: Units::Packs,
            ..Default::default()
        };
        let unit = |code: &str, pieces| Unit {
            code: code.into(),
            pieces,
        };
        let units = settings
            .check_units(&[unit("box", 12), unit("pallet", 240)])
            .unwrap();
        assert_eq!(units[0], unit("PALLET", 240));
        assert_eq!(in_pieces(3, Some("BOX"), &units), Ok(36));
        assert_eq!(in_pieces(3, None, &units), Ok(3));
        assert!(in_pieces(3, Some("BAG"), &units).is_err());
        assert!(in_pieces(i64::MAX, Some("BOX"), &units).is_err());
        let packs: Vec<_> = settings
            .in_packs(29, &units)
            .into_iter()
            .map(|p| (p.count, p.unit))
            .collect();
        assert_eq!(packs, [(2, Some("BOX".into())), (5, None)]);
        assert_eq!(StockOwnerSettings::default().in_packs(29, &units).len(), 1);
        assert!(settings.check_units(&[unit("a", 1), unit("A", 2)]).is_err());
        assert!(settings.check_units(&[unit("a", 0)]).is_err());
        let pieces_only = StockOwnerSettings::default();
        assert!(pieces_only.check_units(&units).is_err());
    }
}
