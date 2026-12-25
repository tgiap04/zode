//! One test per row of the chip's state table, in its order.

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use project::AgentId;
use settings::{AgentUsageDisplay, AgentUsagePercent};

use super::*;
use crate::{
    ApiSpend, Balance, Failure, FailureKind, Money, Outcome, Reading, UsageWindow, WindowKind,
    api_spend, claude, codex,
};

pub(super) fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
}

pub(super) fn source(agent: &str) -> SourceState {
    SourceState::new(AgentId::new(agent.to_string()))
}

pub(super) fn window(percent: u8, kind: WindowKind, resets_in: Option<i64>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: resets_in.map(|minutes| now() + TimeDelta::minutes(minutes)),
        label: None,
        kind,
        short_of_full: false,
    }
}

pub(super) fn options(display: AgentUsageDisplay) -> ChipOptions<'static> {
    ChipOptions {
        display,
        percent: AgentUsagePercent::Used,
        template: "",
        says_why: false,
        fetching: false,
        saved: &[],
    }
}

pub(crate) fn detailed() -> ChipOptions<'static> {
    options(AgentUsageDisplay::Detailed)
}

pub(crate) fn compact() -> ChipOptions<'static> {
    options(AgentUsageDisplay::Compact)
}

/// The chip as a line of text: what a person reads left to right.
pub(crate) fn text(chip: &Chip) -> String {
    let mut parts = Vec::new();
    match &chip.body {
        ChipBody::Pending(mark) => parts.push(mark.to_string()),
        ChipBody::Dash => parts.push("--".to_string()),
        ChipBody::Alert => parts.push("!".to_string()),
        ChipBody::Status(label) => parts.push(label.to_string()),
        ChipBody::Spend { amount, unit, .. } => {
            parts.push(format!("{amount} {unit}").trim_end().to_string())
        }
        ChipBody::Template(rendered) => parts.push(rendered.clone()),
        ChipBody::Values(groups) => {
            let groups: Vec<String> = groups
                .iter()
                .map(|group| {
                    let values: Vec<String> = group
                        .values
                        .iter()
                        .map(|value| {
                            [
                                value.name.clone(),
                                Some(format!("{}%", value.percent)),
                                value.after.clone(),
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" ")
                        })
                        .collect();
                    let values = values.join(" · ");
                    match &group.name {
                        Some(name) => format!("{name} {values}"),
                        None => values,
                    }
                })
                .collect();
            if !groups.is_empty() {
                parts.push(groups.join(" | "));
            }
        }
    }
    parts.extend(chip.balance.clone());
    parts.join(" · ")
}

pub(super) fn drawn(source: &SourceState, options: &ChipOptions, width: ChipWidth) -> Chip {
    chip(source, options, now(), width).expect("a chip")
}

fn full(source: &SourceState) -> Chip {
    drawn(source, &detailed(), ChipWidth::Full)
}

fn failed(agent: &str, outcome: Outcome) -> SourceState {
    let mut source = source(agent);
    source.apply(outcome, now());
    source
}

fn claude_failed(unavailable: claude::Unavailable) -> SourceState {
    failed(
        project::CLAUDE_CODE_AGENT_ID,
        Outcome::from_claude(Err(unavailable), None),
    )
}

fn codex_failed(unavailable: codex::Unavailable) -> SourceState {
    failed(
        project::CODEX_AGENT_ID,
        Outcome::from_codex(Err(unavailable), None),
    )
}

fn read_then(agent: &str, read_minutes_ago: i64, failure: Outcome) -> SourceState {
    let mut source = source(agent);
    source.apply(
        Outcome::Windows(Reading::from(vec![window(
            40,
            WindowKind::Session,
            Some(600),
        )])),
        now() - TimeDelta::minutes(read_minutes_ago),
    );
    source.apply(failure, now());
    source
}

#[test]
fn an_unread_agent_holds_its_place_only_while_a_read_is_under_way() {
    let reading = ChipOptions {
        fetching: true,
        ..detailed()
    };
    let claude = source(project::CLAUDE_CODE_AGENT_ID);
    let antigravity = source(project::ANTIGRAVITY_AGENT_ID);
    assert_eq!(text(&drawn(&claude, &reading, ChipWidth::Full)), "···");
    assert_eq!(text(&drawn(&antigravity, &reading, ChipWidth::Full)), "--");
    assert_eq!(chip(&claude, &detailed(), now(), ChipWidth::Full), None);
    let absent = SourceState::new_absent(claude.agent);
    assert_eq!(chip(&absent, &reading, now(), ChipWidth::Full), None);
}

