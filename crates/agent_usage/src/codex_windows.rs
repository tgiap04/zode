//! What a Codex rate-limit reply holds, whichever way it came: over the
//! app-server or from the usage endpoint. Ported from Orca's Codex mappers
//! (MIT).

use std::time::Duration;

use chrono::{TimeZone as _, Utc};
use gpui::SharedString;
use serde_json::Value;

use crate::{
    Balance, Credits, Reading, UsageWindow, WindowKind,
    usage_balance::{falls_short, written_out},
    usage_resets::{ResetCredits, Resets},
};

const SESSION_MINUTES: u64 = 300;
const WEEKLY_MINUTES: u64 = 10_080;
const MONTHLY_MINUTES: u64 = 43_200;
/// Older lengths drift by a minute.
const TOLERANCE_MINUTES: u64 = 1;

/// One window as either reply states it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Raw {
    pub(crate) used_percent: f64,
    pub(crate) minutes: Option<u64>,
    /// Unix seconds.
    pub(crate) resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) session: Option<UsageWindow>,
    pub(crate) weekly: Option<UsageWindow>,
    pub(crate) monthly: Option<UsageWindow>,
    pub(crate) plan: Option<SharedString>,
    /// `None` when the reply does not speak of credits, `Some(None)` when it
    /// says there are none to show.
    pub(crate) credits: Option<Option<Credits>>,
    pub(crate) resets: Option<ResetCredits>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Session,
    Weekly,
}

/// The slot a window's length names, `None` for any other length.
fn named_by_length(raw: Raw) -> Option<Slot> {
    let minutes = raw.minutes?;
    if minutes.abs_diff(SESSION_MINUTES) <= TOLERANCE_MINUTES {
        Some(Slot::Session)
    } else if minutes.abs_diff(WEEKLY_MINUTES) <= TOLERANCE_MINUTES {
        Some(Slot::Weekly)
    } else {
        None
    }
}

fn usage_window(
    used_percent: f64,
    resets_at: Option<i64>,
    kind: WindowKind,
    label: Option<&SharedString>,
) -> UsageWindow {
    UsageWindow {
        percent: used_percent.round().clamp(0.0, 100.0) as u8,
        resets_at: resets_at
            .filter(|seconds| *seconds > 0)
            .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single()),
        label: label.cloned(),
        kind,
        short_of_full: falls_short(used_percent),
    }
}

fn span(minutes: u64) -> WindowKind {
    WindowKind::Span(Duration::from_secs(minutes.saturating_mul(60)))
}

/// The session and the week of a reply's two windows. A window says which it
/// is by its length; one of any other length, or of none, is the session when
/// it comes first and the week when it comes second, and keeps the length it
/// states.
pub(crate) fn windows(
    primary: Option<Raw>,
    secondary: Option<Raw>,
    label: Option<&SharedString>,
) -> (Option<UsageWindow>, Option<UsageWindow>) {
    let readable = |raw: Option<Raw>| raw.filter(|raw| raw.used_percent.is_finite());
    let (primary, secondary) = (readable(primary), readable(secondary));
    let by_length = |slot: Slot| {
        [primary, secondary]
            .into_iter()
            .flatten()
            .find(|raw| named_by_length(*raw) == Some(slot))
    };
    let by_position = |raw: Option<Raw>| raw.filter(|raw| named_by_length(*raw).is_none());

    let shown = |raw: Raw, slot: Slot| {
        let kind = match raw.minutes.filter(|minutes| *minutes > 0) {
            Some(minutes) if named_by_length(raw) != Some(slot) => span(minutes),
            _ => match slot {
                Slot::Session => WindowKind::Session,
                Slot::Weekly => WindowKind::Weekly,
            },
        };
        usage_window(raw.used_percent, raw.resets_at, kind, label)
    };
    (
        by_length(Slot::Session)
            .or_else(|| by_position(primary))
            .map(|raw| shown(raw, Slot::Session)),
        by_length(Slot::Weekly)
            .or_else(|| by_position(secondary))
            .map(|raw| shown(raw, Slot::Weekly)),
    )
}

