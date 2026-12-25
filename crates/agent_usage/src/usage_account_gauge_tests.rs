//! The gauge of an account row and the lines of an account card, state by
//! state, from Orca's `AccountUsageGauge.tsx` and `account-card-usage.tsx`.

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use project::{AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX};
use settings::{AgentUsageDisplay, AgentUsagePercent};

use super::*;
use crate::{Balance, Credits, Failure, FailureKind, UsageWindow, WindowKind};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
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

fn session(percent: u8, resets_in: i64) -> UsageWindow {
    window(percent, WindowKind::Session, Some(resets_in))
}

fn weekly(percent: u8, resets_in: i64) -> UsageWindow {
    window(percent, WindowKind::Weekly, Some(resets_in))
}

fn fable(percent: u8) -> UsageWindow {
    UsageWindow {
        label: Some("Fable".into()),
        ..weekly(percent, 600)
    }
}

fn unread(agent: &str) -> AccountUsage {
    AccountUsage {
        source: SourceState::new(AgentId::new(agent.to_string())),
        reading: false,
    }
}

fn read(agent: &str, windows: Vec<UsageWindow>) -> AccountUsage {
    let mut usage = unread(agent);
    usage.source.windows = windows;
    usage.source.fetched_at = Some(now());
    usage
}

fn failing(mut usage: AccountUsage, kind: FailureKind) -> AccountUsage {
    usage.source.failure = Some(Failure::new(kind, "made up"));
    usage
}

fn reading(mut usage: AccountUsage) -> AccountUsage {
    usage.reading = true;
    usage
}

fn detailed(usage: &AccountUsage) -> Gauge {
    gauge(
        usage,
        AgentUsageDisplay::Detailed,
        AgentUsagePercent::Used,
        now(),
    )
}

fn compact(usage: &AccountUsage) -> Gauge {
    gauge(
        usage,
        AgentUsageDisplay::Compact,
        AgentUsagePercent::Used,
        now(),
    )
}

fn stacked(gauge: Gauge) -> Vec<String> {
    match gauge {
        Gauge::Stacked(rows) => rows
            .into_iter()
            .map(|row| {
                format!(
                    "{} {}% {}",
                    row.label,
                    row.percent,
                    row.reset.unwrap_or_default()
                )
            })
            .collect(),
        other => panic!("stacked rows, not {other:?}"),
    }
}

#[test]
fn the_detailed_mode_stacks_every_window() {
    let usage = read(CLAUDE, vec![session(20, 125), weekly(40, 3000), fable(5)]);
    assert_eq!(
        stacked(detailed(&usage)),
        ["5h 20% 2h 5m", "wk 40% 2d 2h", "Fable 5% 10h"]
    );
    let passed = read(CODEX, vec![session(20, 0)]);
    assert_eq!(stacked(detailed(&passed)), ["5h 20% now"]);
}

/// A scoped window is not the headline, however high.
#[test]
fn the_compact_mode_shows_the_tightest_window_alone() {
    let usage = read(CLAUDE, vec![session(20, 125), weekly(40, 3000), fable(95)]);
    assert_eq!(
        compact(&usage),
        Gauge::Single {
            used: 40,
            percent: 40,
            reset: Some("resets in 2d 2h".to_string()),
        }
    );
    // With several spent, the one that frees the account last.
    let spent = read(CLAUDE, vec![session(100, 125), weekly(100, 3000)]);
    assert_eq!(
        compact(&spent),
        Gauge::Single {
            used: 100,
            percent: 100,
            reset: Some("resets in 2d 2h".to_string()),
        }
    );
}

