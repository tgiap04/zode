//! The windows with no room to use until a spent one frees up, and the words
//! saying so. Ported from Orca's `rate-limit-spent-windows.ts` and
//! `usage-blocked-reason.ts` (MIT).

use std::cmp::Reverse;

use chrono::{DateTime, Utc};
use i18n::tr;
use project::{ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, CLAUDE_CODE_AGENT_ID as CLAUDE};

use crate::{
    Balance, UsageWindow, WindowKind,
    usage_chip_values::{Role, group_name, lapses_by, overage_carries_turns, role},
    usage_countdown::{countdown, window_length_label, window_minutes},
    usage_order::is_scoped,
};

/// The windows that can block one another: an account's own, or one pool's.
/// `None` for a quota of its own.
fn scope<'a>(agent: &str, window: &'a UsageWindow) -> Option<&'a str> {
    match window.kind {
        WindowKind::Named { .. } => None,
        _ if agent == ANTIGRAVITY => window.label.as_ref().map(|label| label.as_ref()),
        // Each of Gemini's is one model's quota.
        _ if agent == project::GEMINI_AGENT_ID => None,
        _ => Some(""),
    }
}

/// For each of `windows`, the spent one that blocks it, if any.
pub(crate) fn blockers<'a>(
    agent: &str,
    windows: &'a [UsageWindow],
    balance: Option<&Balance>,
) -> Vec<Option<&'a UsageWindow>> {
    // Money past a spent window carries turns on, so nothing is blocked.
    if overage_carries_turns(balance) {
        return vec![None; windows.len()];
    }
    // Claude's model week is a cap under the account's: it never blocks.
    let is_model_cap = |window: &UsageWindow| agent == CLAUDE && is_scoped(agent, window, windows);
    let minutes = |window: &UsageWindow| window_minutes(window.kind).unwrap_or(0);
    let mut spent: Vec<&UsageWindow> = windows
        .iter()
        .filter(|window| {
            window.is_spent()
                && !is_model_cap(window)
                && (window.resets_at.is_some() || minutes(window) > 0)
        })
        .collect();
    // The one that frees up last first, an unknown reset counting as latest.
    spent.sort_by_key(|window| {
        Reverse((
            window.resets_at.unwrap_or(DateTime::<Utc>::MAX_UTC),
            minutes(window),
        ))
    });
    windows
        .iter()
        .map(|window| {
            let scope_of_window = scope(agent, window)?;
            spent.iter().copied().find(|spent| {
                !std::ptr::eq(*spent, window)
                    && scope(agent, spent) == Some(scope_of_window)
                    && lapses_by(window, spent)
                    // Of two spent that lapse together, the longer stays.
                    && (!window.is_spent()
                        || is_model_cap(window)
                        || !lapses_by(spent, window)
                        || minutes(window) < minutes(spent))
            })
        })
        .collect()
}

/// The words for `blocker` in the middle of a sentence.
fn blocker_name(agent: &str, blocker: &UsageWindow, windows: &[UsageWindow]) -> String {
    let minutes = window_minutes(blocker.kind);
    let length = || match minutes {
        Some(10_080) => "weekly".to_string(),
        Some(minutes) => window_length_label(minutes),
        None => "session".to_string(),
    };
    if agent == ANTIGRAVITY
        && let Some(group) = &blocker.label
    {
        // A pool's name keeps its case.
        return format!("{} {}", group_name(group, windows), length());
    }
    match role(agent, blocker, windows) {
        Role::Month => "monthly".to_string(),
        _ => length(),
    }
}

/// Why a window is blocked; nothing once the spent one's reset has passed.
pub(crate) fn blocked_reason(
    agent: &str,
    blocker: &UsageWindow,
    windows: &[UsageWindow],
    now: DateTime<Utc>,
) -> Option<String> {
    if blocker.resets_at.is_some_and(|at| at <= now) {
        return None;
    }
    let name = blocker_name(agent, blocker, windows);
    Some(match blocker.resets_at {
        Some(at) => tr!(
            "Blocked until the {name} limit resets in {time}",
            name,
            time = countdown(at - now)
        ),
        None => tr!("Blocked until the {name} limit resets", name),
    })
}
