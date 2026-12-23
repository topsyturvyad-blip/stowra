use std::cmp::Reverse;

use chrono::NaiveDate;

use crate::{BatchTracking, Error, ExpiryTracking, PickRule, StockOwnerSettings};

/// A stock line an order could be served from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidate {
    pub location_code: String,
    /// `None` for named locations such as RECEIVING.
    pub level: Option<u32>,
    /// On the lost-stock location: used only when nothing else is left.
    pub lost: bool,
    pub hu: Option<String>,
    /// The line is all there is on its pallet, and none of it is promised.
    pub whole_pallet: bool,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
    /// Pieces not promised to anybody.
    pub free: i64,
}

impl StockOwnerSettings {
    /// May goods with this batch and expiry serve an order for `wanted_batch`?
    pub fn check_suits(
        &self,
        wanted_batch: Option<&str>,
        batch: Option<&str>,
        expiry: Option<NaiveDate>,
        today: NaiveDate,
    ) -> Result<(), Error> {
        if self.batches == BatchTracking::ExactNoSubstitution
            && wanted_batch.is_some()
            && wanted_batch != batch
        {
            return Err(Error::WrongBatch);
        }
        if expiry.is_some_and(|date| date < today) {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// Chooses where to take `wanted` pieces from: `(candidate index, pieces)`.
    /// `Err` tells how many pieces suit the order when they are too few.
    ///
    /// Lost stock comes last, the ordered batch before any other, and with FEFO
    /// the earliest expiry first. Among equals each rule of `pick_strategy`, in
    /// its order, narrows the choice; a rule that fits nothing is skipped.
    pub fn plan_picks(
        &self,
        wanted: i64,
        wanted_batch: Option<&str>,
        today: NaiveDate,
        candidates: &[Candidate],
    ) -> Result<Vec<(usize, i64)>, i64> {
        let mut left: Vec<(usize, &Candidate)> = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.free > 0
                    && self
                        .check_suits(wanted_batch, c.batch.as_deref(), c.expiry, today)
                        .is_ok()
            })
            .collect();
        let available: i64 = left.iter().map(|(_, c)| c.free).sum();
        if available < wanted {
            return Err(available);
        }

        let urgency = |c: &Candidate| {
            let other_batch = wanted_batch.is_some() && wanted_batch != c.batch.as_deref();
            let expiry = match self.expiry {
                ExpiryTracking::Fefo => c.expiry.unwrap_or(NaiveDate::MAX),
                ExpiryTracking::No => NaiveDate::MAX,
            };
            (c.lost, other_batch, expiry)
        };
        let mut plan = vec![];
        let mut missing = wanted;
        while missing > 0 {
            let Some(first) = left.iter().map(|(_, c)| urgency(c)).min() else {
                break;
            };
            let mut choice = left.clone();
            choice.retain(|(_, c)| urgency(c) == first);
            for rule in &self.pick_strategy {
                let fitting = rule.narrow(&choice, missing);
                if !fitting.is_empty() {
                    choice = fitting;
                }
            }
            // Still equal: the fewest stops, then the order of the codes.
            let best = choice.into_iter().min_by_key(|(_, c)| {
                (
                    Reverse(c.free.min(missing)),
                    c.level.unwrap_or(u32::MAX),
                    &c.location_code,
                    &c.hu,
                )
            });
            let Some((index, candidate)) = best else {
                break;
            };
            let take = candidate.free.min(missing);
            plan.push((index, take));
            missing -= take;
            left.retain(|(i, _)| *i != index);
        }
        Ok(plan)
    }
}

impl PickRule {
    fn narrow<'a>(
        self,
        choice: &[(usize, &'a Candidate)],
        missing: i64,
    ) -> Vec<(usize, &'a Candidate)> {
        let level = |c: &Candidate| c.level.unwrap_or(u32::MAX);
        let covers = |c: &Candidate| c.hu.is_some() && c.free >= missing;
        let lowest = choice.iter().map(|(_, c)| level(c)).min();
        let smallest = choice
            .iter()
            .filter(|(_, c)| covers(c))
            .map(|(_, c)| c.free)
            .min();
        let fits = |c: &Candidate| match self {
            Self::ExactQuantity => c.free == missing,
            Self::LowestLevel => Some(level(c)) == lowest,
            Self::WholePallet => c.whole_pallet && c.free <= missing,
            Self::SmallestCoveringPallet => covers(c) && Some(c.free) == smallest,
        };
        choice.iter().filter(|(_, c)| fits(c)).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2030, 1, day).unwrap()
    }

