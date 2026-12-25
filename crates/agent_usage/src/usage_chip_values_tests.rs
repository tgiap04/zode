//! The words of a chip with numbers, per display, percent setting and agent.

use std::time::Duration;

use settings::{AgentUsageDisplay, AgentUsagePercent};

use super::tests::{compact, detailed, drawn, now, options, source, text, window};
use super::*;
use crate::{Balance, Credits, Money, UsageWindow, WindowKind, usage_chip_values::shown_percent};

const DAY: i64 = 24 * 60;

fn read(agent: &str, windows: Vec<UsageWindow>) -> crate::SourceState {
    let mut source = source(agent);
    source.windows = windows;
    source.fetched_at = Some(now());
    source
}

fn claude(windows: Vec<UsageWindow>) -> crate::SourceState {
    read(project::CLAUDE_CODE_AGENT_ID, windows)
}

fn labelled(label: &str, window: UsageWindow) -> UsageWindow {
    UsageWindow {
        label: Some(label.to_string().into()),
        ..window
    }
}

fn usual() -> crate::SourceState {
    claude(vec![
        window(64, WindowKind::Session, Some(125)),
        window(30, WindowKind::Weekly, Some(6 * DAY + 7 * 60)),
        labelled("Fable", window(38, WindowKind::Weekly, None)),
    ])
}

fn words(source: &crate::SourceState, options: &ChipOptions) -> String {
    text(&drawn(source, options, ChipWidth::Full))
}

#[test]
fn detailed_counts_each_window_down_and_compact_keeps_the_headline() {
    let source = usual();
    assert_eq!(
        words(&source, &detailed()),
        "64% 2h 5m · 30% 6d 7h · 38% Fable"
    );
    assert_eq!(words(&source, &compact()), "64%");

    let unstarted = claude(vec![
        window(0, WindowKind::Session, None),
        window(12, WindowKind::Weekly, None),
    ]);
    assert_eq!(words(&unstarted, &detailed()), "0% 5h · 12% wk");
}

#[test]
fn a_compact_chip_names_only_a_scoped_week_after_its_number_until_it_is_narrow() {
    let fable = claude(vec![labelled(
        "Fable",
        window(96, WindowKind::Weekly, None),
    )]);
    let chip = drawn(&fable, &compact(), ChipWidth::Full);
    assert_eq!(text(&chip), "96% Fable");
    assert_eq!(chip.tooltip.as_deref(), Some("Claude Fable 96% used"));
    assert_eq!(text(&drawn(&fable, &compact(), ChipWidth::NoBar)), "96%");
    assert_eq!(text(&drawn(&fable, &compact(), ChipWidth::Headline)), "96%");
    assert_eq!(
        text(&drawn(&fable, &detailed(), ChipWidth::Headline)),
        "96%"
    );
}

#[test]
fn remaining_turns_the_numbers_and_the_bar_but_not_the_urgency() {
    let remaining = ChipOptions {
        percent: AgentUsagePercent::Remaining,
        ..detailed()
    };
    let chip = drawn(&usual(), &remaining, ChipWidth::Full);
    assert_eq!(text(&chip), "36% 2h 5m · 70% 6d 7h · 62% Fable");
    assert_eq!(chip.bar, Some(36));
    let low = drawn(
        &claude(vec![window(85, WindowKind::Session, None)]),
        &ChipOptions {
            percent: AgentUsagePercent::Remaining,
            ..compact()
        },
        ChipWidth::Full,
    );
    assert_eq!(low.tooltip.as_deref(), Some("Claude 15% left"));
    assert!(low.urgent);
    assert!(!chip.urgent);

    for (used, left) in [(0, 100), (50, 50), (99, 1), (100, 0), (130, 0)] {
        assert_eq!(shown_percent(used, AgentUsagePercent::Remaining), left);
        assert_eq!(shown_percent(used, AgentUsagePercent::Used), used.min(100));
    }
}

