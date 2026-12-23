use serde::{Deserialize, Serialize};

use crate::{DeliveryColumns, Error, Item, ProcessSteps, text};

/// How one stock owner's goods are handled. Omitted fields take their default;
/// unknown fields are refused, so a typo never silently does nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StockOwnerSettings {
    pub pallets: PalletUse,
    pub pallet_number_source: PalletNumberSource,
    pub serials: SerialTracking,
    pub serials_scanned_by: SerialScanner,
    pub batches: BatchTracking,
    pub expiry: ExpiryTracking,
    pub units: Units,
    pub reserve_at: ReserveAt,
    /// Tried in this order.
    pub pick_strategy: Vec<PickRule>,
    pub partial_issue: bool,
    pub labels: bool,
    pub wrapping: bool,
    pub material_code: MaterialCodeRules,
    pub delivery_columns: DeliveryColumns,
    pub process: ProcessSteps,
}

impl Default for StockOwnerSettings {
    fn default() -> Self {
        Self {
            pallets: PalletUse::default(),
            pallet_number_source: PalletNumberSource::default(),
            serials: SerialTracking::default(),
            serials_scanned_by: SerialScanner::default(),
            batches: BatchTracking::default(),
            expiry: ExpiryTracking::default(),
            units: Units::default(),
            reserve_at: ReserveAt::default(),
            pick_strategy: vec![PickRule::ExactQuantity, PickRule::LowestLevel],
            partial_issue: false,
            labels: false,
            wrapping: false,
            material_code: MaterialCodeRules::default(),
            delivery_columns: DeliveryColumns::default(),
            process: ProcessSteps::default(),
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PalletUse {
    None,
    #[default]
    Optional,
    Required,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PalletNumberSource {
    Delivery,
    Generated,
    #[default]
    Manual,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SerialTracking {
    #[default]
    No,
    Optional,
    RequiredAtIssue,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SerialScanner {
    #[default]
    Operator,
    Admin,
    Both,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BatchTracking {
    #[default]
    No,
    Yes,
    /// The ordered batch only, never another one in its place.
    ExactNoSubstitution,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ExpiryTracking {
    #[default]
    No,
    /// First expired, first out.
    Fefo,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Units {
    #[default]
    PiecesOnly,
    Packs,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReserveAt {
    #[default]
    OrderImport,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PickRule {
    ExactQuantity,
    LowestLevel,
    WholePallet,
    SmallestCoveringPallet,
}

/// Turns the many ways a material code is typed into one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MaterialCodeRules {
    pub uppercase: bool,
    /// Every character listed here is dropped, e.g. `" -."`.
    pub remove_characters: String,
    pub strip_leading_zeros: bool,
}

impl Default for MaterialCodeRules {
    fn default() -> Self {
        Self {
            uppercase: true,
            remove_characters: String::new(),
            strip_leading_zeros: false,
        }
    }
}

impl MaterialCodeRules {
    pub fn normalize(&self, code: &str) -> Result<String, Error> {
        let mut code = text::required("material code", code)?;
        code.retain(|c| !self.remove_characters.contains(c));
        if self.uppercase {
            code = code.to_uppercase();
        }
        if self.strip_leading_zeros {
            code = code.trim_start_matches('0').to_owned();
        }
        text::required("material code", &code)
    }
}

/// The pallet goods arrive on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArriveOn {
    Pallet(String),
    /// A new pallet, which needs a number.
    NewPallet,
    Loose,
}

impl StockOwnerSettings {
    /// A whole pallet keeps its number. Goods taken off one become loose, or
    /// get a new pallet when this owner keeps everything on pallets.
    pub fn arrive_on(
        &self,
        from: Option<&str>,
        whole: bool,
        chosen: Option<&str>,
    ) -> Result<ArriveOn, Error> {
        match (chosen, from) {
            (Some(_), _) if self.pallets == PalletUse::None && chosen != from => {
                Err(Error::NotUsed { field: "to_hu" })
            }
            (Some(hu), _) => Ok(ArriveOn::Pallet(hu.to_owned())),
            (None, Some(hu)) if whole => Ok(ArriveOn::Pallet(hu.to_owned())),
            (None, Some(_)) if self.pallets == PalletUse::Required => Ok(ArriveOn::NewPallet),
            (None, _) => Ok(ArriveOn::Loose),
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        let rules = &self.pick_strategy;
        let repeated = (1..rules.len()).any(|i| rules[..i].contains(&rules[i]));
        if rules.is_empty() || repeated {
            return Err(Error::InvalidSetting {
                setting: "pick_strategy",
                problem: "list at least one rule, each only once",
            });
        }
        Ok(())
    }

    /// Goods entering the warehouse must carry exactly the data this owner
    /// tracks. Checked on receipt only: stock already inside stays movable
    /// after the settings change.
    pub fn check_received(&self, item: &Item) -> Result<(), Error> {
        let pallet = match self.pallets {
            PalletUse::None => Some(false),
            PalletUse::Optional => None,
            PalletUse::Required => Some(true),
        };
        let expected = [
            ("hu", item.hu.is_some(), pallet),
            (
                "batch",
                item.batch.is_some(),
                Some(self.batches != BatchTracking::No),
            ),
            (
                "expiry",
                item.expiry.is_some(),
                Some(self.expiry != ExpiryTracking::No),
            ),
        ];
        for (field, present, needed) in expected {
            match (needed, present) {
                (Some(true), false) => return Err(Error::Required { field }),
                (Some(false), true) => return Err(Error::NotUsed { field }),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MaterialId, StockOwnerId};

    #[test]
    fn omitted_settings_take_defaults_and_typos_are_refused() {
        let settings: StockOwnerSettings =
            serde_json::from_str(r#"{"pallets":"required"}"#).unwrap();
        assert_eq!(
            settings,
            StockOwnerSettings {
                pallets: PalletUse::Required,
                ..Default::default()
            }
        );
        assert!(serde_json::from_str::<StockOwnerSettings>(r#"{"palets":"required"}"#).is_err());
    }

    #[test]
    fn pick_strategy_lists_each_rule_once() {
        for bad in [vec![], vec![PickRule::WholePallet, PickRule::WholePallet]] {
            let settings = StockOwnerSettings {
                pick_strategy: bad,
                ..Default::default()
            };
            assert!(settings.validate().is_err());
        }
        assert!(StockOwnerSettings::default().validate().is_ok());
    }

    #[test]
    fn material_codes_are_normalized() {
        let rules = MaterialCodeRules {
            uppercase: true,
            remove_characters: " -".into(),
            strip_leading_zeros: true,
        };
        assert_eq!(rules.normalize(" 00ab-12 3 ").unwrap(), "AB123");
        assert!(rules.normalize("0-0").is_err());
        assert_eq!(
            MaterialCodeRules::default().normalize("00ab-1").unwrap(),
            "00AB-1"
        );
    }

    #[test]
    fn goods_taken_off_a_pallet() {
        let with = |pallets| StockOwnerSettings {
            pallets,
            ..Default::default()
        };
        let optional = with(PalletUse::Optional);
        let p1 = Ok(ArriveOn::Pallet("P1".into()));
        assert_eq!(optional.arrive_on(Some("P1"), true, None), p1);
        assert_eq!(optional.arrive_on(Some("P2"), false, Some("P1")), p1);
        assert_eq!(
            optional.arrive_on(Some("P1"), false, None),
            Ok(ArriveOn::Loose)
        );
        let required = with(PalletUse::Required);
        assert_eq!(
            required.arrive_on(Some("P1"), false, None),
            Ok(ArriveOn::NewPallet)
        );
        assert!(
            with(PalletUse::None)
                .arrive_on(None, false, Some("P1"))
                .is_err()
        );
    }

    #[test]
    fn receipt_carries_what_the_owner_tracks() {
        let item =
            |hu, batch| Item::new(StockOwnerId::new(), MaterialId::new(), hu, batch, None).unwrap();
        let settings = StockOwnerSettings {
            pallets: PalletUse::Required,
            batches: BatchTracking::Yes,
            ..Default::default()
        };
        assert!(settings.check_received(&item("P1", "B1")).is_ok());
        assert_eq!(
            settings.check_received(&item(" ", "B1")),
            Err(Error::Required { field: "hu" })
        );
        assert_eq!(
            settings.check_received(&item("P1", "")),
            Err(Error::Required { field: "batch" })
        );
        assert_eq!(
            StockOwnerSettings::default().check_received(&item("P1", "B1")),
            Err(Error::NotUsed { field: "batch" })
        );
    }
}