fn spending(spend: ApiSpend) -> SourceState {
    let mut source = codex_failed(codex::Unavailable::Failed(
        "chatgpt authentication required to read rate limits".into(),
    ));
    source.api_spend = Some(spend);
    source
}

fn spend(dollars_in_cents: Option<i64>, tokens: u64) -> ApiSpend {
    ApiSpend {
        day: api_spend::day_of(now(), &chrono::Local),
        cost: dollars_in_cents.map(|cents| Money {
            minor: cents,
            exponent: 2,
            currency: "USD".into(),
        }),
        partly_unpriced: false,
        tokens,
        prices_known: true,
    }
}

#[test]
fn an_api_key_sign_in_shows_today_s_spend_shortened_when_narrow() {
    let money = spending(spend(Some(420), 1_500_000));
    let chip = full(&money);
    assert_eq!(text(&chip), "~$4.20 today");
    assert!(!chip.percentage);
    assert_eq!(
        chip.tooltip.as_deref(),
        Some(
            "Codex · API key\nToday on this machine: ~$4.20 · 1.5M tokens\n\
             Estimated at API list prices"
        )
    );
    assert_eq!(
        text(&drawn(&money, &detailed(), ChipWidth::NoBar)),
        "~$4.20"
    );

    let tokens = spending(spend(None, 1_200_000));
    assert_eq!(text(&full(&tokens)), "1.2M tok today");
    assert_eq!(
        text(&drawn(&tokens, &compact(), ChipWidth::Headline)),
        "1.2M tok"
    );
    assert_eq!(
        full(&tokens).tooltip.as_deref(),
        Some(
            "Codex · API key\nToday on this machine: 1.2M tokens\n\
             Cost unknown: no list price for this model"
        )
    );

    let idle = full(&spending(spend(None, 0)));
    assert!(matches!(idle.body, ChipBody::Spend { idle: true, .. }));
    assert_eq!(
        idle.tooltip.as_deref(),
        Some("Codex · API key\nToday: no usage yet")
    );
}

#[test]
fn a_spend_partly_without_a_price_says_it_is_at_least_that() {
    let mut partly = spend(Some(420), 2_000);
    partly.partly_unpriced = true;
    let chip = full(&spending(partly));
    assert_eq!(text(&chip), "~$4.20+ today");
    assert!(chip.tooltip.expect("a title").ends_with(
        "Estimated at API list prices. Some models have no price, so the real cost is higher."
    ));
}

/// A figure held over midnight is yesterday's, and is not drawn.
#[test]
fn yesterday_s_spend_is_not_drawn() {
    let mut held = spend(Some(420), 2_000);
    held.day = held.day.pred_opt().expect("a day before");
    let held = spending(held);
    assert_eq!(chip(&held, &detailed(), now(), ChipWidth::Full), None);

    let saved = [held.agent.clone()];
    let with_account = ChipOptions {
        saved: &saved,
        ..detailed()
    };
    let chip = drawn(&held, &with_account, ChipWidth::Full);
    assert_eq!(text(&chip), "--");
    assert_eq!(chip.tooltip.as_deref(), Some("Codex: Usage unavailable"));
}

/// With nothing billed to show, a sign-in that has no plan has nothing to say,
/// unless there is a saved account to move to from the panel.
#[test]
fn a_key_billed_sign_in_without_a_spend_figure_is_left_off_unless_an_account_is_saved() {
    let billed = [
        claude_failed(claude::Unavailable::RuntimeOverride),
        codex_failed(codex::Unavailable::Failed(
            "chatgpt authentication required to read rate limits".into(),
        )),
    ];
    for source in &billed {
        assert!(source.failure.as_ref().is_some_and(|it| it.api_key_billing));
        for width in [ChipWidth::Full, ChipWidth::NoBar, ChipWidth::Headline] {
            assert_eq!(chip(source, &detailed(), now(), width), None);
        }
        let saved = [source.agent.clone()];
        let with_account = ChipOptions {
            saved: &saved,
            ..detailed()
        };
        assert_eq!(text(&drawn(source, &with_account, ChipWidth::Full)), "--");
    }
    let other = [billed[1].agent.clone()];
    let another_s = ChipOptions {
        saved: &other,
        ..detailed()
    };
    assert_eq!(chip(&billed[0], &another_s, now(), ChipWidth::Full), None);
}

