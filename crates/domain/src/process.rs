use serde::{Deserialize, Serialize};

use crate::{Error, StockOwnerSettings};

/// Which steps this stock owner's goods go through. Labels and wrapping are
/// switched by `labels` and `wrapping` of [`StockOwnerSettings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ProcessSteps {
    /// Deliveries are announced. Without it goods are only received directly.
    pub advance_notice: bool,
    /// Goods stop in a receiving zone first. Without it they are received
    /// straight onto their place.
    pub putaway: bool,
    pub picking: PickingMode,
    /// Goods collected for a wave are split by order. Without it they count as
    /// split when they are collected.
    pub distribution: bool,
    pub packing: bool,
    /// The issue is also booked in the owner's own system.
    pub external_issue: bool,
    pub delivery_note: bool,
    pub loading: bool,
}

impl Default for ProcessSteps {
    fn default() -> Self {
        Self {
            advance_notice: true,
            putaway: true,
            picking: PickingMode::default(),
            distribution: true,
            packing: false,
            external_issue: false,
            delivery_note: true,
            loading: false,
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PickingMode {
    /// Each order by itself.
    Order,
    /// Only orders that are in a wave.
    Wave,
    #[default]
    Both,
}

/// What happens to picked goods before they leave, in this order.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Packing,
    ExternalIssue,
    Wrapping,
    Loading,
}

impl Step {
    pub const ALL: [Self; 4] = [
        Self::Packing,
        Self::ExternalIssue,
        Self::Wrapping,
        Self::Loading,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Packing => "packing",
            Self::ExternalIssue => "external_issue",
            Self::Wrapping => "wrapping",
            Self::Loading => "loading",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.name() == name)
    }
}

impl StockOwnerSettings {
    pub fn uses(&self, step: Step) -> bool {
        match step {
            Step::Packing => self.process.packing,
            Step::ExternalIssue => self.process.external_issue,
            Step::Wrapping => self.wrapping,
            Step::Loading => self.process.loading,
        }
    }

    /// The first step still to do, or `None` when the goods may leave.
    pub fn next_step(&self, done: &[Step]) -> Option<Step> {
        Step::ALL
            .into_iter()
            .find(|step| self.uses(*step) && !done.contains(step))
    }

    /// May `step` be done now?
    pub fn check_step(&self, step: Step, done: &[Step]) -> Result<(), Error> {
        if !self.uses(step) {
            return Err(Error::NotUsed { field: step.name() });
        }
        match self.next_step(done) {
            Some(first) if first < step => Err(Error::StepMissing { step: first }),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_go_in_order_and_unused_ones_are_skipped() {
        let settings = StockOwnerSettings {
            wrapping: true,
            process: ProcessSteps {
                packing: true,
                loading: true,
                ..Default::default()
            },
            ..Default::default()
        };
        use Step::*;
        assert_eq!(settings.check_step(Packing, &[]), Ok(()));
        assert_eq!(
            settings.check_step(Loading, &[Packing]),
            Err(Error::StepMissing { step: Wrapping })
        );
        assert!(settings.check_step(ExternalIssue, &[Packing]).is_err());
        assert_eq!(settings.next_step(&[Packing, Wrapping, Loading]), None);
        assert_eq!(StockOwnerSettings::default().next_step(&[]), None);
    }
}
