//! One test per row state and wording of the popover, in both display modes.

use chrono::{DateTime, Local, TimeDelta, TimeZone as _, Utc};
use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE,
    CODEX_AGENT_ID as CODEX, OPENCODE_AGENT_ID as OPENCODE,
};
use settings::{AgentUsageDisplay, AgentUsagePercent};

use super::*;
use crate::{
    ApiSpend, Balance, Failure, FailureKind, Money, UsageWindow, WindowKind, api_spend,
    usage_roster_windows::{Lead, lead_is_shown},
};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
}

fn unread(agent: &str) -> SourceState {
    SourceState::new(AgentId::new(agent.to_string()))
}

fn read(agent: &str, windows: Vec<UsageWindow>) -> SourceState {
    SourceState {
        windows,
        fetched_at: Some(now()),
        ..unread(agent)
    }
}

fn failed(agent: &str, kind: FailureKind, message: &'static str) -> SourceState {
    SourceState {
        failure: Some(Failure::new(kind, message)),
        ..unread(agent)
    }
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

fn labelled(label: &'static str, window: UsageWindow) -> UsageWindow {
    UsageWindow {
        label: Some(label.into()),
        ..window
    }
}

fn session(percent: u8, resets_in: i64) -> UsageWindow {
    window(percent, WindowKind::Session, Some(resets_in))
}

fn weekly(percent: u8, resets_in: i64) -> UsageWindow {
    window(percent, WindowKind::Weekly, Some(resets_in))
}

fn fable(percent: u8, resets_in: i64) -> UsageWindow {
    labelled("Fable", weekly(percent, resets_in))
}

fn options(display: AgentUsageDisplay) -> RowOptions {
    RowOptions {
        display,
        percent: AgentUsagePercent::Used,
        now: now(),
    }
}

fn detailed() -> RowOptions {
    options(AgentUsageDisplay::Detailed)
}

fn compact() -> RowOptions {
    options(AgentUsageDisplay::Compact)
}

fn status(source: &SourceState, options: &RowOptions) -> Status {
    match roster_row(source, options).body {
        RowBody::Status(status) => status,
        other => panic!("a row without numbers, not {other:?}"),
    }
}

fn hint_of(status: &Status) -> Option<&str> {
    status.hint.as_ref().map(|hint| hint.as_ref())
}

/// The detailed row as lines: the reset, then each window.
fn lines(source: &SourceState, options: &RowOptions) -> Vec<String> {
    match roster_row(source, options).body {
        RowBody::Detailed { reset, meters } => reset
            .into_iter()
            .chain(meters.iter().map(|meter| {
                let blocked = if meter.blocked { " (blocked)" } else { "" };
                format!("{} {}%{blocked}", meter.label, meter.percent)
            }))
            .collect(),
        other => panic!("a detailed row, not {other:?}"),
    }
}

fn hints(source: &SourceState) -> Vec<Option<String>> {
    match roster_row(source, &detailed()).body {
        RowBody::Detailed { meters, .. } => meters.into_iter().map(|meter| meter.hint).collect(),
        other => panic!("a detailed row, not {other:?}"),
    }
}

/// The right side of a compact row, as a person reads it.
fn right_side(source: &SourceState) -> String {
    let body = roster_row(source, &compact()).body;
    let RowBody::Compact(usage) = body else {
        panic!("a compact row, not {body:?}");
    };
    match usage {
        CompactUsage::Headline { lead, pool, meter } => {
            let lead = lead.map(|lead| match lead {
                Lead::Reset(reset) => reset,
                Lead::Flag { text, .. } => format!("[{text}]"),
            });
            [lead, pool, Some(format!("{}%", meter.percent))]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
        }
        CompactUsage::ScopedOnly(meter) => format!("{} {}%", meter.label, meter.percent),
        CompactUsage::NotChecked => "No reading yet".to_string(),
    }
}

#[test]
fn an_agent_not_yet_read_is_loading() {
    let loading = status(&unread(CLAUDE), &detailed());
    assert_eq!(loading.text.as_ref(), "Loading usage…");
    assert!(!loading.dashes && !loading.sign_in);
    assert!(status(&unread(ANTIGRAVITY), &compact()).dashes);
}

/// A good reading whose windows have all passed their reset.
#[test]
fn a_read_that_left_no_window_has_no_usage_data() {
    let empty = read(CLAUDE, Vec::new());
    assert_eq!(status(&empty, &detailed()).text.as_ref(), "No usage data");
}

#[test]
fn a_signed_out_agent_offers_to_sign_in() {
    let claude = failed(
        CLAUDE,
        FailureKind::MissingCredentials,
        "no Claude Code sign-in was found on this machine",
    );
    let row = roster_row(&claude, &detailed());
    assert!(row.signs_in() && !row.offers_refresh);
    let signed_out = status(&claude, &detailed());
    assert_eq!(signed_out.text.as_ref(), "not signed in");
    assert_eq!(
        hint_of(&signed_out),
        Some("no Claude Code sign-in was found on this machine")
    );

    // Words say it where no kind does; a kind is believed over words.
    let by_words = failed(CODEX, FailureKind::Unknown, "Please log in again");
    assert_eq!(status(&by_words, &compact()).text.as_ref(), "not signed in");
    let network = failed(CODEX, FailureKind::Network, "not logged in to the proxy");
    assert_eq!(status(&network, &compact()).text.as_ref(), "Network issue");
}

/// Orca's `unavailable` against its `error`: nothing is to be had, whatever
/// the kind, so no read is offered.
#[test]
fn a_settled_answer_reads_as_unavailable_for_every_agent() {
    for (agent, kind, message) in [
        (
            ANTIGRAVITY,
            FailureKind::CliUnavailable,
            "needs agy 1.2.3 or newer",
        ),
        (
            project::CURSOR_AGENT_ID,
            FailureKind::UsageUnavailable,
            "Cursor reported no usage allowance for this account",
        ),
        (
            project::COPILOT_AGENT_ID,
            FailureKind::NoSubscription,
            "Copilot CLI login found, but no credits",
        ),
        (
            project::COPILOT_AGENT_ID,
            FailureKind::RateLimited,
            "asked too often",
        ),
    ] {
        let mut source = unread(agent);
        source.failure = Some(Failure::new(kind, message).unavailable());
        assert!(
            !roster_row(&source, &detailed()).offers_refresh,
            "{agent} {kind:?}"
        );
        let shown = status(&source, &detailed());
        assert_eq!(shown.text.as_ref(), "Usage unavailable", "{agent} {kind:?}");
        assert_eq!(hint_of(&shown), Some(message), "{agent} {kind:?}");
    }
}

/// An unlimited seat is a good reading with its plan and no window.
#[test]
fn an_unlimited_seat_has_no_usage_data_beside_its_plan() {
    let mut seat = read(project::CURSOR_AGENT_ID, Vec::new());
    seat.balance = Some(Balance::Unlimited);
    seat.plan = Some("enterprise".into());
    let row = roster_row(&seat, &detailed());
    assert_eq!(row.plan.as_deref(), Some("Enterprise"));
    assert_eq!(status(&seat, &detailed()).text.as_ref(), "No usage data");
}

#[test]
fn a_failure_reads_as_its_label_with_the_long_message_on_hover() {
    let mut antigravity = failed(
        ANTIGRAVITY,
        FailureKind::UsageUnavailable,
        "the agy usage query timed out",
    );
    let shown = status(&antigravity, &detailed());
    assert_eq!(shown.text.as_ref(), "Refresh failed");
    assert_eq!(hint_of(&shown), Some("the agy usage query timed out"));
    assert!(shown.dashes);
    assert!(roster_row(&antigravity, &detailed()).offers_refresh);

    if let Some(failure) = &mut antigravity.failure {
        failure.host = Some("Ubuntu-22.04".into());
    }
    assert_eq!(
        hint_of(&status(&antigravity, &detailed())),
        Some("the agy usage query timed out (on Ubuntu-22.04)")
    );

    // Nothing more to say than the row does.
    let same = failed(CLAUDE, FailureKind::Unknown, "from last session");
    assert_eq!(status(&same, &detailed()).hint, None);
}

fn spending(tokens: u64, cost_in_millionths: Option<i64>) -> SourceState {
    SourceState {
        api_spend: Some(ApiSpend {
            day: api_spend::day_of(now(), &Local),
            cost: cost_in_millionths.map(|minor| Money {
                minor,
                exponent: 6,
                currency: "USD".into(),
            }),
            partly_unpriced: false,
            tokens,
            prices_known: true,
        }),
        ..failed(OPENCODE, FailureKind::Unknown, "billed per token")
    }
}

#[test]
fn an_api_key_row_states_todays_spend() {
    let priced = spending(1_200_000, Some(4_200_000));
    assert_eq!(roster_row(&priced, &compact()).name.as_ref(), "OpenCode");
    assert_eq!(status(&priced, &compact()).text.as_ref(), "~$4.20 today");
    let shown = status(&priced, &detailed());
    assert_eq!(shown.text.as_ref(), "API key · est.");
    assert_eq!(shown.second.as_deref(), Some("today ~$4.20 · 1.2M tok"));

    let unpriced = spending(1_200_000, None);
    assert_eq!(
        status(&unpriced, &compact()).text.as_ref(),
        "1.2M tok today"
    );
    assert_eq!(
        status(&unpriced, &detailed()).second.as_deref(),
        Some("today 1.2M tok")
    );
}

/// A figure held over midnight is yesterday's.
#[test]
fn yesterdays_spend_is_not_stated() {
    let mut old = spending(10, None);
    if let Some(spend) = &mut old.api_spend {
        spend.day = spend.day.pred_opt().unwrap();
    }
    let row = roster_row(&old, &compact());
    assert_eq!(row.name.as_ref(), "OpenCode Go");
    assert_eq!(status(&old, &compact()).text.as_ref(), "Refresh failed");
}

#[test]
fn money_stands_where_there_are_no_windows() {
    let source = SourceState {
        balance: Some(Balance::Money(Money {
            minor: 500,
            exponent: 2,
            currency: "USD".into(),
        })),
        ..read(CODEX, Vec::new())
    };
    for options in [compact(), detailed()] {
        assert_eq!(
            roster_row(&source, &options).body,
            RowBody::Balance("$5.00 bal".to_string())
        );
    }
}

#[test]
fn the_plan_is_named_after_the_agent() {
    let mut claude = read(CLAUDE, vec![session(1, 60)]);
    claude.plan = Some("max_5x".into());
    let row = roster_row(&claude, &compact());
    assert_eq!(row.name.as_ref(), "Claude");
    assert_eq!(row.plan.as_deref(), Some("Max"));

    let mut limited = failed(CODEX, FailureKind::RateLimited, "rate limited");
    limited.failure = limited
        .failure
        .map(|failure| failure.on_plan(Some("chatgpt_plus".into())));
    assert_eq!(
        roster_row(&limited, &compact()).plan.as_deref(),
        Some("ChatGPT Plus")
    );
}

#[test]
fn a_detailed_row_names_every_window_and_the_next_reset() {
    let claude = read(
        CLAUDE,
        vec![
            fable(38, 3 * 1_440),
            weekly(41, 6 * 1_440 + 420),
            session(64, 125),
        ],
    );
    assert_eq!(
        lines(&claude, &detailed()),
        ["Resets in 2h 5m", "5h 64%", "wk 41%", "Fable 38%"]
    );
    let left = RowOptions {
        percent: AgentUsagePercent::Remaining,
        ..detailed()
    };
    assert_eq!(
        lines(&claude, &left),
        ["Resets in 2h 5m", "5h 36%", "wk 59%", "Fable 62%"]
    );
    assert_eq!(
        hints(&claude),
        [None, None, Some("Fable weekly limit: 38% used".to_string())]
    );
}

/// A reset that has passed in kept numbers does not hide the one ahead.
#[test]
fn the_reset_said_is_the_soonest_ahead() {
    let passed = read(CODEX, vec![session(10, -5), weekly(10, 90)]);
    assert_eq!(lines(&passed, &detailed())[0], "Resets in 1h 30m");
    let all_passed = read(CODEX, vec![session(10, -5)]);
    assert_eq!(lines(&all_passed, &detailed())[0], "Resets now");
    let none = read(CODEX, vec![window(10, WindowKind::Session, None)]);
    assert_eq!(lines(&none, &detailed()), ["5h 10%"]);
}

#[test]
fn a_window_that_frees_nothing_before_a_spent_one_is_blocked() {
    let claude = read(CLAUDE, vec![session(20, 60), weekly(100, 3 * 1_440 + 120)]);
    assert_eq!(
        lines(&claude, &detailed()),
        ["Resets in 3d 2h", "5h 20% (blocked)", "wk 100%"]
    );
    assert_eq!(
        hints(&claude)[0].as_deref(),
        Some("Blocked until the weekly limit resets in 3d 2h")
    );
    assert_eq!(right_side(&claude), "3d 2h 100%");

    let unknown = read(
        CODEX,
        vec![
            window(20, WindowKind::Session, None),
            window(100, WindowKind::Weekly, None),
        ],
    );
    assert_eq!(
        hints(&unknown)[0].as_deref(),
        Some("Blocked until the weekly limit resets")
    );
}

/// The session outlasts nothing here: it is the one spent.
#[test]
fn the_blocker_s_reset_is_the_one_a_compact_row_names() {
    let claude = read(CLAUDE, vec![session(100, 30), weekly(100, 2 * 1_440)]);
    assert_eq!(
        lines(&claude, &detailed()),
        ["Resets in 2d", "5h 100% (blocked)", "wk 100%"]
    );
    assert_eq!(right_side(&claude), "2d 100%");
}

#[test]
fn a_model_week_is_blocked_and_blocks_nothing() {
    let spent_model = read(CLAUDE, vec![session(10, 60), fable(100, 1_440)]);
    assert!(
        !lines(&spent_model, &detailed())
            .iter()
            .any(|line| line.ends_with("(blocked)"))
    );
}

#[test]
fn money_left_to_spend_blocks_nothing() {
    let mut claude = read(CLAUDE, vec![session(20, 60), weekly(100, 1_440)]);
    claude.balance = Some(Balance::Money(Money {
        minor: 500,
        exponent: 2,
        currency: "USD".into(),
    }));
    assert!(
        !lines(&claude, &detailed())
            .iter()
            .any(|line| line.ends_with("(blocked)"))
    );
}

fn pools() -> SourceState {
    read(
        ANTIGRAVITY,
        vec![
            labelled("Gemini Models", weekly(100, 1_440)),
            labelled("Gemini Models", session(20, 60)),
            labelled("Claude and GPT models", session(95, 90)),
        ],
    )
}

/// A spent pool blocks its own windows and no other pool's.
#[test]
fn pools_are_listed_by_name_and_blocked_each_by_its_own() {
    assert_eq!(
        lines(&pools(), &detailed()),
        [
            "Resets in 1h 30m",
            "Gemini 5h 20% (blocked)",
            "Gemini wk 100%",
            "Claude/GPT 5h 95%",
        ]
    );
    assert_eq!(
        hints(&pools()),
        [
            Some(
                "Gemini · 5h: 20% used. Blocked until the Gemini weekly limit resets in 1d"
                    .to_string()
            ),
            Some("Gemini · Weekly: 100% used".to_string()),
            Some("Claude/GPT · 5h: 95% used".to_string()),
        ]
    );
}

#[test]
fn a_compact_row_names_its_pool_and_flags_the_other_one_even_when_urgent() {
    assert_eq!(right_side(&pools()), "[Claude/GPT 95%] Gemini 100%");
}

#[test]
fn a_scoped_window_takes_the_reset_s_place_from_ninety() {
    let row = |headline: u8, scoped: u8| {
        right_side(&read(
            CLAUDE,
            vec![session(headline, 60), fable(scoped, 1_440)],
        ))
    };
    assert_eq!(row(89, 89), "1h 89%");
    assert_eq!(row(89, 90), "[Fable 90%] 89%");
    assert_eq!(row(90, 89), "1h 90%");
    assert_eq!(row(90, 90), "1h 90%");
}

#[test]
fn only_scoped_windows_are_named_and_shown() {
    let claude = read(CLAUDE, vec![fable(40, 60)]);
    assert_eq!(right_side(&claude), "Fable 40%");
}

#[test]
fn a_narrow_panel_drops_the_reset_and_then_the_flag() {
    let reset = Lead::Reset("2h".to_string());
    let flag = Lead::Flag {
        text: "Fable 93%".to_string(),
        hint: None,
    };
    assert!(lead_is_shown(&reset, false, 340.));
    assert!(!lead_is_shown(&reset, false, 339.));
    // The flag gives way only to a pool's name.
    assert!(lead_is_shown(&flag, true, 380.));
    assert!(!lead_is_shown(&flag, true, 379.));
    assert!(lead_is_shown(&flag, false, 379.));
}

/// Orca lists what the bar may show, in the bar's order.
#[test]
fn the_rows_are_the_bar_s_agents_in_the_bar_s_order() {
    let sources = [
        read(CLAUDE, vec![session(10, 60)]),
        read(CODEX, vec![session(80, 60)]),
        SourceState::new_absent(AgentId::new(OPENCODE.to_string())),
        read(ANTIGRAVITY, vec![session(90, 60)]),
    ];
    let mut settings = crate::tests::all_agents_shown();
    settings.antigravity_usage_button = false;
    let listed: Vec<_> = roster_rows(
        &sources,
        &settings,
        &crate::usage_chips::tests::compact(),
        now(),
    )
    .into_iter()
    .map(|row| row.agent.as_ref().to_string())
    .collect();
    assert_eq!(listed, [CODEX, CLAUDE]);
}

/// The accounts page says nothing of these two, so there is nowhere to lead.
#[test]
fn an_agent_with_no_place_on_the_accounts_page_leads_nowhere() {
    for (agent, leads) in [
        (crate::usage_agents::KIMI_AGENT_ID, false),
        (crate::usage_agents::MUSE_AGENT_ID, false),
        (crate::usage_agents::GROK_AGENT_ID, true),
        (project::ANTIGRAVITY_AGENT_ID, true),
        (CODEX, true),
    ] {
        let source = failed(agent, FailureKind::MissingCredentials, "run it once");
        let row = roster_row(&source, &detailed());
        assert_eq!(row.signs_in(), leads, "{agent}");
        assert_eq!(
            status(&source, &detailed()).text.as_ref(),
            "not signed in",
            "{agent}"
        );
    }
}
