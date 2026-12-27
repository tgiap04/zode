//! The numbers of a chip: the one headline window in Compact, every window
//! that still matters in Detailed. Ported from Orca's
//! `status-bar-usage-sections.ts`, `usage-grouped-pools.tsx` and
//! `gemini-bucket-formatting.ts` (MIT).

use chrono::{DateTime, Utc};
use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, CLAUDE_CODE_AGENT_ID as CLAUDE,
    COPILOT_AGENT_ID as COPILOT, GEMINI_AGENT_ID as GEMINI,
};
use settings::AgentUsagePercent;

use crate::{
    Balance, SourceState, UsageWindow, WindowKind,
    usage_countdown::{countdown, window_length_label, window_minutes},
    usage_formats::{credit_count, format_balance},
    usage_order::{headline, is_scoped},
};

/// From here a pool says when it resets, by use whichever way it is stated.
pub(crate) const WARNING_PERCENT: u8 = 80;

/// One percentage of a chip and the words around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChipValue {
    /// The pool or model, before the number.
    pub(crate) name: Option<String>,
    /// As shown: used or remaining, by the setting.
    pub(crate) percent: u8,
    /// The countdown, the window's length or the model, after the number.
    pub(crate) after: Option<String>,
    /// The reset the words count down to.
    pub(crate) counts_to: Option<DateTime<Utc>>,
}

/// Values that stand together: a pool under its name, or all of an agent's
/// windows under none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValueGroup {
    pub(crate) name: Option<String>,
    pub(crate) values: Vec<ChipValue>,
}

/// `used` as the setting states it.
pub(crate) fn shown_percent(used: u8, setting: AgentUsagePercent) -> u8 {
    let used = used.min(100);
    match setting {
        AgentUsagePercent::Used => used,
        AgentUsagePercent::Remaining => 100 - used,
    }
}

/// Whether there is money or credit left to spend.
fn has_money(balance: &Balance) -> bool {
    match balance {
        Balance::Money(money) => money.minor > 0,
        Balance::Spend { balance, .. } => balance.as_ref().is_some_and(|money| money.minor > 0),
        Balance::Credits(credits) => {
            credits.unlimited
                || credits
                    .balance
                    .as_deref()
                    .and_then(|balance| credit_count(balance))
                    .is_some_and(|count| count != "0")
        }
        Balance::Unlimited | Balance::Unread(_) => false,
        Balance::Prepaid(prepaid) => {
            prepaid.available && prepaid.entries.iter().any(|entry| entry.total.minor > 0)
        }
    }
}

/// Money carrying turns past a spent window, so that nothing is blocked.
pub(crate) fn overage_carries_turns(balance: Option<&Balance>) -> bool {
    match balance {
        Some(Balance::Spend {
            percent: Some(percent),
            ..
        }) => *percent < 100,
        Some(balance) => has_money(balance),
        None => false,
    }
}

/// The extra usage stated after the windows, once one of them is full.
pub(crate) fn extra_usage_label(source: &SourceState) -> Option<String> {
    let balance = source.balance.as_ref()?;
    let full = source.windows.iter().any(|window| window.percent >= 100);
    (full && has_money(balance))
        .then(|| format_balance(balance))
        .flatten()
}

/// Gemini's model ids as Orca names them.
fn gemini_model_name(model: &str) -> String {
    let named = match model {
        "gemini-3.1-pro" => "3.1 Pro",
        "gemini-3.1-flash" => "3.1 Flash",
        "gemini-3.1-flash-lite" => "3.1 Flash Lite",
        "gemini-3.0-pro" => "3.0 Pro",
        "gemini-3.0-flash" => "3.0 Flash",
        "gemini-2.5-pro" => "Pro",
        "gemini-2.5-flash" => "Flash",
        "gemini-2.5-flash-lite" => "Flash Lite",
        "gemini-2.0-pro" => "2.0 Pro",
        "gemini-2.0-flash" => "2.0 Flash",
        "gemini-2.0-flash-lite" => "2.0 Flash Lite",
        "gemini-1.5-pro" => "1.5 Pro",
        "gemini-1.5-flash" => "1.5 Flash",
        "gemini-exp" | "gemini-experimental" => "Exp",
        _ => {
            let words: Vec<String> = model
                .strip_prefix("gemini-")
                .unwrap_or(model)
                .split('-')
                .map(|word| {
                    let mut characters = word.chars();
                    characters
                        .next()
                        .map(|first| first.to_uppercase().chain(characters).collect())
                        .unwrap_or_default()
                })
                .collect();
            return words.join(" ");
        }
    };
    named.to_string()
}

fn short_group_name(group: &str) -> String {
    let words: Vec<&str> = group.split_whitespace().collect();
    let words = match words.split_last() {
        Some((last, rest)) if !rest.is_empty() && last.eq_ignore_ascii_case("models") => rest,
        _ => words.as_slice(),
    };
    let mut short = String::new();
    let mut joined = false;
    for (index, word) in words.iter().enumerate() {
        if index > 0 && index + 1 < words.len() && word.eq_ignore_ascii_case("and") {
            short.push('/');
            joined = true;
            continue;
        }
        if !short.is_empty() && !joined {
            short.push(' ');
        }
        short.push_str(word);
        joined = false;
    }
    short
}