#[test]
fn a_gauge_without_numbers_says_why() {
    let unreadable = Gauge::Unavailable("Zode couldn't read this account's usage".into());
    assert_eq!(detailed(&reading(unread(CLAUDE))), Gauge::Reading);
    assert_eq!(detailed(&unread(CLAUDE)), unreadable);
    assert_eq!(
        detailed(&failing(unread(CLAUDE), FailureKind::StaleToken)),
        Gauge::Unavailable("Updates when Claude runs".into())
    );
    assert_eq!(
        detailed(&read(CLAUDE, vec![fable(10)])),
        Gauge::NotChecked("Updates the next time Claude runs.".into())
    );
    assert_eq!(detailed(&read(CODEX, Vec::new())), Gauge::Nothing);
    for agent in [CLAUDE, CODEX] {
        assert_eq!(
            detailed(&failing(unread(agent), FailureKind::MissingCredentials)),
            Gauge::Text("Sign in to see usage".into())
        );
    }
    assert_eq!(
        detailed(&failing(unread(CLAUDE), FailureKind::Network)),
        Gauge::Text("Network issue".into())
    );
    let mut settled = failing(unread(CODEX), FailureKind::UsageUnavailable);
    if let Some(failure) = &mut settled.source.failure {
        failure.unavailable = true;
    }
    assert_eq!(detailed(&settled), unreadable);

    // Numbers on screen stay while they are read again.
    let again = reading(read(CODEX, vec![session(20, 60)]));
    assert_eq!(stacked(detailed(&again)).len(), 1);
}

fn summarised(usage: &AccountUsage, setting: AgentUsagePercent) -> Vec<(String, String, bool)> {
    match summary(usage, setting, now()) {
        Summary::Rows(rows) => rows
            .into_iter()
            .map(|row| (row.period, row.value, row.stale))
            .collect(),
        other => panic!("rows, not {other:?}"),
    }
}

fn row(period: &str, value: &str, stale: bool) -> (String, String, bool) {
    (period.to_string(), value.to_string(), stale)
}

#[test]
fn an_account_card_states_the_week_and_then_the_session() {
    let usage = read(CODEX, vec![session(20, 60), weekly(64, 600)]);
    assert_eq!(
        summarised(&usage, AgentUsagePercent::Used),
        [
            row("Weekly", "64% used", false),
            row("5h", "20% used", false)
        ]
    );
    assert_eq!(
        summarised(&usage, AgentUsagePercent::Remaining),
        [
            row("Weekly", "36% left", false),
            row("5h", "80% left", false)
        ]
    );
}

#[test]
fn a_figure_is_stale_after_a_failure_or_a_passed_reset() {
    let failed = failing(read(CODEX, vec![weekly(1, 60)]), FailureKind::Network);
    assert!(summarised(&failed, AgentUsagePercent::Used)[0].2);
    let passed = read(CODEX, vec![weekly(1, 0)]);
    assert!(summarised(&passed, AgentUsagePercent::Used)[0].2);
    let untouched = read(CODEX, vec![weekly(0, 0)]);
    assert!(!summarised(&untouched, AgentUsagePercent::Used)[0].2);
}

#[test]
fn an_account_card_without_windows_says_why() {
    let card = |usage: &AccountUsage| summary(usage, AgentUsagePercent::Used, now());
    assert_eq!(card(&reading(unread(CODEX))), Summary::Reading);
    assert_eq!(
        card(&unread(CODEX)),
        Summary::Unavailable("Zode couldn't read this account's usage".into())
    );
    assert_eq!(
        card(&failing(unread(CLAUDE), FailureKind::StaleToken)),
        Summary::Unavailable("Updates when Claude runs".into())
    );
    assert_eq!(
        card(&read(CLAUDE, vec![fable(10)])),
        Summary::NotChecked("Updates the next time Claude runs.".into())
    );
    assert_eq!(
        card(&read(CODEX, Vec::new())),
        Summary::Text("No usage data".into())
    );
    let mut credits = read(CODEX, Vec::new());
    credits.source.balance = Some(Balance::Credits(Credits {
        balance: Some("40".into()),
        unlimited: false,
    }));
    assert_eq!(card(&credits), Summary::Text("40 credits".into()));
    assert_eq!(
        card(&failing(unread(CODEX), FailureKind::Network)),
        Summary::Text("Network issue".into())
    );
}

#[test]
fn the_bar_of_a_blocked_window_takes_no_health_colour() {
    use crate::UsageTone;

    assert_eq!(bar_tone(10, false), Some(UsageTone::Healthy));
    assert_eq!(bar_tone(95, false), Some(UsageTone::Urgent));
    assert_eq!(bar_tone(10, true), None);
    assert_eq!(bar_tone(100, true), None);
}

#[test]
fn a_spend_bar_is_coloured_only_near_its_cap() {
    use crate::UsageTone;

    assert_eq!(spend_tone(10), None);
    assert_eq!(spend_tone(85), Some(UsageTone::Warning));
    assert_eq!(spend_tone(95), Some(UsageTone::Urgent));
}