    fn pallet(level: u32, hu: &str, free: i64) -> Candidate {
        Candidate {
            location_code: format!("A-01-{level:02}-1"),
            level: Some(level),
            hu: Some(hu.into()),
            whole_pallet: true,
            free,
            ..Default::default()
        }
    }

    fn strategy(rules: &[PickRule]) -> StockOwnerSettings {
        StockOwnerSettings {
            pick_strategy: rules.to_vec(),
            ..Default::default()
        }
    }

    fn plan(settings: &StockOwnerSettings, wanted: i64, from: &[Candidate]) -> Vec<(usize, i64)> {
        settings.plan_picks(wanted, None, day(1), from).unwrap()
    }

    #[test]
    fn each_rule_chooses_its_own_way() {
        use PickRule::*;
        let stock = [
            pallet(0, "P1", 100),
            pallet(10, "P2", 30),
            pallet(20, "P3", 40),
            pallet(30, "P4", 60),
        ];
        let first = |rule, wanted| plan(&strategy(&[rule]), wanted, &stock)[0];
        assert_eq!(first(ExactQuantity, 40), (2, 40));
        assert_eq!(first(LowestLevel, 40), (0, 40));
        assert_eq!(first(SmallestCoveringPallet, 35), (2, 35));
        // Whole pallets that fit into 90 are 60, then 30; P1 stays untouched.
        assert_eq!(
            plan(&strategy(&[WholePallet]), 90, &stock),
            vec![(3, 60), (1, 30)]
        );
    }

    #[test]
    fn the_order_of_the_rules_decides() {
        use PickRule::*;
        let stock = [
            pallet(0, "P1", 100),
            pallet(20, "P2", 40),
            pallet(10, "P3", 40),
        ];
        let choose = |rules: &[PickRule], wanted| plan(&strategy(rules), wanted, &stock);
        assert_eq!(choose(&[ExactQuantity, LowestLevel], 40), vec![(2, 40)]);
        assert_eq!(choose(&[LowestLevel, ExactQuantity], 40), vec![(0, 40)]);
        // Nothing is exactly 50, so the next rule decides.
        assert_eq!(choose(&[ExactQuantity, LowestLevel], 50), vec![(0, 50)]);
    }

    #[test]
    fn a_shared_or_promised_pallet_is_not_whole() {
        let mut shared = pallet(0, "P1", 10);
        shared.whole_pallet = false;
        let stock = [shared, pallet(10, "P2", 10)];
        let settings = strategy(&[PickRule::WholePallet]);
        assert_eq!(plan(&settings, 10, &stock), vec![(1, 10)]);
    }

    #[test]
    fn lost_stock_is_the_last_resort() {
        let lost = Candidate {
            lost: true,
            free: 5,
            ..Default::default()
        };
        let stock = [lost, pallet(90, "P1", 5)];
        let settings = strategy(&[PickRule::ExactQuantity, PickRule::LowestLevel]);
        assert_eq!(plan(&settings, 5, &stock), vec![(1, 5)]);
        assert_eq!(plan(&settings, 7, &stock), vec![(1, 5), (0, 2)]);
        assert_eq!(settings.plan_picks(11, None, day(1), &stock), Err(10));
    }

    #[test]
    fn ordered_batch_is_exact_or_only_preferred() {
        let batch = |name: &str, free| Candidate {
            batch: Some(name.into()),
            free,
            ..Default::default()
        };
        let stock = [batch("B1", 50), batch("B2", 5)];
        let with = |batches| StockOwnerSettings {
            batches,
            ..Default::default()
        };
        let ask = |batches, wanted| with(batches).plan_picks(wanted, Some("B2"), day(1), &stock);
        assert_eq!(ask(BatchTracking::ExactNoSubstitution, 5), Ok(vec![(1, 5)]));
        assert_eq!(ask(BatchTracking::ExactNoSubstitution, 6), Err(5));
        assert_eq!(ask(BatchTracking::Yes, 6), Ok(vec![(1, 5), (0, 1)]));
    }

    #[test]
    fn fefo_beats_the_strategy_and_expired_goods_stay() {
        let expiring = |on, free| Candidate {
            expiry: Some(day(on)),
            free,
            ..Default::default()
        };
        let stock = [expiring(20, 5), expiring(10, 9), expiring(4, 5)];
        let settings = StockOwnerSettings {
            expiry: ExpiryTracking::Fefo,
            ..strategy(&[PickRule::ExactQuantity])
        };
        let ask = |wanted| settings.plan_picks(wanted, None, day(5), &stock);
        assert_eq!(ask(5), Ok(vec![(1, 5)]));
        assert_eq!(ask(15), Err(14));
    }
}