fn label_of(window: &UsageWindow) -> Option<&str> {
    window.label.as_ref().map(|label| label.as_ref())
}

/// A pool's name, shortened unless that would make two pools read alike.
pub(crate) fn group_name(group: &str, windows: &[UsageWindow]) -> String {
    let short = short_group_name(group);
    let collides = windows
        .iter()
        .filter_map(label_of)
        .any(|other| other != group && (other == short || short_group_name(other) == short));
    if collides { group.to_string() } else { short }
}

/// The words a window goes by where it limits one pool or model.
pub(crate) fn window_name(
    agent: &str,
    window: &UsageWindow,
    windows: &[UsageWindow],
) -> Option<String> {
    let label = label_of(window);
    match (agent, window.kind) {
        (_, WindowKind::Named { tag: "pr", .. }) if agent == COPILOT => Some("AIC".to_string()),
        (_, WindowKind::Named { name, .. }) => Some(name.to_string()),
        (CLAUDE, _) if is_scoped(agent, window, windows) => label.map(str::to_string),
        (GEMINI, _) => label.map(gemini_model_name),
        (ANTIGRAVITY, kind) => label.map(|group| {
            let group = group_name(group, windows);
            match window_minutes(kind) {
                Some(minutes) => format!("{group} {}", window_length_label(minutes)),
                None => group,
            }
        }),
        _ => None,
    }
}

/// The headline window's name where it limits one pool or model.
pub(crate) fn headline_name(source: &SourceState) -> Option<String> {
    let agent = source.agent.as_ref();
    let window = headline(agent, &source.windows)?;
    window_name(agent, window, &source.windows)
}

/// Each window that is a pool of its own, by name, with its use.
pub(crate) fn bucket_names(source: &SourceState) -> Vec<(String, u8)> {
    let agent = source.agent.as_ref();
    source
        .windows
        .iter()
        .filter(|window| {
            matches!(window.kind, WindowKind::Named { .. }) || matches!(agent, ANTIGRAVITY | GEMINI)
        })
        .filter_map(|window| Some((window_name(agent, window, &source.windows)?, window.percent)))
        .collect()
}

fn one_group(values: Vec<ChipValue>) -> Vec<ValueGroup> {
    if values.is_empty() {
        return Vec::new();
    }
    vec![ValueGroup { name: None, values }]
}

fn named_value(name: Option<String>, used: u8, setting: AgentUsagePercent) -> ChipValue {
    ChipValue {
        name,
        percent: shown_percent(used, setting),
        after: None,
        counts_to: None,
    }
}

/// A value followed by the countdown to its reset, or the window's length.
fn timed_value(
    window: &UsageWindow,
    minutes: Option<u64>,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> ChipValue {
    ChipValue {
        name: None,
        percent: shown_percent(window.percent, setting),
        after: window
            .resets_at
            .map(|at| countdown(at - now))
            .or_else(|| minutes.map(window_length_label)),
        counts_to: window.resets_at,
    }
}

/// The headline's percentage alone. A pool goes unnamed here, and only
/// Claude's scoped week keeps its name, after the number, where `named`.
pub(crate) fn headline_values(
    source: &SourceState,
    setting: AgentUsagePercent,
    named: bool,
) -> Vec<ValueGroup> {
    let agent = source.agent.as_ref();
    one_group(
        headline(agent, &source.windows)
            .map(|window| {
                let scoped = named && agent == CLAUDE && is_scoped(agent, window, &source.windows);
                ChipValue {
                    after: label_of(window).filter(|_| scoped).map(str::to_string),
                    ..named_value(None, window.percent, setting)
                }
            })
            .into_iter()
            .collect(),
    )
}

/// Copilot's premium requests under Orca's name for them, or where a plan has
/// none, its fullest quota under its own.
fn copilot_values(source: &SourceState, setting: AgentUsagePercent) -> Vec<ValueGroup> {
    let name = headline_name(source);
    one_group(
        headline(source.agent.as_ref(), &source.windows)
            .map(|window| named_value(name, window.percent, setting))
            .into_iter()
            .collect(),
    )
}

pub(crate) fn detailed_values(
    source: &SourceState,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Vec<ValueGroup> {
    let agent = source.agent.as_ref();
    match agent {
        ANTIGRAVITY => pool_values(source, setting, now),
        COPILOT => copilot_values(source, setting),
        GEMINI => one_group(
            source
                .windows
                .iter()
                .map(|window| match window_name(agent, window, &source.windows) {
                    Some(name) if matches!(name.as_str(), "Flash" | "Pro" | "1.5 Pro") => {
                        named_value(Some(name), window.percent, setting)
                    }
                    _ => timed_value(window, Some(60), setting, now),
                })
                .collect(),
        ),
        _ => stacked_values(source, setting, now),
    }
}

/// Where a window stands among an account's own, in the order listed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Role {
    Session,
    Weekly,
    Scoped,
    Month,
    /// Spend of its own, which the others do not block.
    Named,
}

pub(crate) fn role(agent: &str, window: &UsageWindow, windows: &[UsageWindow]) -> Role {
    match window.kind {
        WindowKind::Named { .. } => Role::Named,
        _ if is_scoped(agent, window, windows) => Role::Scoped,
        WindowKind::Weekly => Role::Weekly,
        WindowKind::Span(length)
            if (28 * 1_440 - 60..=31 * 1_440 + 60).contains(&(length.as_secs() / 60)) =>
        {
            Role::Month
        }
        _ => Role::Session,
    }
}

/// Whether `window` is over before `spent` frees up, by their resets, or by
/// their lengths where either has not started.
pub(crate) fn lapses_by(window: &UsageWindow, spent: &UsageWindow) -> bool {
    match (window.resets_at, spent.resets_at) {
        (Some(at), Some(until)) => at <= until,
        _ => match (window_minutes(window.kind), window_minutes(spent.kind)) {
            (Some(length), Some(spent)) => length > 0 && length <= spent,
            _ => false,
        },
    }
}

/// The spent window that frees up last.
fn blocking<'a>(
    stacked: impl Iterator<Item = &'a UsageWindow>,
    now: DateTime<Utc>,
) -> Option<&'a UsageWindow> {
    stacked
        .filter(|window| {
            window.percent >= 100
                && match window.resets_at {
                    Some(at) => at > now,
                    None => window_minutes(window.kind).is_some_and(|minutes| minutes > 0),
                }
        })
        .fold(None, |blocking, window| match blocking {
            Some(blocking) if lapses_by(window, blocking) => Some(blocking),
            _ => Some(window),
        })
}

