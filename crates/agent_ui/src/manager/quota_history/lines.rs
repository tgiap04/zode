//! What a quota chart is made of: which readings share one, and where each
//! line goes.

use agent_usage::{ReadingPoint, ReadingSeries};
use gpui::SharedString;
use i18n::tr;

pub(super) const DAYS: i64 = 14;
const RANGE_SECONDS: i64 = DAYS * 24 * 60 * 60;
/// A stretch no wider than this would not be seen.
const NARROWEST: f32 = 2.;

/// One line of a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub(super) tag: SharedString,
    pub(super) points: Vec<ReadingPoint>,
}

/// The windows of one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Chart {
    pub(super) title: SharedString,
    pub(super) lines: Vec<Line>,
}

pub(super) fn charts(series: Vec<ReadingSeries>) -> Vec<Chart> {
    let mut found: Vec<(ReadingSeries, Vec<Line>)> = Vec::new();
    for mut one in series {
        let line = Line {
            tag: one.window.clone(),
            points: std::mem::take(&mut one.points),
        };
        match found.iter_mut().find(|(first, _)| {
            (&first.agent, &first.host, &first.account_key)
                == (&one.agent, &one.host, &one.account_key)
        }) {
            Some((_, lines)) => lines.push(line),
            None => found.push((one, vec![line])),
        }
    }
    let titles: Vec<SharedString> = found
        .iter()
        .map(|(one, _)| {
            let mut title = one.agent.to_string();
            let accounts = found
                .iter()
                .filter(|(other, _)| (&other.agent, &other.host) == (&one.agent, &one.host))
                .count();
            // One account needs no name.
            if let Some(account) = one.account.as_ref().filter(|_| accounts > 1) {
                title = format!("{title} · {account}");
            }
            if let Some(host) = &one.host {
                title = format!("{title} · {host}");
            }
            title.into()
        })
        .collect();
    titles
        .into_iter()
        .zip(found)
        .map(|(title, (_, lines))| Chart { title, lines })
        .collect()
}

/// What the legend says a window stands at, `None` where that is not known.
/// The chart counts what is used, whichever way the bar counts.
pub(super) fn last_value(line: &Line, now: i64) -> Option<String> {
    let ReadingPoint(_, used, resets_at) = line.points.last()?;
    resets_at
        .is_none_or(|resets_at| resets_at > now)
        .then(|| tr!("{used}% used", used))
}

/// The unbroken stretches of a line, as corners in a box `width` by `height`
/// that covers the fourteen days up to `now`. A value holds until the next one
/// is read, or until its window resets, after which nothing is known.
pub(super) fn stretches(
    points: &[ReadingPoint],
    now: i64,
    width: f32,
    height: f32,
) -> Vec<Vec<(f32, f32)>> {
    let start = now - RANGE_SECONDS;
    let across = |at: i64| ((at - start) as f32 / RANGE_SECONDS as f32).clamp(0., 1.) * width;
    let down = |used: u8| height * f32::from(100 - used.min(100)) / 100.;
    let mut stretches = Vec::new();
    let mut stretch: Vec<(f32, f32)> = Vec::new();
    for (index, reading) in points.iter().enumerate() {
        let ReadingPoint(at, used, resets_at) = *reading;
        let next = points.get(index + 1).map_or(now, |next| next.0);
        let reset = resets_at.filter(|reset| *reset < next);
        let until = reset.unwrap_or(next).max(at);
        stretch.push((across(at), down(used)));
        stretch.push((across(until), down(used)));
        if reset.is_some() || index + 1 == points.len() {
            widen(&mut stretch, width);
            stretches.push(std::mem::take(&mut stretch));
        }
    }
    stretches
}

/// Makes a stretch of one instant wide enough to be seen.
fn widen(stretch: &mut [(f32, f32)], width: f32) {
    let (Some(&(first, _)), Some(&(last, _))) = (stretch.first(), stretch.last()) else {
        return;
    };
    if last - first < NARROWEST {
        let end = (first + NARROWEST).min(width);
        if let Some(corner) = stretch.first_mut() {
            corner.0 = end - NARROWEST;
        }
        if let Some(corner) = stretch.last_mut() {
            corner.0 = end;
        }
    }
}

#[cfg(test)]
#[path = "../quota_history_tests.rs"]
mod tests;