/// A count, which a server may write with a decimal point.
pub(crate) fn count(number: f64) -> Option<u64> {
    (number.is_finite() && number >= 0.0).then(|| number.round() as u64)
}

/// A time in Unix seconds, written the same ways as [`count`].
pub(crate) fn unix_seconds(number: f64) -> Option<i64> {
    number.is_finite().then_some(number as i64)
}

/// A seat's monthly spend cap, which is stated as what is left of it.
pub(crate) fn monthly(
    remaining_percent: Option<f64>,
    resets_at: Option<i64>,
    label: Option<&SharedString>,
) -> Option<UsageWindow> {
    let remaining = remaining_percent.filter(|remaining| remaining.is_finite())?;
    Some(usage_window(
        100.0 - remaining,
        resets_at,
        span(MONTHLY_MINUTES),
        label,
    ))
}

pub(crate) fn plan(name: Option<&Value>) -> Option<SharedString> {
    let name = name?.as_str()?.trim();
    (!name.is_empty() && !name.eq_ignore_ascii_case("unknown")).then(|| name.to_string().into())
}

/// A balance in the digits it was sent in, never through a float. One below
/// nothing is nothing.
fn balance_digits(balance: &Value) -> Option<SharedString> {
    let text = match balance {
        Value::String(text) => written_out(text.trim())?,
        Value::Number(number) => written_out(&number.to_string())?,
        _ => return None,
    };
    let unsigned = text.strip_prefix('-').unwrap_or(&text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(whole) || !digits(fraction) {
        return None;
    }
    Some(if text.starts_with('-') {
        "0".into()
    } else {
        text.into()
    })
}

/// The credits worth showing: none for an account that never had any.
pub(crate) fn credits(
    has_credits: bool,
    unlimited: bool,
    balance: Option<&Value>,
) -> Option<Credits> {
    if !has_credits && !unlimited {
        return None;
    }
    let balance = balance.and_then(balance_digits);
    (unlimited || balance.is_some()).then_some(Credits { balance, unlimited })
}

impl Answer {
    /// Whether the usage endpoint is worth asking. Only for a window, as Orca
    /// does: a missing plan or credits can stay missing from every reply, and
    /// would send the token with each read for good.
    pub(crate) fn lacks_something(&self) -> bool {
        self.session.is_none() && self.monthly.is_none()
    }

    /// Whether the reset credits, or when the first of them lapses, are still to
    /// be asked for.
    pub(crate) fn lacks_resets(&self) -> bool {
        !self.resets.as_ref().is_some_and(ResetCredits::is_complete)
    }

    /// Takes from `more`, the endpoint's answer, its plan and what this reply
    /// does not state. Windows are taken
    /// only when this one gave neither a session nor a month, which is how a
    /// spend-capped seat looks to an app-server that says nothing of the cap.
    pub(crate) fn supplement(&mut self, more: Answer) {
        // As Orca: the endpoint's name for the plan where it gives one.
        self.plan = more.plan.or(self.plan.take());
        self.credits = self.credits.take().or(more.credits);
        self.resets = more.resets.or(self.resets.take());
        if self.session.is_some() || self.monthly.is_some() {
            return;
        }
        if more.session.is_some() {
            self.session = more.session;
            self.weekly = more.weekly.or(self.weekly.take());
        } else if self.weekly.is_none() {
            self.monthly = more.monthly;
        }
    }

    pub(crate) fn into_reading(self) -> Reading {
        Reading {
            windows: [self.session, self.weekly, self.monthly]
                .into_iter()
                .flatten()
                .collect(),
            plan: self.plan,
            balance: self.credits.flatten().map(Balance::Credits),
            resets: self.resets.map(Resets::Codex),
            account: None,
        }
    }
}

#[cfg(test)]
#[path = "codex_windows_tests.rs"]
mod tests;