#[test]
fn a_chip_names_itself_in_full_for_where_it_is_folded_away() {
    let claude = read_then(
        project::CLAUDE_CODE_AGENT_ID,
        1,
        Outcome::Keep(Failure::new(FailureKind::Network, "no route")),
    );
    for width in [ChipWidth::Full, ChipWidth::Headline] {
        assert_eq!(
            drawn(&claude, &detailed(), width).summary,
            "Claude 40% used"
        );
    }
    // A chip with no number goes by its agent's name.
    let dash = claude_failed(claude::Unavailable::UnsupportedPlan);
    assert_eq!(full(&dash).summary, "Claude");
    assert_eq!(full(&spending(spend(Some(420), 2_000))).summary, "Codex");
    let reading = ChipOptions {
        fetching: true,
        ..detailed()
    };
    let unread = source(project::CODEX_AGENT_ID);
    assert_eq!(drawn(&unread, &reading, ChipWidth::Full).summary, "Codex");
}

/// Time alone turns a calm failure's numbers stale, with no countdown to wake for.
#[test]
fn a_chip_says_when_it_will_be_marked_stale() {
    let claude = project::CLAUDE_CODE_AGENT_ID;
    let calm = || Outcome::Keep(Failure::new(FailureKind::StaleToken, "waiting"));
    let fresh = read_then(claude, 1, calm());
    assert_eq!(
        drawn(&fresh, &compact(), ChipWidth::Full).changes_at,
        Some(now() + TimeDelta::minutes(29) + TimeDelta::milliseconds(1))
    );
    assert!(!drawn(&fresh, &compact(), ChipWidth::Full).stale);
    assert_eq!(full(&read_then(claude, 31, calm())).changes_at, None);
    let network = Outcome::Keep(Failure::new(FailureKind::Network, "no route"));
    assert_eq!(full(&read_then(claude, 1, network)).changes_at, None);
    let mut good = source(claude);
    good.apply(
        Outcome::Windows(Reading::from(vec![window(40, WindowKind::Session, None)])),
        now(),
    );
    assert_eq!(full(&good).changes_at, None);
}

#[test]
fn a_spend_chip_says_that_it_goes_at_local_midnight() {
    let changes_at = full(&spending(spend(Some(420), 2_000)))
        .changes_at
        .expect("today's figure is over at midnight");
    let zone = chrono::Local;
    let today = api_spend::day_of(now(), &zone);
    assert_eq!(Some(api_spend::day_of(changes_at, &zone)), today.succ_opt());
    assert_eq!(api_spend::start_of_day(changes_at, &zone), changes_at);
}

#[test]
fn a_notice_without_numbers_is_two_dashes() {
    let chip = full(&claude_failed(claude::Unavailable::UnsupportedPlan));
    assert_eq!(text(&chip), "--");
    assert_eq!(chip.tooltip.as_deref(), Some("Claude: No subscription"));
    assert!(!chip.stale && !chip.percentage);
}

#[test]
fn a_real_failure_without_numbers_is_a_triangle() {
    let chip = full(&claude_failed(claude::Unavailable::HostUnavailable));
    assert_eq!(text(&chip), "!");
    assert_eq!(chip.tooltip.as_deref(), Some("Claude: Network issue"));

    let ended = full(&claude_failed(claude::Unavailable::SignInEnded(
        claude::TokenFingerprint::of("made-up"),
    )));
    assert_eq!(text(&ended), "!");
    assert_eq!(ended.tooltip.as_deref(), Some("Claude: not signed in"));
}

#[test]
fn a_calm_wait_without_numbers_says_so_where_there_is_room() {
    let waiting = claude_failed(claude::Unavailable::Unauthorized(
        claude::TokenFingerprint::of("made-up"),
    ));
    let chip = full(&waiting);
    assert_eq!(text(&chip), "Updates when Claude runs");
    assert_eq!(chip.tooltip, None);
    assert_eq!(text(&drawn(&waiting, &detailed(), ChipWidth::NoBar)), "");
    assert_eq!(text(&drawn(&waiting, &compact(), ChipWidth::Headline)), "");
}

