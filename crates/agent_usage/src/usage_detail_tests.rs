//! What the detail card says of one agent, state by state, from Orca's
//! `provider-usage-panel.tsx`.

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use project::{
    AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX, CURSOR_AGENT_ID as CURSOR,
    OPENCODE_AGENT_ID as OPENCODE,
};
use settings::AgentUsagePercent;

use super::*;
use crate::{Balance, Credits, Failure, FailureKind, Money, UsageWindow, WindowKind};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
}

fn unread(agent: &str) -> SourceState {
    SourceState::new(AgentId::new(agent.to_string()))
}

fn window(percent: u8, kind: WindowKind, resets_in_minutes: Option<i64>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: resets_in_minutes.map(|minutes| now() + TimeDelta::minutes(minutes)),
        label: None,
        kind,
        short_of_full: false,
    }
}

fn read(agent: &str, windows: Vec<UsageWindow>) -> SourceState {
    SourceState {
        windows,
        fetched_at: Some(now()),
        ..unread(agent)
    }
}

fn failed(mut source: SourceState, failure: Failure) -> SourceState {
    source.failure = Some(failure);
    source
}

fn used(source: &SourceState) -> Card {
    card(source, false, AgentUsagePercent::Used, now())
}

fn numbers(card: &Card) -> (&[DetailWindow], Option<&Extra>, Option<&Note>) {
    match &card.body {
        CardBody::Numbers {
            windows,
            extra,
            note,
        } => (windows, extra.as_ref(), note.as_ref()),
        other => panic!("numbers, not {other:?}"),
    }
}

fn lines(card: &Card) -> Vec<String> {
    numbers(card)
        .0
        .iter()
        .map(|window| match &window.reset {
            Some(reset) => format!("{} · {reset} {}%", window.label, window.percent),
            None => format!("{} {}%", window.label, window.percent),
        })
        .collect()
}

fn claude_windows() -> Vec<UsageWindow> {
    vec![
        window(40, WindowKind::Session, Some(125)),
        window(64, WindowKind::Weekly, Some(3 * 24 * 60 + 2 * 60)),
        UsageWindow {
            label: Some("Fable".into()),
            ..window(12, WindowKind::Weekly, None)
        },
    ]
}

#[test]
fn every_window_is_listed_with_its_name_reset_and_share() {
    let mut source = read(CLAUDE, claude_windows());
    source.plan = Some("max".into());
    let card = used(&source);
    assert_eq!(card.name.as_ref(), "Claude");
    assert_eq!(card.plan.as_deref(), Some("Max"));
    assert_eq!(
        lines(&card),
        [
            "5h · resets in 2h 5m 40%",
            "Weekly · resets in 3d 2h 64%",
            "Fable 12%"
        ]
    );

    let past = read(CODEX, vec![window(3, WindowKind::Session, Some(0))]);
    assert_eq!(lines(&used(&past)), ["5h · resets now 3%"]);
}

#[test]
fn a_month_and_a_plan_total_are_named_as_orca_names_them() {
    let month = WindowKind::Span(std::time::Duration::from_secs(30 * 24 * 60 * 60));
    assert_eq!(
        lines(&used(&read(OPENCODE, vec![window(5, month, None)]))),
        ["Monthly 5%"]
    );
    assert_eq!(
        lines(&used(&read(CURSOR, vec![window(5, month, None)]))),
        ["Plan 5%"]
    );
}

/// The bar fills as the setting states it, and is coloured by what is used.
#[test]
fn the_left_setting_turns_the_share_and_not_the_colour() {
    let source = read(CODEX, vec![window(90, WindowKind::Session, None)]);
    let left = card(&source, false, AgentUsagePercent::Remaining, now());
    let window = &numbers(&left).0[0];
    assert_eq!((window.percent, window.used), (10, 90));
}

#[test]
fn a_spent_week_says_why_the_session_is_of_no_use() {
    let source = read(
        CLAUDE,
        vec![
            window(10, WindowKind::Session, Some(60)),
            window(100, WindowKind::Weekly, Some(120)),
        ],
    );
    let card = used(&source);
    let windows = numbers(&card).0;
    assert_eq!(
        windows[0].blocked.as_deref(),
        Some("Blocked until the weekly limit resets in 2h")
    );
    assert_eq!(windows[1].blocked, None);
}

#[test]
fn updated_says_how_long_ago() {
    for (ago, expected) in [
        (Some(30), "Updated just now"),
        (Some(60), "Updated 1m ago"),
        (Some(59 * 60 + 59), "Updated 59m ago"),
        (Some(2 * 3600), "Updated 2h ago"),
        (Some(50 * 3600), "Updated 50h ago"),
        (None, "Not yet updated"),
    ] {
        let mut source = read(CLAUDE, claude_windows());
        source.fetched_at = ago.map(|seconds| now() - TimeDelta::seconds(seconds));
        assert_eq!(used(&source).updated.as_deref(), Some(expected), "{ago:?}");
    }

    // The clock was set back since: how old they are is not known.
    let mut ahead = read(CLAUDE, claude_windows());
    ahead.fetched_at = Some(now() + TimeDelta::hours(3));
    assert_eq!(used(&ahead).updated.as_deref(), Some(""));

    let source = read(CLAUDE, claude_windows());
    let refreshing = card(&source, true, AgentUsagePercent::Used, now());
    assert_eq!(refreshing.updated.as_deref(), Some("Refreshing…"));
}

