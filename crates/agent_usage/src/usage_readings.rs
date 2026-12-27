//! The series of quota readings and the rules that keep it small, ported from
//! Orca's `usage-readings-types.ts` (MIT). Nothing here touches a disk.

use std::collections::{BTreeMap, BTreeSet};

use i18n::mark;
use serde::{Deserialize, Serialize};

use crate::{UsageWindow, WindowKind};

pub(crate) const RETENTION_SECONDS: i64 = 14 * 24 * 60 * 60;
pub(crate) const MAX_POINTS: usize = 400;
pub(crate) const MAX_SERIES: usize = 128;
/// A clock a little ahead is not a reason to lose a reading.
const CLOCK_SKEW_SECONDS: i64 = 5 * 60;
/// The most a stretch without a reading ages what came before it.
const LONGEST_STRETCH_SECONDS: i64 = 24 * 60 * 60;
/// Reset instants that differ by less are one reset told twice.
const RESET_TOLERANCE_SECONDS: i64 = 60;
/// Without a stored reset, only a fall this large reads as one.
const RESET_DROP: u8 = 25;

/// When it was read in seconds, the percentage used, and when the window
/// resets in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingPoint(pub i64, pub u8, pub Option<i64>);

/// One window of one account, oldest point first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Series {
    /// The window's name in the chart's legend.
    pub(crate) tag: String,
    /// What a remote host is shown as, `None` for this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host: Option<String>,
    pub(crate) points: Vec<ReadingPoint>,
}

impl Series {
    /// [`Self::add`] at the point's own place in time, for a file that holds
    /// points from ahead of the clock.
    pub(crate) fn add_in_order(&mut self, point: ReadingPoint) {
        let ahead = self
            .points
            .split_off(self.points.partition_point(|kept| kept.0 <= point.0));
        self.add(point);
        self.points.extend(ahead);
    }

    /// Takes up `point` where the rules add it, and says whether it did.
    pub(crate) fn add(&mut self, point: ReadingPoint) -> bool {
        match self.points.last_mut() {
            Some(last) if !should_add(last, &point) => return false,
            Some(last) if last.0 == point.0 => *last = point,
            _ => self.points.push(point),
        }
        thin(&mut self.points);
        true
    }
}

fn reset_changed(before: Option<i64>, after: Option<i64>) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => before.abs_diff(after) >= RESET_TOLERANCE_SECONDS as u64,
        _ => before != after,
    }
}

/// Whether `next` says something the last point does not.
fn should_add(last: &ReadingPoint, next: &ReadingPoint) -> bool {
    next.0 >= last.0 && (next.1 != last.1 || reset_changed(last.2, next.2))
}

/// Brings a series down to [`MAX_POINTS`] without shortening it: the newest
/// quarter stays, both sides of every reset are kept, and the rest thins to the
/// last point of each equal stretch of time.
pub(crate) fn thin(points: &mut Vec<ReadingPoint>) {
    if points.len() <= MAX_POINTS {
        return;
    }
    let recent = points.len() - MAX_POINTS / 4;
    let mut keep = BTreeSet::from([0]);
    keep.extend(recent..points.len());
    for index in 1..=recent {
        let (Some(before), Some(after)) = (points.get(index - 1), points.get(index)) else {
            continue;
        };
        let reset_passed = before.2.is_some_and(|reset| {
            reset > before.0
                && after.0 >= reset
                && after.2.is_some()
                && reset_changed(before.2, after.2)
        });
        if reset_passed || after.1.saturating_add(RESET_DROP) < before.1 {
            keep.extend([index - 1, index]);
        }
    }
    let budget = MAX_POINTS.saturating_sub(keep.len());
    if budget > 0
        && let Some(before_recent) = points.get(..=recent)
    {
        // A gap counts as a day at most, as in [`age_out`], or one reading by a
        // wrong clock would stretch every other.
        let mut elapsed = 0;
        let mut previous: Option<i64> = None;
        let ages: Vec<i64> = before_recent
            .iter()
            .map(|point| {
                elapsed += previous.map_or(0, |previous| {
                    (point.0 - previous).min(LONGEST_STRETCH_SECONDS)
                });
                previous = Some(point.0);
                elapsed
            })
            .collect();
        // Usage only rises inside a window, so a stretch's last point has its
        // peak.
        let stretch = (elapsed as f64 / budget as f64).max(1.);
        let last_of_each: BTreeMap<i64, usize> = ages
            .iter()
            .take(recent)
            .enumerate()
            .map(|(index, age)| ((*age as f64 / stretch) as i64, index))
            .collect();
        for index in last_of_each.into_values() {
            if keep.len() >= MAX_POINTS {
                break;
            }
            keep.insert(index);
        }
    }
    let mut kept: Vec<_> = keep
        .iter()
        .filter_map(|index| points.get(*index).copied())
        .collect();
    // Resets alone overflow the bound: the start and the newest readings.
    if kept.len() > MAX_POINTS {
        kept.drain(1..=kept.len() - MAX_POINTS);
    }
    *points = kept;
}