fn stacked_values(
    source: &SourceState,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Vec<ValueGroup> {
    let agent = source.agent.as_ref();
    let mut windows: Vec<(Role, &UsageWindow)> = source
        .windows
        .iter()
        .map(|window| (role(agent, window, &source.windows), window))
        .collect();
    windows.sort_by_key(|(role, _)| *role);
    let blocker = if overage_carries_turns(source.balance.as_ref()) {
        None
    } else {
        let stacked = windows
            .iter()
            .filter(|(role, _)| matches!(role, Role::Session | Role::Weekly | Role::Month))
            .map(|(_, window)| *window);
        blocking(stacked, now)
    };
    let has_shorter = windows
        .iter()
        .any(|(role, _)| matches!(role, Role::Session | Role::Weekly));
    one_group(
        windows
            .into_iter()
            .filter(|(role, window)| {
                let blocks = blocker.is_some_and(|blocker| std::ptr::eq(blocker, *window));
                // A month is listed by itself only when it is all there is.
                if *role == Role::Month && has_shorter && !blocks {
                    return false;
                }
                *role == Role::Named
                    || blocks
                    || !blocker.is_some_and(|blocker| lapses_by(window, blocker))
            })
            .map(|(role, window)| match role {
                Role::Named => named_value(
                    window_name(agent, window, &source.windows),
                    window.percent,
                    setting,
                ),
                Role::Scoped => ChipValue {
                    after: window.label.as_ref().map(|label| label.to_string()),
                    ..named_value(None, window.percent, setting)
                },
                _ => timed_value(window, window_minutes(window.kind), setting, now),
            })
            .collect(),
    )
}

/// Antigravity's pools, each under its name with its shortest window first.
fn pool_values(
    source: &SourceState,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Vec<ValueGroup> {
    let mut pools: Vec<(&str, Vec<&UsageWindow>)> = Vec::new();
    for window in &source.windows {
        let group = label_of(window).unwrap_or_default();
        match pools.iter_mut().find(|(name, _)| *name == group) {
            Some((_, windows)) => windows.push(window),
            None => pools.push((group, vec![window])),
        }
    }
    pools
        .into_iter()
        .map(|(group, mut windows)| {
            windows.sort_by_key(|window| window_minutes(window.kind).unwrap_or(u64::MAX));
            let blocker = blocking(windows.iter().copied(), now);
            let values = windows
                .into_iter()
                .filter(|window| {
                    blocker.is_none_or(|blocker| {
                        std::ptr::eq(blocker, *window) || !lapses_by(window, blocker)
                    })
                })
                .map(|window| {
                    let length = window_minutes(window.kind).map(window_length_label);
                    let reset = window
                        .resets_at
                        .filter(|_| window.percent >= WARNING_PERCENT);
                    let after = match (length, reset.map(|at| countdown(at - now))) {
                        (Some(length), Some(left)) => Some(format!("{length} ({left})")),
                        (length, left) => length.or(left),
                    };
                    ChipValue {
                        after,
                        counts_to: reset,
                        ..named_value(None, window.percent, setting)
                    }
                })
                .collect();
            ValueGroup {
                name: (!group.is_empty()).then(|| group_name(group, &source.windows)),
                values,
            }
        })
        .collect()
}
