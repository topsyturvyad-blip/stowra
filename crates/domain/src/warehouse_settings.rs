use chrono::NaiveTime;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::{Error, LocationKind, LocationTemplate, Norm};

/// How one warehouse is laid out and works. Same defaults policy as
/// [`crate::StockOwnerSettings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WarehouseSettings {
    pub location_template: LocationTemplate,
    /// Levels are multiples of this: 10 gives 00, 10, 20...
    pub level_step: u32,
    pub places_per_level: PlacesPerLevel,
    /// Cells where people and trucks pass, so nothing is stored there.
    pub passages: Vec<Cells>,
    pub zones: Vec<Zone>,
    pub lost_stock_location: String,
    pub location_entry: LocationEntry,
    pub pallet_sizes: Vec<PalletSize>,
    pub shifts: Vec<Shift>,
    /// An IANA name, e.g. `Europe/Sofia`.
    #[schemars(with = "String")]
    pub time_zone: Tz,
    /// How long each kind of work should take. Work without a norm is shown,
    /// but not measured.
    pub norms: Vec<Norm>,
    /// Records further apart than this have a pause between them.
    pub record_gap_minutes: u32,
}

impl Default for WarehouseSettings {
    fn default() -> Self {
        let zone = |code: &str, kind| Zone {
            code: code.into(),
            kind,
        };
        Self {
            location_template: LocationTemplate::default(),
            level_step: 10,
            places_per_level: PlacesPerLevel::default(),
            passages: vec![],
            zones: vec![
                zone("RECEIVING", LocationKind::Receiving),
                zone("SHIPPING", LocationKind::Shipping),
            ],
            lost_stock_location: "LOST".into(),
            location_entry: LocationEntry::default(),
            pallet_sizes: vec![PalletSize {
                name: "EUR".into(),
                places: 1,
            }],
            shifts: vec![],
            time_zone: Tz::UTC,
            norms: vec![],
            record_gap_minutes: 15,
        }
    }
}

/// How many positions a level has; the first matching exception wins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PlacesPerLevel {
    /// `None`: as many as the template can number.
    pub default: Option<u32>,
    pub exceptions: Vec<PlacesException>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlacesException {
    pub at: Cells,
    pub places: u32,
}

/// Selects a group of storage cells; an omitted field matches everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Cells {
    pub zone: Option<String>,
    pub aisle: Option<String>,
    pub column: Option<u32>,
    pub level: Option<u32>,
}

/// `code` is either one named location ("RECEIVING") or a zone of the
/// template ("R", which covers R-01-00-1 and the rest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Zone {
    pub code: String,
    pub kind: LocationKind,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LocationEntry {
    Barcode,
    #[default]
    Typing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PalletSize {
    pub name: String,
    pub places: u32,
}

/// Local times; an end before the start means the shift crosses midnight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Shift {
    pub name: String,
    pub start: NaiveTime,
    pub end: NaiveTime,
    #[serde(default)]
    pub breaks: Vec<Break>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Break {
    pub start: NaiveTime,
    pub end: NaiveTime,
}

impl WarehouseSettings {
    /// The places a pallet of this size takes; an unknown size takes one.
    pub fn places_of(&self, size: Option<&str>) -> u32 {
        let known = self.pallet_sizes.iter();
        let mut known = known.filter(|s| Some(s.name.as_str()) == size);
        known.next().map_or(1, |s| s.places)
    }

    /// With `barcode` a location code has to come from the scanner.
    pub fn check_entry(&self, scanned: bool) -> Result<(), Error> {
        if self.location_entry == LocationEntry::Barcode && !scanned {
            return Err(Error::NotPossible {
                problem: "scan the barcode of the location, typing is switched off",
            });
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), Error> {
        let fail = |setting, problem| Err(Error::InvalidSetting { setting, problem });
        self.location_template.validate()?;
        if self.level_step == 0 {
            return fail("level_step", "must be at least 1");
        }
        let exceptions = self.places_per_level.exceptions.iter().map(|e| &e.at);
        if self
            .passages
            .iter()
            .chain(exceptions)
            .any(|cells| *cells == Cells::default())
        {
            return fail(
                "passages and places_per_level",
                "name at least one of zone, aisle, column, level",
            );
        }
        if self.lost_stock_location.trim().is_empty() {
            return fail("lost_stock_location", "must not be empty");
        }
        for (i, zone) in self.zones.iter().enumerate() {
            if zone.code.trim().is_empty() {
                return fail("zones", "code must not be empty");
            }
            if zone.kind == LocationKind::Lost {
                return fail("zones", "use lost_stock_location for lost stock");
            }
            let mut taken = self.zones[..i].iter().map(|z| &z.code);
            if zone.code.eq_ignore_ascii_case(&self.lost_stock_location)
                || taken.any(|code| zone.code.eq_ignore_ascii_case(code))
            {
                return fail("zones", "each code can be used only once");
            }
        }
        for (i, size) in self.pallet_sizes.iter().enumerate() {
            if !(1..=10).contains(&size.places) {
                return fail("pallet_sizes", "a pallet takes 1 to 10 places");
            }
            if self.pallet_sizes[..i].iter().any(|s| s.name == size.name) {
                return fail("pallet_sizes", "each name can be used only once");
            }
        }
        self.validate_labour()
    }
}
