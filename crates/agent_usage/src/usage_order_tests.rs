use project::AgentId;

use super::*;
use crate::{Balance, WindowKind};

fn window(percent: u8, label: Option<&str>, kind: WindowKind) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: None,
        label: label.map(|label| label.to_string().into()),
        kind,
        short_of_full: false,
    }
}

fn source(agent: &str, windows: Vec<UsageWindow>) -> SourceState {
    let mut source = SourceState::new(AgentId::new(agent.to_string()));
    source.windows = windows;
    source
}

fn percent_of(agent: &str, windows: &[UsageWindow]) -> Option<u8> {
    headline(agent, windows).map(|window| window.percent)
}

#[test]
fn the_headline_is_the_tightest_window_and_a_tie_keeps_the_first() {
    let windows = [
        window(10, None, WindowKind::Session),
        window(60, None, WindowKind::Weekly),
        window(60, Some("Fable"), WindowKind::Weekly),
    ];
    let chosen = headline(project::CLAUDE_CODE_AGENT_ID, &windows).expect("a window");
    assert_eq!((chosen.percent, chosen.label.clone()), (60, None));
}

/// A scoped window never stands in for the account's own quota, unless it is
/// all there is.
#[test]
fn a_scoped_window_is_passed_over_while_the_account_has_its_own() {
    let claude = [
        window(10, None, WindowKind::Session),
        window(99, Some("Fable"), WindowKind::Weekly),
    ];
    assert_eq!(percent_of(project::CLAUDE_CODE_AGENT_ID, &claude), Some(10));
    assert_eq!(
        percent_of(project::CLAUDE_CODE_AGENT_ID, &claude[1..]),
        Some(99)
    );

    let antigravity = [
        window(5, Some("Gemini Models"), WindowKind::Weekly),
        window(80, Some("Claude and GPT models"), WindowKind::Weekly),
    ];
    assert_eq!(
        percent_of(project::ANTIGRAVITY_AGENT_ID, &antigravity),
        Some(5)
    );
    // With no Gemini pool there is no primary one to prefer.
    assert!(!is_scoped(
        project::ANTIGRAVITY_AGENT_ID,
        &antigravity[1],
        &antigravity[1..]
    ));
    // Codex names its own windows by the account's limit, which scopes nothing.
    let codex = [window(70, Some("Codex Cloud"), WindowKind::Weekly)];
    assert!(!is_scoped(project::CODEX_AGENT_ID, &codex[0], &codex));
}

#[test]
fn copilot_is_summed_up_by_its_premium_requests() {
    let named = |tag, percent| window(percent, None, WindowKind::Named { tag, name: "x" });
    let windows = [named("chat", 90), named("pr", 12)];
    assert_eq!(percent_of(project::COPILOT_AGENT_ID, &windows), Some(12));
    assert_eq!(
        percent_of(project::COPILOT_AGENT_ID, &windows[..1]),
        Some(90)
    );
}

fn order(sources: &[SourceState]) -> Vec<String> {
    let mut listed: Vec<&SourceState> = sources.iter().collect();
    sort_for_display(&mut listed);
    listed
        .iter()
        .map(|source| source.agent.as_ref().to_string())
        .collect()
}

#[test]
fn agents_nearest_their_limit_come_first_and_those_with_no_reading_last() {
    let mut scoped = source(project::CODEX_AGENT_ID, Vec::new());
    scoped.balance = Some(Balance::Unlimited);
    let sources = [
        source(project::GEMINI_AGENT_ID, Vec::new()),
        scoped,
        source(
            project::CURSOR_AGENT_ID,
            vec![window(3, None, WindowKind::Unknown)],
        ),
        source(
            project::CLAUDE_CODE_AGENT_ID,
            vec![
                window(20, None, WindowKind::Session),
                window(100, Some("Fable"), WindowKind::Weekly),
            ],
        ),
        source(
            project::COPILOT_AGENT_ID,
            vec![window(70, None, WindowKind::Unknown)],
        ),
    ];
    assert_eq!(
        order(&sources),
        [
            project::COPILOT_AGENT_ID,
            project::CLAUDE_CODE_AGENT_ID,
            project::CURSOR_AGENT_ID,
            project::CODEX_AGENT_ID,
            project::GEMINI_AGENT_ID,
        ]
    );
}

#[test]
fn agents_level_with_each_other_keep_orcas_order() {
    let expected = [
        project::CLAUDE_CODE_AGENT_ID,
        project::CODEX_AGENT_ID,
        project::GEMINI_AGENT_ID,
        project::ANTIGRAVITY_AGENT_ID,
        project::OPENCODE_AGENT_ID,
        "kimi",
        "minimax",
        "grok",
        project::CURSOR_AGENT_ID,
        project::COPILOT_AGENT_ID,
        "zcode",
        "muse",
        "deepseek",
        "mistral-vibe",
    ];
    let sources: Vec<SourceState> = expected
        .iter()
        .rev()
        .map(|agent| source(agent, Vec::new()))
        .collect();
    assert_eq!(order(&sources), expected);
}

/// ZCode's MCP allowance is of one tool, so it never stands in for the plan's
/// own windows.
#[test]
fn zcode_s_tool_allowance_is_not_its_headline() {
    let zcode = [
        window(10, None, WindowKind::Session),
        window(
            90,
            None,
            WindowKind::Named {
                tag: "MCP",
                name: "MCP",
            },
        ),
    ];
    assert_eq!(percent_of("zcode", &zcode), Some(10));
    assert_eq!(percent_of("zcode", &zcode[1..]), Some(90));
}
