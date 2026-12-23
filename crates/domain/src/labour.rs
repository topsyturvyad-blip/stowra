use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::{Error, WarehouseSettings};

/// Work that leaves records behind.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    Receipt,
    Move,
    Pick,
    Collect,
    Distribute,
    SerialScan,
    Packing,
    ExternalIssue,
    Wrapping,
    Loading,
    Issue,
    Count,
}

/// How long work should take. One task is one confirmed action, however many
/// pieces and stock lines it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Norm {
    pub work: WorkKind,
    pub seconds_per_task: u32,
    #[serde(default)]
    pub seconds_per_piece: u32,
}

/// One task somebody did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub at: DateTime<Utc>,
    pub work: WorkKind,
    pub pieces: i64,
}

pub type Span = (DateTime<Utc>, DateTime<Utc>);

/// One shift on one day: its working time without the breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingTime {
    pub shift: String,
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Performance {
    /// What the work done should take by the norms.
    pub normed_seconds: i64,
    /// Working time of the shifts in which there is any record. Without shifts
    /// in the settings it is the time with records.
    pub shift_seconds: i64,
    /// Part of the shift that has records: two that follow each other closely
    /// cover the time between them.
    pub recorded_seconds: i64,
    /// Part of the shift written down as other work.
    pub logged_seconds: i64,
    /// Tasks done outside every shift, or in a break. They count as work.
    pub tasks_outside_shifts: i64,
    pub work: Vec<WorkDone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct WorkDone {
    pub work: WorkKind,
    pub tasks: i64,
    pub pieces: i64,
    /// `None`: this work has no norm, so it is not in the total.
    pub normed_seconds: Option<i64>,
}

fn overlap(a: Span, b: Span) -> i64 {
    (a.1.min(b.1) - a.0.max(b.0)).num_seconds().max(0)
}

/// Overlapping and touching spans become one.
fn merge(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort();
    let mut merged: Vec<Span> = vec![];
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.0 <= last.1 => last.1 = last.1.max(span.1),
            _ => merged.push(span),
        }
    }
    merged
}

