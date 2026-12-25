//! What Muse's files and commands say: the version its launcher names, the
//! commands its help lists and the allowance `muse usage --json` prints.

use std::sync::LazyLock;

use chrono::{DateTime, TimeZone as _, Utc};
use regex::Regex;
use serde_json::Value;

use crate::{Reading, UsageWindow, WindowKind, usage_cli::strip_ansi};

/// The first release with `muse usage`; an older one takes it for a prompt.
const FIRST_WITH_USAGE: (u64, u64, u64) = (1, 4, 13);

static VERSION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(\d+)\.(\d+)\.(\d+)-R\d+(\.\d+)?$").ok());
static SIGNED_OUT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\bnot (logged|signed) in\b").ok());
/// `usage` as a command's name, not a word of another one's description.
static USAGE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s+usage(\s{2,}|\s*$)").ok());

/// The release a `.muse-version` names, `None` for a name the launcher would
/// not take.
pub(crate) fn release(version: &str) -> Option<(u64, u64, u64)> {
    let found = VERSION.as_ref()?.captures(version)?;
    let part = |index: usize| found.get(index)?.as_str().parse().ok();
    Some((part(1)?, part(2)?, part(3)?))
}

pub(crate) fn has_usage_command(release: (u64, u64, u64)) -> bool {
    release >= FIRST_WITH_USAGE
}

/// Whether `muse --help` lists `usage` under its `Commands:` heading.
pub(crate) fn help_lists_usage(help: &str) -> bool {
    let help = strip_ansi(help);
    let mut lines = help.lines();
    if !lines.any(|line| line.trim_end() == "Commands:") {
        return false;
    }
    lines
        .take_while(|line| line.is_empty() || line.starts_with(char::is_whitespace))
        .any(|line| {
            USAGE_COMMAND
                .as_ref()
                .is_some_and(|command| command.is_match(line))
        })
}

pub(crate) fn says_signed_out(output: &str) -> bool {
    SIGNED_OUT
        .as_ref()
        .is_some_and(|signed_out| signed_out.is_match(output))
}

/// One window of the allowance: `Err` for one in another shape.
fn window(value: Option<&Value>, kind: WindowKind) -> Result<Option<UsageWindow>, ()> {
    let value = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value,
    };
    let used = value
        .get("usedPercent")
        .and_then(Value::as_f64)
        .filter(|used| *used >= 0.0)
        .ok_or(())?;
    let resets_at: Option<DateTime<Utc>> = match value.get("resetsAtMs") {
        None | Some(Value::Null) => None,
        Some(at) => {
            let at = at.as_f64().filter(|at| *at > 0.0).ok_or(())?;
            Utc.timestamp_millis_opt(at as i64).single()
        }
    };
    Ok(Some(UsageWindow {
        // Muse counts past 100 once over the allowance.
        percent: used.min(100.0).round() as u8,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    }))
}

/// The reading `muse usage --json` printed, `Ok(None)` for an account with no
/// allowance to show and `Err` for anything that is not its answer.
pub(crate) fn reading(printed: &[u8]) -> Result<Option<Reading>, ()> {
    let payload: Value = serde_json::from_slice(printed.trim_ascii()).map_err(|_| ())?;
    if payload.get("schemaVersion").and_then(Value::as_f64) != Some(1.0) {
        return Err(());
    }
    let allowance = match payload.get("allowance") {
        Some(Value::Null) => return Ok(None),
        Some(allowance @ Value::Object(_)) => allowance,
        _ => return Err(()),
    };
    let session = window(allowance.get("window"), WindowKind::Session)?;
    let weekly = window(allowance.get("weekly"), WindowKind::Weekly)?;
    let windows: Vec<_> = session.into_iter().chain(weekly).collect();
    if windows.is_empty() {
        return Ok(None);
    }
    let mut reading = Reading::from(windows);
    reading.plan = allowance
        .get("tier")
        .and_then(Value::as_str)
        .filter(|tier| !tier.is_empty())
        .map(|tier| tier.to_string().into());
    Ok(Some(reading))
}
