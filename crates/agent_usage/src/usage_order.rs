//! Which windows speak for an agent, and the order agents are listed in: the
//! one nearest its limit first. The status bar and the popover share it.
//! Ported from Orca's `usage-headline-sections.ts` (MIT).

use std::cmp::Reverse;

use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX,
    COPILOT_AGENT_ID as COPILOT, CURSOR_AGENT_ID as CURSOR, GEMINI_AGENT_ID as GEMINI,
    OPENCODE_AGENT_ID as OPENCODE,
};

use crate::{
    SourceState, UsageWindow, WindowKind,
    usage_agents::{
        DEEPSEEK_AGENT_ID, GROK_AGENT_ID, KIMI_AGENT_ID, MINIMAX_AGENT_ID, MISTRAL_VIBE_AGENT_ID,
        MUSE_AGENT_ID, ZCODE_AGENT_ID,
    },
    usage_formats::format_balance,
};

/// The order of agents level with each other.
pub(crate) const TIE_ORDER: [&str; 14] = [
    CLAUDE,
    CODEX,
    GEMINI,
    ANTIGRAVITY,
    OPENCODE,
    KIMI_AGENT_ID,
    MINIMAX_AGENT_ID,
    GROK_AGENT_ID,
    CURSOR,
    COPILOT,
    ZCODE_AGENT_ID,
    MUSE_AGENT_ID,
    DEEPSEEK_AGENT_ID,
    MISTRAL_VIBE_AGENT_ID,
];

fn is_gemini_pool(window: &UsageWindow) -> bool {
    window.label.as_ref().is_some_and(|group| {
        let group = group.to_lowercase();
        group
            .strip_prefix("gemini")
            .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
    })
}

/// A window that limits one model or one pool beside the agent's own quota:
/// Claude's Fable week, Antigravity's pools other than Gemini's.
pub(crate) fn is_scoped(agent: &str, window: &UsageWindow, windows: &[UsageWindow]) -> bool {
    match agent {
        CLAUDE => window.kind == WindowKind::Weekly && window.label.is_some(),
        ANTIGRAVITY => !is_gemini_pool(window) && windows.iter().any(is_gemini_pool),
        // Its MCP allowance.
        ZCODE_AGENT_ID => matches!(window.kind, WindowKind::Named { .. }),
        _ => false,
    }
}

/// The most used of `windows`; of two level, the first.
fn tightest<'a>(windows: impl Iterator<Item = &'a UsageWindow>) -> Option<&'a UsageWindow> {
    windows.reduce(|best, window| {
        if window.percent > best.percent {
            window
        } else {
            best
        }
    })
}

/// The window the agent is summed up by.
pub(crate) fn headline<'a>(agent: &str, windows: &'a [UsageWindow]) -> Option<&'a UsageWindow> {
    let preferred = match agent {
        COPILOT => windows
            .iter()
            .find(|window| matches!(window.kind, WindowKind::Named { tag: "pr", .. })),
        _ => tightest(
            windows
                .iter()
                .filter(|window| !is_scoped(agent, window, windows)),
        ),
    };
    preferred.or_else(|| tightest(windows.iter()))
}

/// The most used of the agent's own windows; below every reading, an agent
/// with only scoped windows or money, and below that one with nothing.
fn rank(source: &SourceState) -> i16 {
    let agent = source.agent.as_ref();
    let own = source
        .windows
        .iter()
        .filter(|window| !is_scoped(agent, window, &source.windows))
        .map(|window| i16::from(window.percent))
        .max();
    own.unwrap_or_else(|| {
        let has_data = !source.windows.is_empty()
            || source.balance.as_ref().and_then(format_balance).is_some();
        if has_data { -1 } else { -2 }
    })
}

/// Puts `sources` in the order they are listed in.
pub(crate) fn sort_for_display(sources: &mut [&SourceState]) {
    sources.sort_by_key(|source| {
        let level = TIE_ORDER
            .iter()
            .position(|agent| *agent == source.agent.as_ref())
            .unwrap_or(TIE_ORDER.len());
        (Reverse(rank(source)), level)
    });
}

#[cfg(test)]
#[path = "usage_order_tests.rs"]
mod tests;