#[test]
fn only_a_full_detailed_chip_has_a_bar_of_its_headline() {
    let source = usual();
    let chip = drawn(&source, &detailed(), ChipWidth::Full);
    assert_eq!((chip.bar, chip.percentage), (Some(64), true));
    assert_eq!(chip.tooltip, None);
    assert_eq!(chip.countdowns.len(), 2);
    assert_eq!(drawn(&source, &detailed(), ChipWidth::NoBar).bar, None);
    let compact_chip = drawn(&source, &compact(), ChipWidth::Full);
    assert_eq!(compact_chip.bar, None);
    assert_eq!(compact_chip.tooltip.as_deref(), Some("Claude 64% used"));
    assert!(compact_chip.countdowns.is_empty());
}

#[test]
fn a_month_is_listed_only_alone_or_as_what_blocks() {
    let month = |percent| {
        window(
            percent,
            WindowKind::Span(Duration::from_secs(30 * 86_400)),
            Some(20 * DAY),
        )
    };
    let session = window(10, WindowKind::Session, Some(60));
    let opencode = |windows| read(project::OPENCODE_AGENT_ID, windows);
    assert_eq!(
        words(&opencode(vec![session.clone(), month(50)]), &detailed()),
        "10% 1h"
    );
    assert_eq!(words(&opencode(vec![month(50)]), &detailed()), "50% 20d");
    assert_eq!(
        words(&opencode(vec![session, month(100)]), &detailed()),
        "100% 20d"
    );
}

/// A session that resets before a spent week frees up tells nothing.
#[test]
fn a_window_that_lapses_before_a_spent_one_frees_is_dropped() {
    let mut source = claude(vec![
        window(20, WindowKind::Session, Some(120)),
        window(100, WindowKind::Weekly, Some(3 * DAY)),
        labelled("Fable", window(5, WindowKind::Weekly, None)),
    ]);
    // Fable's week has no reset and is as long as the spent one.
    assert_eq!(words(&source, &detailed()), "100% 3d");

    // Spare money carries turns past the spent window, so all of them count.
    source.balance = Some(Balance::Money(Money {
        minor: 500,
        exponent: 2,
        currency: "USD".into(),
    }));
    assert_eq!(
        words(&source, &detailed()),
        "20% 2h · 100% 3d · 5% Fable · $5.00 bal"
    );
}

#[test]
fn extra_usage_is_stated_once_a_window_is_full() {
    let credits = |balance: &str| {
        Some(Balance::Credits(Credits {
            balance: Some(balance.to_string().into()),
            unlimited: false,
        }))
    };
    let codex = |percent, balance: &str| {
        let mut source = read(
            project::CODEX_AGENT_ID,
            vec![window(percent, WindowKind::Session, None)],
        );
        source.balance = credits(balance);
        source
    };
    assert_eq!(words(&codex(99, "40"), &compact()), "99%");
    assert_eq!(words(&codex(100, "40"), &compact()), "100% · 40 credits");
    assert_eq!(words(&codex(100, "0"), &compact()), "100%");

    let mut only_credits = read(project::CODEX_AGENT_ID, Vec::new());
    only_credits.balance = credits("40");
    assert_eq!(words(&only_credits, &compact()), "40 credits");
}

#[test]
fn copilot_lists_its_premium_requests_or_else_its_fullest_quota() {
    let named = |tag, name, percent| window(percent, WindowKind::Named { tag, name }, Some(DAY));
    let paid = read(
        project::COPILOT_AGENT_ID,
        vec![
            named("pr", "Premium requests", 30),
            named("chat", "Chat", 90),
        ],
    );
    assert_eq!(words(&paid, &detailed()), "AIC 30%");
    assert_eq!(words(&paid, &compact()), "30%");
    let free = read(
        project::COPILOT_AGENT_ID,
        vec![named("chat", "Chat", 90), named("code", "Completions", 10)],
    );
    assert_eq!(words(&free, &detailed()), "Chat 90%");
    assert_eq!(words(&free, &compact()), "90%");
}