#[test]
fn the_extra_section_is_titled_and_worded_by_agent() {
    let money = |minor| Money {
        minor,
        exponent: 2,
        currency: "USD".into(),
    };
    let extra = |agent: &str, balance| {
        let mut source = read(agent, vec![window(1, WindowKind::Session, None)]);
        source.balance = Some(balance);
        numbers(&used(&source)).1.cloned()
    };
    let line = |title, line: &str| {
        Some(Extra::Line {
            title,
            line: line.to_string(),
        })
    };
    let credits = |balance: Option<&str>, unlimited| {
        Balance::Credits(Credits {
            balance: balance.map(|balance| balance.to_string().into()),
            unlimited,
        })
    };

    assert_eq!(
        extra(CODEX, credits(Some("40"), false)),
        line("Credits", "40 credits available")
    );
    assert_eq!(
        extra(CODEX, credits(Some("1"), false)),
        line("Credits", "1 credit available")
    );
    assert_eq!(
        extra(CODEX, credits(None, true)),
        line("Credits", "Unlimited")
    );
    assert_eq!(
        extra(OPENCODE, Balance::Money(money(420))),
        line("Zen balance", "$4.20 available")
    );
    assert_eq!(
        extra(CURSOR, Balance::Money(money(420))),
        line("Balance", "$4.20 available")
    );
    assert_eq!(extra(CURSOR, Balance::Unlimited), None);

    let spend = |spent: Option<i64>, percent, balance: Option<i64>| Balance::Spend {
        spent: spent.map(money),
        limit: money(5000),
        percent,
        balance: balance.map(money),
    };
    assert_eq!(
        extra(CLAUDE, spend(Some(1250), Some(25), Some(300))),
        Some(Extra::Capped {
            title: "Usage credits",
            used: 25,
            percent: 25,
            amounts: "$12.50 / $50.00".to_string(),
            share: "25% used".to_string(),
            balance: Some("Balance $3.00".to_string()),
        })
    );
    assert_eq!(
        extra(CLAUDE, spend(None, None, None)),
        line("Usage credits", "Limit $50.00")
    );
    assert_eq!(
        extra(CLAUDE, spend(None, None, Some(300))),
        line("Usage credits", "$3.00 available")
    );
}

/// Orca replaces whatever the status is called with the one line about the
/// numbers being old ones, and keeps the long message.
#[test]
fn a_failure_beside_numbers_says_they_are_kept() {
    let failure = Failure::new(FailureKind::Network, "made up").on_host(Some("Ubuntu-22.04"));
    let source = failed(read(CLAUDE, claude_windows()), failure);
    assert_eq!(
        numbers(&used(&source)).2,
        Some(&Note {
            label: Some("Refresh failed — showing cached data".into()),
            message: "Claude usage could not be refreshed because the network request failed. \
                      (on Ubuntu-22.04)"
                .into(),
        })
    );

    // Zode's own notices are not failed refreshes.
    let kept = failed(
        read(CLAUDE, claude_windows()),
        Failure::new(FailureKind::Unknown, "from last session"),
    );
    assert_eq!(
        numbers(&used(&kept)).2,
        Some(&Note {
            label: None,
            message: "from last session".into(),
        })
    );
    assert_eq!(numbers(&used(&read(CLAUDE, claude_windows()))).2, None);
}

#[test]
fn a_card_without_numbers_says_why() {
    let failure = Failure::new(FailureKind::Unknown, "it broke");
    let card = used(&failed(unread(CURSOR), failure));
    assert_eq!(
        card.body,
        CardBody::Failed {
            label: "Refresh failed".into(),
            message: "it broke".into(),
        }
    );
    assert_eq!(card.updated, None);

    let settled = Failure::new(
        FailureKind::UsageUnavailable,
        "Cursor reported no usage allowance for this account",
    )
    .unavailable();
    let card = used(&failed(unread(CURSOR), settled));
    assert_eq!(
        card.body,
        CardBody::Unavailable("Cursor reported no usage allowance for this account".into())
    );
    assert_eq!(card.updated, None);

    let card = used(&unread(CURSOR));
    assert_eq!((card.body.clone(), card.updated), (CardBody::NoData, None));
    // The account agents' card keeps its header over an empty body.
    assert_eq!(
        used(&unread(CLAUDE)).updated.as_deref(),
        Some("Not yet updated")
    );
    let reading = super::card(&unread(CURSOR), true, AgentUsagePercent::Used, now());
    assert!(matches!(reading.body, CardBody::Numbers { ref windows, .. } if windows.is_empty()));
}

/// A Codex token that needs signing in again hides the numbers it left.
#[test]
fn a_codex_sign_in_that_lapsed_asks_to_sign_in() {
    let source = failed(
        read(CODEX, claude_windows()),
        Failure::new(FailureKind::StaleToken, "codex asks to sign in again"),
    );
    assert_eq!(
        used(&source).body,
        CardBody::Failed {
            label: "Signed out".into(),
            message: "Sign in to see usage.".into(),
        }
    );
}

/// A card that asks to sign in has no figures to turn round.
#[test]
fn a_sign_in_card_offers_no_side_of_the_figures() {
    let source = failed(
        read(CODEX, claude_windows()),
        Failure::new(FailureKind::StaleToken, "codex asks to sign in again"),
    );
    assert!(!used(&source).offers_unit);
    assert!(used(&read(CODEX, claude_windows())).offers_unit);
}