/// Seconds that are in both; each list is merged.
fn common(a: &[Span], b: &[Span]) -> i64 {
    let (mut i, mut j, mut seconds) = (0, 0, 0);
    while let (Some(first), Some(second)) = (a.get(i), b.get(j)) {
        seconds += overlap(*first, *second);
        if first.1 < second.1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    seconds
}

impl WarehouseSettings {
    /// The shifts that begin on these local days, both included.
    pub fn shifts_between(&self, from: NaiveDate, to: NaiveDate) -> Vec<WorkingTime> {
        let days = from.iter_days().take_while(|day| *day <= to);
        days.flat_map(|day| {
            self.shifts.iter().map(move |shift| {
                let at = |time: NaiveTime| {
                    let next_day = time < shift.start;
                    self.at_local(day + TimeDelta::days(next_day.into()), time)
                };
                let end = match shift.end > shift.start {
                    true => self.at_local(day, shift.end),
                    false => self.at_local(day + TimeDelta::days(1), shift.end),
                };
                let mut spans = vec![];
                let mut start = at(shift.start);
                let mut breaks: Vec<Span> = shift
                    .breaks
                    .iter()
                    .map(|b| (at(b.start), at(b.end)))
                    .collect();
                breaks.sort();
                for (break_start, break_end) in breaks {
                    spans.push((start, break_start.min(end)));
                    start = break_end;
                }
                spans.push((start, end));
                spans.retain(|(start, end)| start < end);
                WorkingTime {
                    shift: shift.name.clone(),
                    spans,
                }
            })
        })
        .collect()
    }

    /// Local midnight.
    pub fn day_start(&self, day: NaiveDate) -> DateTime<Utc> {
        self.at_local(day, NaiveTime::MIN)
    }

    /// When the clock is put forward an hour is missing: its times mean the
    /// same number of minutes after it.
    fn at_local(&self, day: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
        let local = day.and_time(time);
        let found = self.time_zone.from_local_datetime(&local).earliest();
        match found {
            Some(time) => time.to_utc(),
            None => {
                let before = local - TimeDelta::hours(1);
                let before = self.time_zone.from_local_datetime(&before).earliest();
                before.map_or(local.and_utc(), |t| t.to_utc() + TimeDelta::hours(1))
            }
        }
    }

    /// Measures one person's work. `shifts` as of [`Self::shifts_between`];
    /// `until` is now, so that a shift that is still on counts up to now only.
    pub fn measure(
        &self,
        mut records: Vec<Record>,
        logged: Vec<Span>,
        shifts: &[WorkingTime],
        until: DateTime<Utc>,
    ) -> Performance {
        records.sort_by_key(|record| record.at);
        let gap = TimeDelta::minutes(self.record_gap_minutes.into());
        let close = records.windows(2).map(|pair| (pair[0].at, pair[1].at));
        let recorded = merge(close.filter(|(a, b)| *b - *a <= gap).collect());

        let mut result = Performance::default();
        let mut worked: Vec<Span> = vec![];
        let within = |shift: &WorkingTime, at| shift.spans.iter().any(|s| s.0 <= at && at < s.1);
        for shift in shifts {
            if records.iter().any(|record| within(shift, record.at)) {
                worked.extend(&shift.spans);
            }
        }
        result.tasks_outside_shifts = if self.shifts.is_empty() {
            0
        } else {
            let outside = |r: &&Record| !shifts.iter().any(|shift| within(shift, r.at));
            records.iter().filter(outside).count() as i64
        };
        if self.shifts.is_empty() {
            worked.clone_from(&recorded);
        }
        for span in &mut worked {
            span.1 = span.1.min(until);
        }
        worked.retain(|(start, end)| start < end);
        let worked = merge(worked);
        result.shift_seconds = worked.iter().map(|(a, b)| (*b - *a).num_seconds()).sum();
        result.recorded_seconds = common(&recorded, &worked);
        result.logged_seconds = common(&merge(logged), &worked);

        let mut by_kind: BTreeMap<WorkKind, (i64, i64)> = BTreeMap::new();
        for record in &records {
            let done = by_kind.entry(record.work).or_default();
            done.0 += 1;
            done.1 += record.pieces;
        }
        for (work, (tasks, pieces)) in by_kind {
            let norm = self.norms.iter().find(|norm| norm.work == work);
            let normed_seconds = norm.map(|norm| {
                tasks * i64::from(norm.seconds_per_task)
                    + pieces.saturating_mul(norm.seconds_per_piece.into())
            });
            result.normed_seconds += normed_seconds.unwrap_or(0);
            result.work.push(WorkDone {
                work,
                tasks,
                pieces,
                normed_seconds,
            });
        }
        result
    }

    pub(crate) fn validate_labour(&self) -> Result<(), Error> {
        let fail = |setting, problem| Err(Error::InvalidSetting { setting, problem });
        for shift in &self.shifts {
            if shift.start == shift.end {
                return fail("shifts", "a shift cannot start and end at the same time");
            }
            // Minutes since the start of the shift, across midnight too.
            let since = |time: NaiveTime| {
                (time - shift.start)
                    .num_seconds()
                    .rem_euclid(TimeDelta::days(1).num_seconds())
            };
            for pause in &shift.breaks {
                if since(pause.start) >= since(pause.end) || since(pause.end) > since(shift.end) {
                    return fail("shifts", "a break must be inside its shift");
                }
            }
        }
        for (i, norm) in self.norms.iter().enumerate() {
            if self.norms[..i].iter().any(|n| n.work == norm.work) {
                return fail("norms", "each kind of work can have only one norm");
            }
            if norm.seconds_per_task > 86_400 || norm.seconds_per_piece > 86_400 {
                return fail("norms", "a norm is at most a day");
            }
        }
        if !(1..=240).contains(&self.record_gap_minutes) {
            return fail("record_gap_minutes", "must be 1 to 240");
        }
        Ok(())
    }
}

impl Performance {
    /// Time in which measured work was possible.
    pub fn available_seconds(&self) -> i64 {
        self.shift_seconds - self.logged_seconds
    }
}

/// Each person's pace (normed work per available time) in percent of the pace
/// of all in the same role together. `None` when there is nothing to compare.
pub fn percent_of_average(people: &[&Performance]) -> Vec<Option<i64>> {
    let sum = |f: fn(&Performance) -> i64| people.iter().map(|p| i128::from(f(p))).sum::<i128>();
    let normed = sum(|p| p.normed_seconds);
    let available = sum(Performance::available_seconds);
    let percent = |person: &&Performance| {
        let own = i128::from(person.normed_seconds) * available * 100;
        let average = i128::from(person.available_seconds()) * normed;
        (average > 0).then(|| ((own + average / 2) / average) as i64)
    };
    people.iter().map(percent).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(json: &str) -> WarehouseSettings {
        let settings: WarehouseSettings = serde_json::from_str(json).unwrap();
        settings.validate().unwrap();
        settings
    }

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn picks(times: &[&str]) -> Vec<Record> {
        let pick = |time: &&str| Record {
            at: at(time),
            work: WorkKind::Pick,
            pieces: 10,
        };
        times.iter().map(pick).collect()
    }

    const DAY: &str = r#"{"time_zone": "Europe/Sofia",
        "shifts": [{"name": "day", "start": "08:00:00", "end": "16:30:00",
                    "breaks": [{"start": "12:00:00", "end": "12:30:00"}]}],
        "norms": [{"work": "pick", "seconds_per_task": 60, "seconds_per_piece": 6}]}"#;

    #[test]
    fn working_time_has_no_breaks_and_knows_the_time_zone() {
        let shifts = settings(DAY).shifts_between(day("2030-01-07"), day("2030-01-08"));
        assert_eq!(shifts.len(), 2);
        let expected = [
            (at("2030-01-07T06:00:00Z"), at("2030-01-07T10:00:00Z")),
            (at("2030-01-07T10:30:00Z"), at("2030-01-07T14:30:00Z")),
        ];
        assert_eq!(shifts[0].spans, expected);
    }

    #[test]
    fn night_shift_with_a_break_after_midnight() {
        let night = settings(
            r#"{"time_zone": "Europe/Sofia", "shifts": [{"name": "night", "start": "22:00:00",
                "end": "06:00:00", "breaks": [{"start": "02:00:00", "end": "02:30:00"}]}]}"#,
        );
        let seconds = |date| -> i64 {
            let shift = &night.shifts_between(day(date), day(date))[0];
            shift
                .spans
                .iter()
                .map(|(a, b)| (*b - *a).num_seconds())
                .sum()
        };
        assert_eq!(seconds("2030-01-07"), 7 * 3600 + 1800);
        // The clock goes forward at 03:00 on 31 March 2030, and back at 04:00
        // on 27 October.
        assert_eq!(seconds("2030-03-30"), 6 * 3600 + 1800);
        assert_eq!(seconds("2030-10-26"), 8 * 3600 + 1800);
    }

    #[test]
    fn work_against_norm_and_time_with_records() {
        let settings = settings(DAY);
        let shifts = settings.shifts_between(day("2030-01-07"), day("2030-01-08"));
        let records = picks(&[
            "2030-01-07T06:00:00Z",
            "2030-01-07T06:10:00Z",
            "2030-01-07T06:20:00Z",
            "2030-01-07T09:00:00Z", // hours later
            "2030-01-07T09:55:00Z",
            "2030-01-07T10:05:00Z", // in the break: 5 of the 10 minutes count
            "2030-01-07T20:00:00Z", // after the shift
        ]);
        let logged = vec![
            (at("2030-01-07T07:00:00Z"), at("2030-01-07T08:00:00Z")),
            (at("2030-01-07T07:30:00Z"), at("2030-01-07T08:00:00Z")),
        ];
        let until = at("2030-02-01T00:00:00Z");
        let result = settings.measure(records.clone(), logged, &shifts, until);
        assert_eq!(result.normed_seconds, 7 * (60 + 10 * 6));
        assert_eq!(result.shift_seconds, 8 * 3600); // nobody came the next day
        assert_eq!(result.recorded_seconds, 25 * 60);
        assert_eq!(result.logged_seconds, 3600); // overlapping logs count once
        assert_eq!(result.tasks_outside_shifts, 2);
        // The shift is still on.
        let until = at("2030-01-07T07:00:00Z");
        let result = settings.measure(records[..3].to_vec(), vec![], &shifts, until);
        assert_eq!(result.shift_seconds, 3600);
    }

    #[test]
    fn work_without_a_norm_is_shown_but_not_counted() {
        let mut settings = settings(DAY);
        settings.norms.clear();
        settings.shifts.clear();
        let records = picks(&["2030-01-07T06:00:00Z", "2030-01-07T06:10:00Z"]);
        let result = settings.measure(records, vec![], &[], at("2030-02-01T00:00:00Z"));
        assert_eq!(result.normed_seconds, 0);
        assert_eq!(
            (result.work[0].tasks, result.work[0].normed_seconds),
            (2, None)
        );
        assert_eq!(result.shift_seconds, 600); // no shifts: the time with records
        assert_eq!(result.tasks_outside_shifts, 0);
    }

    #[test]
    fn compared_with_the_role() {
        let person = |normed_seconds, shift_seconds| Performance {
            normed_seconds,
            shift_seconds,
            ..Default::default()
        };
        let people = [person(3000, 3600), person(1000, 3600), person(0, 0)];
        let people: Vec<&Performance> = people.iter().collect();
        assert_eq!(percent_of_average(&people), [Some(150), Some(50), None]);
        assert_eq!(percent_of_average(&people[2..]), [None]);
    }

    #[test]
    fn impossible_shifts_and_norms_are_refused() {
        for bad in [
            r#"{"shifts": [{"name": "x", "start": "08:00:00", "end": "08:00:00"}]}"#,
            r#"{"shifts": [{"name": "x", "start": "08:00:00", "end": "16:00:00",
                "breaks": [{"start": "17:00:00", "end": "17:30:00"}]}]}"#,
            r#"{"shifts": [{"name": "x", "start": "08:00:00", "end": "16:00:00",
                "breaks": [{"start": "12:30:00", "end": "12:00:00"}]}]}"#,
            r#"{"norms": [{"work": "pick", "seconds_per_task": 1},
                {"work": "pick", "seconds_per_task": 2}]}"#,
            r#"{"record_gap_minutes": 0}"#,
        ] {
            let settings: WarehouseSettings = serde_json::from_str(bad).unwrap();
            assert!(settings.validate().is_err(), "{bad}");
        }
    }
}