#[test]
fn gemini_names_the_models_orca_names_and_times_the_others() {
    let gemini = |model: &str| {
        read(
            project::GEMINI_AGENT_ID,
            vec![labelled(model, window(64, WindowKind::Unknown, None))],
        )
    };
    assert_eq!(words(&gemini("gemini-2.5-pro"), &detailed()), "Pro 64%");
    assert_eq!(words(&gemini("gemini-2.5-flash"), &compact()), "64%");
    assert_eq!(words(&gemini("gemini-3.1-pro"), &detailed()), "64% 1h");
    assert_eq!(words(&gemini("gemini-3.1-pro"), &compact()), "64%");
    let named = |model: &str| drawn(&gemini(model), &compact(), ChipWidth::Full).tooltip;
    assert_eq!(
        named("gemini-3.1-pro").as_deref(),
        Some("Gemini 3.1 Pro 64% used")
    );
    assert_eq!(
        named("gemini-9-nova").as_deref(),
        Some("Gemini 9 Nova 64% used")
    );
}

#[test]
fn antigravity_lists_its_pools_under_their_names() {
    let pool =
        |group: &str, percent, kind, resets_in| labelled(group, window(percent, kind, resets_in));
    let antigravity = read(
        project::ANTIGRAVITY_AGENT_ID,
        vec![
            pool("Gemini Models", 30, WindowKind::Weekly, Some(2 * DAY + 180)),
            pool("Gemini Models", 64, WindowKind::Session, Some(30)),
            pool(
                "Claude and GPT models",
                85,
                WindowKind::Weekly,
                Some(2 * DAY + 180),
            ),
        ],
    );
    assert_eq!(
        words(&antigravity, &detailed()),
        "Gemini 64% 5h · 30% wk | Claude/GPT 85% wk (2d 3h)"
    );
    let headline = drawn(&antigravity, &compact(), ChipWidth::Full);
    assert_eq!(text(&headline), "64%");
    assert_eq!(
        headline.tooltip.as_deref(),
        Some("Antigravity Gemini 5h 64% used")
    );
    assert_eq!(
        drawn(&antigravity, &detailed(), ChipWidth::Full).bar,
        Some(64)
    );
}

#[test]
fn cursor_lists_its_plan_and_its_on_demand_spend() {
    let cursor = read(
        project::CURSOR_AGENT_ID,
        vec![
            window(
                42,
                WindowKind::Span(Duration::from_secs(30 * 86_400)),
                Some(6 * DAY),
            ),
            window(
                25,
                WindowKind::Named {
                    tag: "od",
                    name: "On-demand",
                },
                Some(6 * DAY),
            ),
        ],
    );
    assert_eq!(words(&cursor, &detailed()), "42% 6d · On-demand 25%");
    assert_eq!(words(&cursor, &compact()), "42%");
    let on_demand = read(
        project::CURSOR_AGENT_ID,
        vec![window(
            80,
            WindowKind::Named {
                tag: "od",
                name: "On-demand",
            },
            None,
        )],
    );
    assert_eq!(words(&on_demand, &compact()), "80%");
}

#[test]
fn a_template_replaces_the_values_and_the_bar() {
    let template = ChipOptions {
        template: "{provider} {5h}[ ({5h.reset})]",
        ..options(AgentUsageDisplay::Detailed)
    };
    let chip = drawn(&usual(), &template, ChipWidth::Full);
    assert_eq!(text(&chip), "Claude 64% (2h 5m)");
    assert_eq!((chip.bar, chip.percentage), (None, true));
    assert!(!chip.countdowns.is_empty());

    let blank = ChipOptions {
        template: "   ",
        ..compact()
    };
    assert_eq!(words(&usual(), &blank), "64%");
}