/// Drops what has fourteen days of readings after it, and the series that are
/// left with nothing. For the file: a stretch with no reading counts as a day at
/// most, and what is ahead of the clock stays, because a clock that is wrong for
/// one write must not cost the history. [`prune`] is for showing it.
pub(crate) fn age_out(series: &mut BTreeMap<String, Series>) {
    let times: BTreeSet<i64> = series
        .values()
        .flat_map(|series| series.points.iter().map(|point| point.0))
        .collect();
    let mut newer: Option<i64> = None;
    let mut age = 0;
    let mut oldest = i64::MIN;
    for time in times.into_iter().rev() {
        age += newer.map_or(0, |newer| (newer - time).min(LONGEST_STRETCH_SECONDS));
        if age > RETENTION_SECONDS {
            break;
        }
        oldest = time;
        newer = Some(time);
    }
    series.retain(|_, series| {
        series.points.retain(|point| point.0 >= oldest);
        !series.points.is_empty()
    });
}

/// Drops what is older than the history shown, or from too far ahead, and the
/// series that are left with nothing.
pub(crate) fn prune(series: &mut BTreeMap<String, Series>, now: i64) {
    let kept = now - RETENTION_SECONDS..=now + CLOCK_SKEW_SECONDS;
    series.retain(|_, series| {
        series.points.retain(|point| kept.contains(&point.0));
        !series.points.is_empty()
    });
}

/// Keeps the [`MAX_SERIES`] series read last.
pub(crate) fn limit(series: &mut BTreeMap<String, Series>) {
    let over = series.len().saturating_sub(MAX_SERIES);
    if over == 0 {
        return;
    }
    let mut ages: Vec<_> = series
        .iter()
        .map(|(name, series)| (series.points.last().map(|point| point.0), name.clone()))
        .collect();
    ages.sort();
    for (_, name) in ages.into_iter().take(over) {
        series.remove(&name);
    }
}

/// A part of a series' name, which `|` divides.
pub(crate) fn name_part(text: &str) -> String {
    text.replace('|', "_")
}

/// Tells one of an account's windows from another.
pub(crate) fn window_key(window: &UsageWindow) -> String {
    let kind = match window.kind {
        WindowKind::Session => "session".to_string(),
        WindowKind::Weekly => "weekly".to_string(),
        WindowKind::Span(length) => format!("span-{}", length.as_secs()),
        WindowKind::Named { tag, .. } => format!("named-{tag}"),
        WindowKind::Unknown => "other".to_string(),
    };
    name_part(&match &window.label {
        Some(label) => format!("{kind}/{label}"),
        None => kind,
    })
}

/// The window's name in a legend: its tag, or its own name where it has one,
/// and the model it is for. It is stored and sent to a paired phone, so it is English.
pub(crate) fn window_tag(window: &UsageWindow) -> String {
    let tag = match window.kind {
        WindowKind::Named { name, .. } => name.to_string(),
        kind => kind.short_tag(),
    };
    match &window.label {
        Some(label) if tag.is_empty() => label.to_string(),
        Some(label) => format!("{tag} {label}"),
        None if tag.is_empty() => mark("Window").to_string(),
        None => tag,
    }
}

#[cfg(test)]
#[path = "usage_readings_tests.rs"]
mod tests;
