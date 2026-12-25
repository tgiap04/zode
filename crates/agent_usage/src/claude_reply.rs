//! The windows of Claude's usage reply: those of `limits[]`, then what only the
//! rest says, which is the plan's in their older shape, the Fable week and a
//! monthly spend cap. Ported from Orca's `claude-oauth-usage-request.ts` (MIT).
//!
//! All of it is read loosely from the parsed reply, so that a shape nobody
//! expected costs that row or figure and not the windows beside it.
//!
//! The reply also carries a row of codenamed fields for unreleased features,
//! which nothing here reads, and money, which [`crate::claude_credits`] does.
//! `limits` comes first: it is self-describing, it is where the model-scoped
//! window lives, and its `percent` is of a known scale where `utilization` is
//! a float of an ambiguous one.

use std::time::Duration;

use chrono::{DateTime, TimeZone as _, Utc};
use gpui::SharedString;
use serde_json::Value;

use crate::{
    UsageWindow, WindowKind,
    claude_credits::spend_cap_percent,
    usage_balance::{falls_short, percent_stated},
};

const MONTH: Duration = Duration::from_secs(43_200 * 60);
const FABLE: &str = "Fable";
const FABLE_NAMES: [&str; 3] = ["fable_weekly", "fable_seven_day", "seven_day_fable"];

/// The windows of `limits[]`, each row read by itself.
pub(crate) fn limit_windows(reply: &Value) -> Vec<UsageWindow> {
    rows(reply).iter().filter_map(limit_window).collect()
}

fn rows(reply: &Value) -> &[Value] {
    reply
        .get("limits")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn limit_window(row: &Value) -> Option<UsageWindow> {
    // Every weekly kind is one `Weekly`: what a scoped one covers is said by
    // its model's name.
    let kind = match row.get("kind").and_then(Value::as_str) {
        Some("session") => WindowKind::Session,
        Some(kind) if kind.starts_with("weekly") => WindowKind::Weekly,
        _ => WindowKind::Unknown,
    };
    let used = row.get("percent")?.as_f64()?;
    Some(UsageWindow {
        percent: percent_stated(used)?,
        resets_at: row.get("resets_at").and_then(reset_at),
        label: model_name(row).map(|name| name.to_string().into()),
        kind,
        short_of_full: falls_short(used),
    })
}

fn model_name(row: &Value) -> Option<&str> {
    row.get("scope")?
        .get("model")?
        .get("display_name")?
        .as_str()
        .filter(|name| !name.trim().is_empty())
}

/// Whether `row` is the Fable week: a scoped week of that model, with a figure.
fn is_the_fable_week(row: &Value) -> bool {
    row.get("kind").and_then(Value::as_str) == Some("weekly_scoped")
        && row.get("percent").and_then(Value::as_f64).is_some()
        && model_name(row).is_some_and(|name| name.trim().eq_ignore_ascii_case(FABLE))
}

/// Adds to `windows`, those of `limits[]`, what only the rest of `reply` says.
pub(crate) fn add_windows(reply: &Value, windows: &mut Vec<UsageWindow>) {
    let of_the_plan = |window: &UsageWindow, kind| window.kind == kind && window.label.is_none();
    if !windows
        .iter()
        .any(|window| of_the_plan(window, WindowKind::Session))
        && let Some(session) = older_window(reply.get("five_hour"), WindowKind::Session, None)
    {
        windows.insert(0, session);
    }
    if !windows
        .iter()
        .any(|window| of_the_plan(window, WindowKind::Weekly))
        && let Some(week) = older_window(reply.get("seven_day"), WindowKind::Weekly, None)
    {
        let after_the_session = windows
            .iter()
            .take_while(|window| window.kind == WindowKind::Session)
            .count();
        windows.insert(after_the_session, week);
    }
    if !rows(reply).iter().any(is_the_fable_week) {
        windows.extend(FABLE_NAMES.into_iter().find_map(|name| {
            older_window(reply.get(name), WindowKind::Weekly, Some(FABLE.into()))
        }));
    }
    // Where there are plan windows, a spend cap is what is paid past them and
    // not the account's limit.
    let has_plan_window = windows.iter().any(|window| {
        of_the_plan(window, WindowKind::Session) || of_the_plan(window, WindowKind::Weekly)
    });
    if !has_plan_window {
        windows.extend(monthly_window(reply));
    }
}

fn older_window(
    raw: Option<&Value>,
    kind: WindowKind,
    label: Option<SharedString>,
) -> Option<UsageWindow> {
    let raw = raw?;
    let used = ["utilization", "used_percentage"]
        .into_iter()
        .find_map(|name| raw.get(name)?.as_f64())?;
    Some(UsageWindow {
        percent: percent_stated(used)?,
        resets_at: raw.get("resets_at").and_then(reset_at),
        label,
        kind,
        short_of_full: falls_short(used),
    })
}

/// A reset as seconds, milliseconds or RFC 3339.
fn reset_at(value: &Value) -> Option<DateTime<Utc>> {
    let number = match value {
        Value::String(text) => match text.trim().parse::<f64>() {
            Ok(number) => number,
            Err(_) => {
                return DateTime::parse_from_rfc3339(text.trim())
                    .ok()
                    .map(|at| at.with_timezone(&Utc));
            }
        },
        value => value.as_f64()?,
    };
    if !number.is_finite() {
        return None;
    }
    // Seconds stay under this until 2286, and milliseconds passed it in 2001.
    let millis = if number > 10_000_000_000.0 {
        number
    } else {
        number * 1000.0
    };
    Utc.timestamp_millis_opt(millis as i64).single()
}

/// An enterprise seat has no 5h or weekly window: its monthly spend cap is the
/// limit that binds.
fn monthly_window(reply: &Value) -> Option<UsageWindow> {
    let (percent, short_of_full) = spend_cap_percent(reply)?;
    Some(UsageWindow {
        percent,
        resets_at: None,
        label: None,
        kind: WindowKind::Span(MONTH),
        short_of_full,
    })
}

#[cfg(test)]
#[path = "claude_reply_tests.rs"]
mod tests;