/// Not being set up is no news on this machine, and is why there is nothing on
/// another one.
#[test]
fn an_agent_not_set_up_is_shown_only_where_the_reason_is_wanted() {
    let not_set_up = [
        claude_failed(claude::Unavailable::NoCredentials),
        codex_failed(codex::Unavailable::NotSignedIn),
        codex_failed(codex::Unavailable::NotInstalled),
    ];
    let elsewhere = ChipOptions {
        says_why: true,
        ..detailed()
    };
    for source in &not_set_up {
        assert_eq!(chip(source, &detailed(), now(), ChipWidth::Full), None);
        assert_eq!(text(&drawn(source, &elsewhere, ChipWidth::Full)), "--");
    }
    assert_eq!(
        drawn(&not_set_up[0], &elsewhere, ChipWidth::Full)
            .tooltip
            .as_deref(),
        Some("Claude: not signed in")
    );
}

#[test]
fn numbers_kept_over_a_failure_are_marked_by_how_loud_it_is() {
    let network = || Outcome::Keep(Failure::new(FailureKind::Network, "no route"));
    let calm = || Outcome::Keep(Failure::new(FailureKind::StaleToken, "waiting"));
    let claude = project::CLAUDE_CODE_AGENT_ID;
    assert!(full(&read_then(claude, 1, network())).stale);
    assert!(!full(&read_then(claude, 29, calm())).stale);
    assert!(full(&read_then(claude, 31, calm())).stale);

    let notice = Outcome::Keep(Failure::new(
        FailureKind::Deferred,
        "Claude usage will refresh later.",
    ));
    let chip = full(&read_then(claude, 10, notice));
    assert!(!chip.stale, "a notice is not a failure");
    assert_eq!(text(&chip), "40% 10h");
}

#[test]
fn a_good_read_with_no_windows_is_the_agent_s_mark_and_its_balance() {
    let mut seat = source(project::CURSOR_AGENT_ID);
    seat.fetched_at = Some(now());
    let bare = full(&seat);
    assert_eq!(text(&bare), "");
    assert_eq!((bare.percentage, bare.tooltip), (false, None));

    seat.balance = Some(Balance::Unlimited);
    let unlimited = drawn(&seat, &compact(), ChipWidth::Full);
    // Orca draws the mark alone for a good reading with no window.
    assert_eq!(text(&unlimited), "");
    assert_eq!((unlimited.percentage, unlimited.tooltip), (false, None));
}

#[test]
fn the_bar_lists_the_agents_the_user_shows_tightest_first() {
    let mut claude = source(project::CLAUDE_CODE_AGENT_ID);
    claude.windows = vec![window(10, WindowKind::Session, None)];
    claude.fetched_at = Some(now());
    let mut codex = source(project::CODEX_AGENT_ID);
    codex.windows = vec![window(90, WindowKind::Session, None)];
    codex.fetched_at = Some(now());
    let mut settings = crate::tests::all_agents_shown();
    let sources = [claude, codex];
    let agents = |settings: &workspace::StatusBarSettings| {
        chips(&sources, settings, &detailed(), now(), ChipWidth::Full)
            .iter()
            .map(|chip| chip.agent.as_ref().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        agents(&settings),
        [project::CODEX_AGENT_ID, project::CLAUDE_CODE_AGENT_ID]
    );
    settings.codex_usage_button = false;
    assert_eq!(agents(&settings), [project::CLAUDE_CODE_AGENT_ID]);
}

/// Orca keeps Claude and Codex on the bar while an account is saved for them,
/// whatever the reading says.
#[test]
fn a_saved_account_keeps_a_signed_out_agent_on_the_bar() {
    let mut claude = source(project::CLAUDE_CODE_AGENT_ID);
    claude.apply(
        Outcome::from_claude(Err(claude::Unavailable::NoCredentials), None),
        now(),
    );
    let saved = [claude.agent.clone()];
    let options = ChipOptions {
        saved: &saved,
        ..compact()
    };
    let chip = chip(&claude, &options, now(), ChipWidth::Full);
    assert_eq!(chip.map(|chip| text(&chip)), Some("--".to_string()));
}

/// The mark is for the numbers held, whatever the format shows of them.
#[test]
fn a_format_does_not_hide_that_a_balance_is_stale() {
    let mut deepseek = source(crate::DEEPSEEK_AGENT_ID);
    deepseek.balance = Some(Balance::Prepaid(crate::Prepaid {
        available: true,
        entries: Vec::new(),
    }));
    deepseek.fetched_at = Some(now() - TimeDelta::days(1));
    deepseek.failure = Some(Failure::new(FailureKind::Network, "x"));
    let own_format = ChipOptions {
        template: "{provider}",
        ..compact()
    };
    for options in [compact(), own_format] {
        let chip = chip(&deepseek, &options, now(), ChipWidth::Full).expect("a chip");
        assert!(chip.stale, "{:?}", options.template);
    }
}
