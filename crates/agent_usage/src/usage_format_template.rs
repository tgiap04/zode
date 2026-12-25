//! The "Usage format" template that replaces a chip's values: `{key}`
//! placeholders, and `[...]` groups that are left out when a value inside them
//! is missing. Ported from Orca's `usage-format-template.ts` (MIT).

use std::{collections::BTreeMap, fmt::Display};

use chrono::{DateTime, TimeZone, Utc};
use settings::AgentUsagePercent;

use crate::{
    Balance, SourceState, UsageWindow,
    usage_chip_values::{bucket_names, shown_percent},
    usage_countdown::{countdown, window_minutes},
    usage_formats::{format_balance, plan_label},
    usage_order::is_scoped,
    usage_status_copy::provider_name,
};

/// Every placeholder a template can read, empty where the agent has nothing.
pub(crate) type Values = BTreeMap<&'static str, String>;

/// `template` with each known `{key}` replaced; an unknown one stays as typed.
pub(crate) fn render_template(template: &str, values: &Values) -> String {
    substitute(&resolve_groups(template, values), values)
}

/// The key of the placeholder `text` starts with.
fn placeholder(text: &str) -> Option<&str> {
    let inner = text.strip_prefix('{')?;
    let end = inner.find(|character: char| {
        !(character.is_ascii_alphanumeric() || matches!(character, '_' | '.'))
    })?;
    (end > 0 && inner[end..].starts_with('}')).then(|| &inner[..end])
}

fn substitute(text: &str, values: &Values) -> String {
    let mut written = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        written.push_str(&rest[..start]);
        rest = &rest[start..];
        let length = match placeholder(rest) {
            Some(key) => {
                let length = key.len() + 2;
                match values.get(key) {
                    Some(value) => written.push_str(value),
                    None => written.push_str(&rest[..length]),
                }
                length
            }
            None => {
                written.push('{');
                1
            }
        };
        rest = &rest[length..];
    }
    written.push_str(rest);
    written
}

/// Takes the brackets off each group with a placeholder, or the whole group
/// where a value it names is empty. One level: the innermost pair counts.
fn resolve_groups(template: &str, values: &Values) -> String {
    let mut written = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let close = after
            .find(['[', ']'])
            .filter(|close| after[*close..].starts_with(']'));
        let Some(close) = close else {
            written.push_str(&rest[..=open]);
            rest = after;
            continue;
        };
        written.push_str(&rest[..open]);
        let inner = &after[..close];
        let keys: Vec<&str> = inner
            .match_indices('{')
            .filter_map(|(at, _)| placeholder(&inner[at..]))
            .collect();
        if keys.is_empty() {
            written.push_str(&rest[open..open + close + 2]);
        } else if !keys
            .iter()
            .any(|key| values.get(key).is_some_and(String::is_empty))
        {
            written.push_str(&substitute(inner, values));
        }
        rest = &after[close + 1..];
    }
    written.push_str(rest);
    written
}

/// A billing month is 28 to 31 days, give or take an hour of clock change.
const MONTH_MINUTES: std::ops::RangeInclusive<u64> = (28 * 1_440 - 60)..=(31 * 1_440 + 60);

/// The windows behind `{5h}`, `{7d}`, `{fable}` and `{30d}`, in that order.
fn template_windows(source: &SourceState) -> [Option<&UsageWindow>; 4] {
    let agent = source.agent.as_ref();
    let windows = &source.windows;
    let primary = |matches: &dyn Fn(u64) -> bool| {
        let mut found: Option<&UsageWindow> = None;
        for window in windows {
            if !is_scoped(agent, window, windows)
                && window_minutes(window.kind).is_some_and(matches)
                && found.is_none_or(|best| {
                    // Antigravity has a window per pool; the fullest speaks.
                    agent == project::ANTIGRAVITY_AGENT_ID && window.percent > best.percent
                })
            {
                found = Some(window);
            }
        }
        found
    };
    let fable = (agent == project::CLAUDE_CODE_AGENT_ID)
        .then(|| {
            windows
                .iter()
                .find(|window| is_scoped(agent, window, windows))
        })
        .flatten();
    [
        primary(&|minutes| minutes == 300),
        primary(&|minutes| minutes == 10_080),
        fable,
        primary(&|minutes| MONTH_MINUTES.contains(&minutes)),
    ]
}

const KEYS: [[&str; 3]; 4] = [
    ["5h", "5h.reset", "5h.resetAt"],
    ["7d", "7d.reset", "7d.resetAt"],
    ["fable", "fable.reset", "fable.resetAt"],
    ["30d", "30d.reset", "30d.resetAt"],
];

/// The values of one agent's windows, with `resetAt` on `zone`'s clock.
pub(crate) fn template_values<Zone: TimeZone>(
    source: &SourceState,
    percent: AgentUsagePercent,
    now: DateTime<Utc>,
    zone: &Zone,
) -> Values
where
    Zone::Offset: Display,
{
    let agent = source.agent.as_ref();
    let written = |used| format!("{}%", shown_percent(used, percent));
    let plan = source.plan.as_ref();
    let buckets: Vec<String> = bucket_names(source)
        .into_iter()
        .map(|(name, used)| format!("{name} {}", written(used)))
        .collect();
    let mut values = Values::from([
        ("provider", provider_name(agent).to_string()),
        (
            "plan",
            plan.and_then(|plan| plan_label(agent, plan))
                .unwrap_or_default(),
        ),
        ("buckets", buckets.join(" · ")),
        // As in Orca, a prepaid account's alone.
        (
            "balance",
            source
                .balance
                .as_ref()
                .filter(|balance| matches!(balance, Balance::Prepaid(_)))
                .and_then(format_balance)
                .unwrap_or_default(),
        ),
    ]);
    for (window, [used, reset, reset_at]) in template_windows(source).into_iter().zip(KEYS) {
        let resets_at = window.and_then(|window| window.resets_at);
        values.insert(
            used,
            window.map_or_else(String::new, |window| written(window.percent)),
        );
        values.insert(
            reset,
            resets_at.map_or_else(String::new, |at| countdown(at - now)),
        );
        values.insert(
            reset_at,
            resets_at.map_or_else(String::new, |at| {
                at.with_timezone(zone).format("%H:%M").to_string()
            }),
        );
    }
    values
}

/// The reset instants a template can count down to.
pub(crate) fn template_resets(source: &SourceState) -> Vec<DateTime<Utc>> {
    template_windows(source)
        .into_iter()
        .flatten()
        .filter_map(|window| window.resets_at)
        .collect()
}

#[cfg(test)]
#[path = "usage_format_template_tests.rs"]
mod tests;
