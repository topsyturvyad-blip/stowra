use serde::{Deserialize, Serialize};

use crate::{Cells, Error, WarehouseSettings, text};

/// The shape of a location code, e.g. zone-column-level-position: `A-01-00-1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocationTemplate {
    pub separator: char,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Segment {
    pub part: Part,
    /// Exact number of characters.
    pub width: usize,
}

/// Zone and aisle are letters and digits; the others are numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Zone,
    Aisle,
    Column,
    Level,
    Position,
}

impl Default for LocationTemplate {
    fn default() -> Self {
        let segment = |part, width| Segment { part, width };
        Self {
            separator: '-',
            segments: vec![
                segment(Part::Zone, 1),
                segment(Part::Column, 2),
                segment(Part::Level, 2),
                segment(Part::Position, 1),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocationKind {
    Storage,
    Receiving,
    Shipping,
    Wrapping,
    Packing,
    Returns,
    Lost,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct LocationParts {
    pub zone: Option<String>,
    pub aisle: Option<String>,
    pub column: Option<u32>,
    pub level: Option<u32>,
    pub position: Option<u32>,
}

/// What a location code means in a given warehouse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ResolvedLocation {
    pub code: String,
    pub kind: LocationKind,
    /// `None` for named locations such as RECEIVING.
    pub parts: Option<LocationParts>,
}

impl LocationTemplate {
    pub fn validate(&self) -> Result<(), Error> {
        let problem = if !self.separator.is_ascii_punctuation() {
            "separator must be a punctuation character"
        } else if self.segments.is_empty() {
            "needs at least one segment"
        } else if (1..self.segments.len()).any(|i| {
            let part = self.segments[i].part;
            self.segments[..i].iter().any(|s| s.part == part)
        }) {
            "each part can be used only once"
        } else if self.segments.iter().any(|s| !(1..=9).contains(&s.width)) {
            "segment width must be 1 to 9"
        } else {
            return Ok(());
        };
        Err(Error::InvalidSetting {
            setting: "location_template",
            problem,
        })
    }

    /// The code of the same shelf's place number `position`.
    pub fn at_position(&self, code: &str, position: u32) -> String {
        let mut values: Vec<String> = code.split(self.separator).map(str::to_owned).collect();
        for (value, segment) in values.iter_mut().zip(&self.segments) {
            if segment.part == Part::Position {
                *value = format!("{position:0width$}", width = segment.width);
            }
        }
        values.join(&self.separator.to_string())
    }

    /// `code` must already be trimmed and upper case.
    fn parse(&self, code: &str) -> Result<LocationParts, String> {
        let values: Vec<&str> = code.split(self.separator).collect();
        if values.len() != self.segments.len() {
            return Err(format!(
                "expected {} parts separated by {}",
                self.segments.len(),
                self.separator
            ));
        }
        let mut parts = LocationParts::default();
        for (value, segment) in values.into_iter().zip(&self.segments) {
            let Segment { part, width } = *segment;
            let numeric = !matches!(part, Part::Zone | Part::Aisle);
            let allowed = |c: char| c.is_ascii_digit() || (!numeric && c.is_ascii_uppercase());
            if value.len() != width || !value.chars().all(allowed) {
                let what = if numeric {
                    "digits"
                } else {
                    "Latin letters or digits"
                };
                return Err(format!("{part:?} must be {width} {what}").to_lowercase());
            }
            match part {
                Part::Zone => parts.zone = Some(value.to_owned()),
                Part::Aisle => parts.aisle = Some(value.to_owned()),
                Part::Column => parts.column = value.parse().ok(),
                Part::Level => parts.level = value.parse().ok(),
                Part::Position => parts.position = value.parse().ok(),
            }
        }
        Ok(parts)
    }
}

impl Cells {
    fn contains(&self, parts: &LocationParts) -> bool {
        let text = |want: &Option<String>, have: &Option<String>| match (want, have) {
            (None, _) => true,
            (Some(want), Some(have)) => want.eq_ignore_ascii_case(have),
            (Some(_), None) => false,
        };
        text(&self.zone, &parts.zone)
            && text(&self.aisle, &parts.aisle)
            && (self.column.is_none() || self.column == parts.column)
            && (self.level.is_none() || self.level == parts.level)
    }
}

impl WarehouseSettings {
    /// Reads a scanned or typed location code and checks that such a place can
    /// exist in this warehouse. Case and surrounding spaces do not matter.
    pub fn resolve(&self, code: &str) -> Result<ResolvedLocation, Error> {
        let code = text::required("location code", code)?.to_uppercase();
        let kind_of_zone = |name: &str| {
            let zone = self
                .zones
                .iter()
                .find(|z| z.code.trim().eq_ignore_ascii_case(name));
            zone.map(|z| z.kind)
        };
        let named = if self.lost_stock_location.trim().eq_ignore_ascii_case(&code) {
            Some(LocationKind::Lost)
        } else {
            kind_of_zone(&code)
        };
        if let Some(kind) = named {
            return Ok(ResolvedLocation {
                code,
                kind,
                parts: None,
            });
        }

        let checked = self
            .location_template
            .parse(&code)
            .and_then(|parts| self.check_parts(&parts).map(|()| parts));
        match checked {
            Ok(parts) => Ok(ResolvedLocation {
                kind: parts
                    .zone
                    .as_deref()
                    .and_then(kind_of_zone)
                    .unwrap_or(LocationKind::Storage),
                code,
                parts: Some(parts),
            }),
            Err(problem) => Err(Error::InvalidLocation {
                location: code,
                problem,
            }),
        }
    }

    fn check_parts(&self, parts: &LocationParts) -> Result<(), String> {
        if parts.level.is_some_and(|l| l % self.level_step != 0) {
            return Err(format!("level must be a multiple of {}", self.level_step));
        }
        if self.passages.iter().any(|cells| cells.contains(parts)) {
            return Err("this is a passage".into());
        }
        let exception = self
            .places_per_level
            .exceptions
            .iter()
            .find(|e| e.at.contains(parts))
            .map(|e| e.places);
        let places = exception
            .or(self.places_per_level.default)
            .unwrap_or(u32::MAX);
        if parts.position.is_some_and(|p| p == 0 || p > places) {
            return Err(match places {
                u32::MAX => "positions start at 1".into(),
                0 => "this level has no places".into(),
                _ => format!("position must be 1 to {places}"),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PlacesException, PlacesPerLevel, Zone};

    fn problem(settings: &WarehouseSettings, code: &str) -> String {
        match settings.resolve(code) {
            Err(Error::InvalidLocation { problem, .. }) => problem,
            other => panic!("{code}: expected an invalid location, got {other:?}"),
        }
    }

    #[test]
    fn default_template_with_level_step_10() {
        let settings = WarehouseSettings::default();
        let location = settings.resolve("A-01-00-1").unwrap();
        assert_eq!(location.kind, LocationKind::Storage);
        assert_eq!(
            location.parts.unwrap(),
            LocationParts {
                zone: Some("A".into()),
                aisle: None,
                column: Some(1),
                level: Some(0),
                position: Some(1),
            }
        );
        assert_eq!(
            problem(&settings, "A-01-05-1"),
            "level must be a multiple of 10"
        );
        assert!(settings.resolve("A-01-20-1").is_ok());
    }

    #[test]
    fn typed_codes_are_tidied_and_malformed_ones_refused() {
        let settings = WarehouseSettings::default();
        assert_eq!(settings.resolve(" a-01-10-2 ").unwrap().code, "A-01-10-2");
        // The last one is a Cyrillic A.
        for bad in [
            "A-1-00-1",
            "A-01-00",
            "A-01-00-1-1",
            "A-0X-00-1",
            "A-01-00-0",
            "А-01-00-1",
        ] {
            problem(&settings, bad);
        }
        assert!(settings.resolve("  ").is_err());
    }

    #[test]
    fn neighbouring_places() {
        let template = LocationTemplate::default();
        assert_eq!(template.at_position("A-01-00-1", 2), "A-01-00-2");
    }

    #[test]
    fn template_with_aisle_and_other_separator() {
        let settings: WarehouseSettings = serde_json::from_str(
            r#"{"level_step": 1, "location_template": {"separator": ".", "segments": [
                {"part": "aisle", "width": 2}, {"part": "column", "width": 3},
                {"part": "level", "width": 1}]}}"#,
        )
        .unwrap();
        settings.validate().unwrap();
        let parts = settings.resolve("b7.012.3").unwrap().parts.unwrap();
        assert_eq!(parts.aisle.as_deref(), Some("B7"));
        assert_eq!((parts.column, parts.level), (Some(12), Some(3)));
    }

    #[test]
    fn places_passages_and_zones() {
        let settings = WarehouseSettings {
            places_per_level: PlacesPerLevel {
                default: Some(3),
                exceptions: vec![PlacesException {
                    at: Cells {
                        column: Some(9),
                        ..Default::default()
                    },
                    places: 2,
                }],
            },
            passages: vec![Cells {
                zone: Some("A".into()),
                column: Some(5),
                level: Some(0),
                ..Default::default()
            }],
            zones: vec![
                Zone {
                    code: "R".into(),
                    kind: LocationKind::Receiving,
                },
                Zone {
                    code: "PACK 1".into(),
                    kind: LocationKind::Packing,
                },
            ],
            ..Default::default()
        };
        settings.validate().unwrap();
        assert!(settings.resolve("A-01-00-3").is_ok());
        assert_eq!(problem(&settings, "A-01-00-4"), "position must be 1 to 3");
        assert_eq!(problem(&settings, "A-09-00-3"), "position must be 1 to 2");
        assert_eq!(problem(&settings, "A-05-00-1"), "this is a passage");
        assert!(settings.resolve("A-05-10-1").is_ok());
        assert!(settings.resolve("B-05-00-1").is_ok());

        let kind = |code| settings.resolve(code).unwrap().kind;
        assert_eq!(kind("R-01-00-1"), LocationKind::Receiving);
        assert_eq!(kind("pack 1"), LocationKind::Packing);
        assert_eq!(kind("lost"), LocationKind::Lost);
    }

    #[test]
    fn broken_warehouse_settings_are_refused() {
        for bad in [
            r#"{"level_step": 0}"#,
            r#"{"location_template": {"separator": "A", "segments": [{"part": "zone", "width": 1}]}}"#,
            r#"{"location_template": {"separator": "-", "segments": []}}"#,
            r#"{"location_template": {"separator": "-", "segments": [{"part": "zone", "width": 0}]}}"#,
            r#"{"location_template": {"separator": "-", "segments": [{"part": "zone", "width": 1}, {"part": "zone", "width": 1}]}}"#,
            r#"{"passages": [{}]}"#,
            r#"{"zones": [{"code": "lost", "kind": "returns"}]}"#,
            r#"{"lost_stock_location": " "}"#,
            r#"{"pallet_sizes": [{"name": "EUR", "places": 0}]}"#,
        ] {
            let settings: WarehouseSettings = serde_json::from_str(bad).unwrap();
            assert!(settings.validate().is_err(), "{bad}");
        }
        assert!(
            serde_json::from_str::<WarehouseSettings>(r#"{"time_zone": "Mars/Base"}"#).is_err()
        );
    }
}
