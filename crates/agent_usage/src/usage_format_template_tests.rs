//! The table of Orca's `usage-format-template.test.ts`, and the group and
//! placeholder rules it relies on.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use project::AgentId;

use super::*;
use crate::{UsageWindow, WindowKind};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn source(agent: &str, windows: Vec<UsageWindow>) -> SourceState {
    let mut source = SourceState::new(AgentId::new(agent.to_string()));
    source.windows = windows;
    source.fetched_at = Some(now());
    source
}

fn window(percent: u8, kind: WindowKind, resets_at: Option<DateTime<Utc>>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    }
}

fn values(source: &SourceState) -> Values {
    template_values(source, AgentUsagePercent::Used, now(), &Utc)
}

fn read<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map_or("<no key>", String::as_str)
}

#[test]
fn a_known_reset_is_a_countdown_and_a_clock() {
    let claude = source(
        project::CLAUDE_CODE_AGENT_ID,
        vec![window(
            14,
            WindowKind::Session,
            Some(now() + TimeDelta::minutes(195)),
        )],
    );
    let values = values(&claude);
    assert_eq!(read(&values, "5h"), "14%");
    assert_eq!(read(&values, "5h.reset"), "3h 15m");
    assert_eq!(read(&values, "5h.resetAt"), "13:15");
    assert_eq!(read(&values, "provider"), "Claude");
    assert_eq!(read(&values, "7d"), "");
}

#[test]
fn a_reset_in_the_past_reads_now_with_its_clock() {
    let claude = source(
        project::CLAUDE_CODE_AGENT_ID,
        vec![window(
            14,
            WindowKind::Session,
            DateTime::from_timestamp(0, 0),
        )],
    );
    let values = values(&claude);
    assert_eq!(read(&values, "5h.reset"), "now");
    assert_eq!(read(&values, "5h.resetAt"), "00:00");
}

#[test]
fn a_missing_reset_takes_its_groups_with_it() {
    let claude = source(
        project::CLAUDE_CODE_AGENT_ID,
        vec![window(14, WindowKind::Session, None)],
    );
    let values = values(&claude);
    assert_eq!(read(&values, "5h.reset"), "");
    assert_eq!(read(&values, "5h.resetAt"), "");
    assert_eq!(
        render_template("{5h}[ ({5h.reset})][ @ {5h.resetAt}]", &values),
        "14%"
    );
}

/// A calendar month is 28 to 31 days, give or take an hour of clock change.
#[test]
fn a_billing_month_of_any_length_is_the_thirty_day_window() {
    let resets_at = now() + TimeDelta::minutes(195);
    for days in [28, 31] {
        let cursor = source(
            project::CURSOR_AGENT_ID,
            vec![window(
                42,
                WindowKind::Span(Duration::from_secs(days * 86_400)),
                Some(resets_at),
            )],
        );
        let values = values(&cursor);
        assert_eq!(read(&values, "30d"), "42%", "{days} days");
        assert_eq!(read(&values, "30d.reset"), "3h 15m");
        assert_eq!(read(&values, "30d.resetAt"), "13:15");
        assert_eq!(
            render_template("{provider}[ | 30d: {30d}]", &values),
            "Cursor | 30d: 42%"
        );
        assert_eq!(template_resets(&cursor), vec![resets_at]);
    }
}

#[test]
fn a_group_is_left_out_only_when_a_known_value_inside_it_is_empty() {
    let values = Values::from([("5h", "14%".to_string()), ("7d", String::new())]);
    for (template, expected) in [
        ("{5h}[ / {7d}]", "14%"),
        ("[5h {5h}]  [7d {7d}]", "5h 14%  "),
        ("[{5h} {7d}]", ""),
        ("[no placeholder]", "[no placeholder]"),
        ("{nope} [{nope}] {5h}", "{nope} {nope} 14%"),
        ("[a [{5h}] b]", "[a 14% b]"),
        ("{5h", "{5h"),
        ("{} {a b}", "{} {a b}"),
    ] {
        assert_eq!(render_template(template, &values), expected, "{template}");
    }
}

#[test]
fn a_template_reads_the_plan_the_scoped_window_and_the_named_pools() {
    let mut claude = source(
        project::CLAUDE_CODE_AGENT_ID,
        vec![UsageWindow {
            label: Some("Fable".into()),
            ..window(38, WindowKind::Weekly, None)
        }],
    );
    claude.plan = Some("max_20x".into());
    let claude_values = template_values(&claude, AgentUsagePercent::Remaining, now(), &Utc);
    assert_eq!(read(&claude_values, "plan"), "Ultra");
    assert_eq!(read(&claude_values, "fable"), "62%");
    assert_eq!(read(&claude_values, "7d"), "");
    assert_eq!(read(&claude_values, "balance"), "");

    let named = |tag, name, percent| window(percent, WindowKind::Named { tag, name }, None);
    let copilot = source(
        project::COPILOT_AGENT_ID,
        vec![
            named("pr", "Premium requests", 30),
            named("chat", "Chat", 5),
        ],
    );
    assert_eq!(read(&values(&copilot), "buckets"), "AIC 30% · Chat 5%");
}

#[test]
fn a_template_reads_what_is_left_of_a_prepaid_account() {
    let money = |minor| crate::Money {
        minor,
        exponent: 2,
        currency: "USD".into(),
    };
    let mut deepseek = source(crate::DEEPSEEK_AGENT_ID, Vec::new());
    deepseek.balance = Some(crate::Balance::Prepaid(crate::Prepaid {
        available: true,
        entries: vec![crate::PrepaidEntry {
            total: money(1450),
            granted: money(0),
            topped_up: money(1450),
        }],
    }));
    assert_eq!(read(&values(&deepseek), "balance"), "$14.50");
}

#[test]
fn antigravity_reads_its_gemini_pool_for_the_five_hours_and_the_week() {
    let pool = |group: &str, percent, kind| UsageWindow {
        label: Some(group.to_string().into()),
        ..window(percent, kind, None)
    };
    let antigravity = source(
        project::ANTIGRAVITY_AGENT_ID,
        vec![
            pool("Gemini Models", 10, WindowKind::Session),
            pool("Gemini Models", 20, WindowKind::Weekly),
            pool("Claude and GPT models", 90, WindowKind::Session),
        ],
    );
    let values = values(&antigravity);
    assert_eq!(read(&values, "5h"), "10%");
    assert_eq!(read(&values, "7d"), "20%");
}
