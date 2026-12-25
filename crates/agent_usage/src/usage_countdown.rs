//! Orca's reset countdown and window lengths, and when a countdown next reads
//! differently. Ported from `rate-limit-reset-format.ts` and
//! `rate-limit-window-label.ts` (MIT).

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};

use crate::WindowKind;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// `now`, `47m`, `3h 54m`, `6d 7h`: whole units, rounded down.
pub(crate) fn countdown(until_reset: TimeDelta) -> String {
    let milliseconds = until_reset.num_milliseconds();
    if milliseconds <= 0 {
        return "now".to_string();
    }
    let minutes = milliseconds / MINUTE;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let (hours, minutes) = (minutes / 60, minutes % 60);
    if hours >= 24 {
        let (days, hours) = (hours / 24, hours % 24);
        return match hours {
            0 => format!("{days}d"),
            _ => format!("{days}d {hours}h"),
        };
    }
    match minutes {
        0 => format!("{hours}h"),
        _ => format!("{hours}h {minutes}m"),
    }
}

/// How long a window of this kind is, in minutes, where the kind says.
pub(crate) fn window_minutes(kind: WindowKind) -> Option<u64> {
    match kind {
        WindowKind::Session => Some(300),
        WindowKind::Weekly => Some(10_080),
        WindowKind::Span(length) => Some(length.as_secs() / 60),
        WindowKind::Named { .. } | WindowKind::Unknown => None,
    }
}

/// `5h`, `wk`, `30d`.
pub(crate) fn window_length_label(minutes: u64) -> String {
    const WEEK: u64 = 10_080;
    const DAY_MINUTES: u64 = 1_440;
    match minutes {
        WEEK => "wk".to_string(),
        _ if minutes < 60 => format!("{minutes}m"),
        _ if minutes.is_multiple_of(WEEK) => format!("{}wk", minutes / WEEK),
        _ if minutes.is_multiple_of(DAY_MINUTES) => format!("{}d", minutes / DAY_MINUTES),
        _ if minutes.is_multiple_of(60) => format!("{}h", minutes / 60),
        _ => format!("{minutes}m"),
    }
}

/// How long until one of the countdowns to `resets` reads differently, `None`
/// with no reset ahead: at the next minute under a day away, at the next hour
/// above, and a millisecond past it so that the words have changed.
pub(crate) fn next_change(now: DateTime<Utc>, resets: &[DateTime<Utc>]) -> Option<Duration> {
    resets
        .iter()
        .filter_map(|reset| {
            let remaining = (*reset - now).num_milliseconds();
            let unit = if remaining >= DAY { HOUR } else { MINUTE };
            (remaining > 0).then(|| Duration::from_millis((remaining % unit) as u64 + 1))
        })
        .min()
}

#[cfg(test)]
#[path = "usage_countdown_tests.rs"]
mod tests;
