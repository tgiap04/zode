//! Claude's numbers as a running session hands them to its status line.
//!
//! The report is whatever a file holds, so it is trusted with nothing. Only
//! `rate_limits` is read: the rest of it names the session and the directory it
//! runs in, and none of that is kept, logged or sent anywhere.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::{UsageWindow, WindowKind};

/// The most a status line report may weigh. A real one is a few kilobytes.
pub const MAX_STATUS_LINE_BYTES: usize = 64 * 1024;

const SESSION_LENGTH: Duration = Duration::from_secs(5 * 60 * 60);
const WEEK_LENGTH: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How much later than its window's length a reset may be before the number is
/// taken for nonsense, for a clock that is behind.
const CLOCK_SLACK: TimeDelta = TimeDelta::hours(24);

/// Two reset times this close are of one window: the report gives whole seconds
/// and the usage endpoint fractions of them.
const SAME_RESET: TimeDelta = TimeDelta::seconds(60);

#[derive(Deserialize)]
struct Report {
    #[serde(default)]
    rate_limits: Option<RateLimits>,
}

/// Each window is read on its own, so that one in a new shape costs only itself.
#[derive(Deserialize)]
struct RateLimits {
    #[serde(default)]
    five_hour: Option<Value>,
    #[serde(default)]
    seven_day: Option<Value>,
}

#[derive(Deserialize)]
struct Window {
    used_percentage: f64,
    /// Unix seconds.
    resets_at: f64,
}

/// The windows `report` gives that could be true at `now`.
pub(crate) fn parse_status_line(report: &[u8], now: DateTime<Utc>) -> Vec<UsageWindow> {
    if report.len() > MAX_STATUS_LINE_BYTES {
        log::debug!("claude status line: a report too large to be one");
        return Vec::new();
    }
    let limits = match serde_json::from_slice::<Report>(report) {
        Ok(report) => report.rate_limits,
        Err(error) => {
            // Not the error's own words, which can quote the report.
            log::debug!(
                "claude status line: not the expected JSON ({:?}, line {}, column {})",
                error.classify(),
                error.line(),
                error.column()
            );
            None
        }
    };
    let Some(limits) = limits else {
        return Vec::new();
    };
    [
        (limits.five_hour, WindowKind::Session, SESSION_LENGTH),
        (limits.seven_day, WindowKind::Weekly, WEEK_LENGTH),
    ]
    .into_iter()
    .filter_map(|(window, kind, length)| believable(window?, kind, length, now))
    .collect()
}

fn believable(
    window: Value,
    kind: WindowKind,
    length: Duration,
    now: DateTime<Utc>,
) -> Option<UsageWindow> {
    let Ok(window) = serde_json::from_value::<Window>(window) else {
        log::debug!("claude status line: a window in a shape that is not known");
        return None;
    };
    let percent = window.used_percentage;
    if !percent.is_finite() || percent < 0.0 {
        return None;
    }
    // The cast saturates, and `from_timestamp` refuses what no date can hold.
    let resets_at = DateTime::from_timestamp(window.resets_at as i64, 0)?;
    let farthest = TimeDelta::from_std(length).ok()? + CLOCK_SLACK;
    if resets_at <= now || resets_at.signed_duration_since(now) > farthest {
        return None;
    }
    Some(UsageWindow {
        // Down, so that it never reads above what the endpoint rounds to and
        // the two do not take turns. The nudge is for 0.29 * 100.
        percent: (percent.min(100.0) + 1e-6) as u8,
        resets_at: Some(resets_at),
        label: None,
        kind,
    })
}

/// Takes into `windows` what of `reported` is news, and says which kinds that
/// was. A session left idle goes on reporting what it last heard, so an earlier
/// reset, less used of the same window, or the very same again is not.
///
/// Only the windows that cover every model are reported: one for a single model
/// stays as it was.
pub(crate) fn merge(windows: &mut Vec<UsageWindow>, reported: &[UsageWindow]) -> Vec<WindowKind> {
    let mut taken = Vec::new();
    for window in reported {
        let current = windows
            .iter_mut()
            .find(|current| current.kind == window.kind && current.label.is_none());
        match current {
            Some(current) => match (window.resets_at, current.resets_at) {
                (Some(new), Some(old)) if new < old - SAME_RESET => {}
                (Some(new), Some(old)) if new <= old + SAME_RESET => {
                    if window.percent > current.percent {
                        current.percent = window.percent;
                        taken.push(window.kind);
                    }
                }
                _ => {
                    *current = window.clone();
                    taken.push(window.kind);
                }
            },
            None => {
                // The session first, then the week, then the single models.
                let place = match window.kind {
                    WindowKind::Session => 0,
                    _ => windows
                        .iter()
                        .take_while(|current| current.kind == WindowKind::Session)
                        .count(),
                };
                windows.insert(place, window.clone());
                taken.push(window.kind);
            }
        }
    }
    taken
}
