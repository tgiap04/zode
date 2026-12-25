//! The windows of a popover row: every one in Detailed, the headline and what
//! flags it in Compact. Ported from Orca's `usage-headline-sections.ts`,
//! `usage-reset-caption.ts`, `UsageRosterRowSummary.tsx` and
//! `usage-percentage-label.ts` (MIT).

use chrono::{DateTime, Utc};
use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, CLAUDE_CODE_AGENT_ID as CLAUDE,
    COPILOT_AGENT_ID as COPILOT, CURSOR_AGENT_ID as CURSOR, GEMINI_AGENT_ID as GEMINI,
};
use settings::AgentUsagePercent;

use crate::{
    SourceState, UsageWindow, WindowKind,
    usage_blocked::{blocked_reason, blockers},
    usage_chip_values::{group_name, role, shown_percent, window_name},
    usage_countdown::{countdown, window_length_label, window_minutes},
    usage_order::{headline, is_scoped},
    usage_roster::{RowBody, RowOptions},
};

/// From here a headline or a scoped window is urgent.
const URGENT_PERCENT: u8 = 90;
/// The panel widths under which a compact row drops its lead.
const RESET_NEEDS_WIDTH: f32 = 340.;
const FLAG_NEEDS_WIDTH: f32 = 380.;

/// One window: a label, a bar and a percentage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meter {
    pub(crate) label: String,
    /// As shown: used or remaining, by the setting.
    pub(crate) percent: u8,
    pub(crate) hint: Option<String>,
    pub(crate) blocked: bool,
}

/// What stands before a compact row's bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lead {
    Reset(String),
    /// A nearly spent scoped window, in the reset's place.
    Flag {
        text: String,
        hint: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompactUsage {
    Headline {
        lead: Option<Lead>,
        pool: Option<String>,
        meter: Meter,
    },
    ScopedOnly(Meter),
    NotChecked,
}

pub(crate) fn lead_is_shown(lead: &Lead, pool_named: bool, panel_width: f32) -> bool {
    match lead {
        Lead::Reset(_) => panel_width >= RESET_NEEDS_WIDTH,
        // Only a pool's name competes with the flag for the room.
        Lead::Flag { .. } => !pool_named || panel_width >= FLAG_NEEDS_WIDTH,
    }
}

/// Each window of `source` where it stands among them, with the spent one that
/// blocks it.
pub(crate) fn listed_with_blockers(
    source: &SourceState,
) -> Vec<(&UsageWindow, Option<&UsageWindow>)> {
    let agent = source.agent.as_ref();
    let windows = &source.windows;
    let blocked_by = blockers(agent, windows, source.balance.as_ref());
    listed(agent, windows)
        .into_iter()
        .map(|window| {
            let blocker = windows
                .iter()
                .position(|other| std::ptr::eq(other, window))
                .and_then(|index| blocked_by.get(index).copied().flatten());
            (window, blocker)
        })
        .collect()
}

/// Where each window stands in a row.
fn listed<'a>(agent: &str, windows: &'a [UsageWindow]) -> Vec<&'a UsageWindow> {
    let mut listed: Vec<&UsageWindow> = windows.iter().collect();
    match agent {
        // Its pools together, each with its shortest window first.
        ANTIGRAVITY => listed.sort_by_key(|window| {
            (
                windows.iter().position(|other| other.label == window.label),
                window_minutes(window.kind).unwrap_or(u64::MAX),
            )
        }),
        GEMINI => {}
        // Quotas of their own before the plan's total.
        CURSOR | COPILOT => {
            listed.sort_by_key(|window| !matches!(window.kind, WindowKind::Named { .. }))
        }
        _ => listed.sort_by_key(|window| role(agent, window, windows)),
    }
    listed
}

fn label_of(agent: &str, window: &UsageWindow, windows: &[UsageWindow]) -> String {
    window_name(agent, window, windows)
        .or_else(|| window_minutes(window.kind).map(window_length_label))
        .or_else(|| window.label.as_ref().map(|label| label.to_string()))
        .unwrap_or_default()
}

/// What a scoped window or a pool is, in full, on hover.
fn title(
    agent: &str,
    window: &UsageWindow,
    windows: &[UsageWindow],
    setting: AgentUsagePercent,
) -> Option<String> {
    let side = match setting {
        AgentUsagePercent::Used => "used",
        AgentUsagePercent::Remaining => "left",
    };
    let usage = format!("{}% {side}", shown_percent(window.percent, setting));
    if agent == CLAUDE && is_scoped(agent, window, windows) {
        let model = label_of(agent, window, windows);
        return Some(format!("{model} weekly limit: {usage}"));
    }
    let group = window.label.as_ref().filter(|_| agent == ANTIGRAVITY)?;
    let group = group_name(group, windows);
    let name = match window_minutes(window.kind) {
        Some(10_080) => format!("{group} · Weekly"),
        Some(minutes) => format!("{group} · {}", window_length_label(minutes)),
        None => group,
    };
    Some(format!("{name}: {usage}"))
}

fn meter(source: &SourceState, window: &UsageWindow, label: String, options: &RowOptions) -> Meter {
    Meter {
        label,
        percent: shown_percent(window.percent, options.percent),
        hint: title(
            source.agent.as_ref(),
            window,
            &source.windows,
            options.percent,
        ),
        blocked: false,
    }
}

/// `Resets in 2h 5m`, to the soonest reset that frees anything.
fn next_reset(
    windows: &[UsageWindow],
    blocked_by: &[Option<&UsageWindow>],
    now: DateTime<Utc>,
) -> Option<String> {
    let resets = || {
        windows
            .iter()
            .zip(blocked_by)
            .filter(|(_, blocker)| blocker.is_none())
            .filter_map(|(window, _)| window.resets_at)
    };
    // One that has passed in kept numbers does not hide the next ahead.
    let next = resets().filter(|at| *at > now).min().or(resets().min())?;
    Some(if next > now {
        format!("Resets in {}", countdown(next - now))
    } else {
        "Resets now".to_string()
    })
}

pub(crate) fn detailed_usage(source: &SourceState, options: &RowOptions) -> RowBody {
    let agent = source.agent.as_ref();
    let windows = &source.windows;
    let blocked_by = blockers(agent, windows, source.balance.as_ref());
    let meters = listed_with_blockers(source)
        .into_iter()
        .map(|(window, blocker)| {
            let plain = meter(source, window, label_of(agent, window, windows), options);
            let reason =
                blocker.and_then(|blocker| blocked_reason(agent, blocker, windows, options.now));
            let hint = match (plain.hint.clone(), reason) {
                (Some(title), Some(reason)) => Some(format!("{title}. {reason}")),
                (title, reason) => reason.or(title),
            };
            Meter {
                hint,
                blocked: blocker.is_some(),
                ..plain
            }
        })
        .collect();
    RowBody::Detailed {
        reset: next_reset(windows, &blocked_by, options.now),
        meters,
    }
}

/// The most used scoped window; of two level, the first.
fn top_scoped<'a>(agent: &str, windows: &'a [UsageWindow]) -> Option<&'a UsageWindow> {
    windows
        .iter()
        .filter(|window| is_scoped(agent, window, windows))
        .reduce(|top, window| {
            if window.percent > top.percent {
                window
            } else {
                top
            }
        })
}

pub(crate) fn compact_usage(source: &SourceState, options: &RowOptions) -> CompactUsage {
    let agent = source.agent.as_ref();
    let windows = &source.windows;
    let scoped = top_scoped(agent, windows);
    // A scoped window never stands for the agent.
    let Some(window) = headline(agent, windows).filter(|window| !is_scoped(agent, window, windows))
    else {
        return scoped.map_or(CompactUsage::NotChecked, |window| {
            let label = label_of(agent, window, windows);
            CompactUsage::ScopedOnly(meter(source, window, label, options))
        });
    };
    let pool_of = |window: &UsageWindow| {
        window
            .label
            .as_ref()
            .filter(|_| agent == ANTIGRAVITY)
            .map(|group| group_name(group, windows))
    };
    // Antigravity's other pool shows whenever either pool is urgent.
    let flagged = scoped.filter(|scoped| {
        if window.percent >= URGENT_PERCENT {
            agent == ANTIGRAVITY
        } else {
            scoped.percent >= URGENT_PERCENT
        }
    });
    let lead = match flagged {
        Some(scoped) => {
            let name = pool_of(scoped).unwrap_or_else(|| label_of(agent, scoped, windows));
            Some(Lead::Flag {
                text: format!("{name} {}%", shown_percent(scoped.percent, options.percent)),
                hint: title(agent, scoped, windows, options.percent),
            })
        }
        None => {
            // A blocked window frees nothing at its own reset.
            let blocked_by = blockers(agent, windows, source.balance.as_ref());
            let blocker = windows
                .iter()
                .position(|other| std::ptr::eq(other, window))
                .and_then(|index| blocked_by.get(index).copied().flatten());
            blocker
                .unwrap_or(window)
                .resets_at
                .map(|at| Lead::Reset(countdown(at - options.now)))
        }
    };
    CompactUsage::Headline {
        lead,
        pool: pool_of(window),
        meter: meter(source, window, String::new(), options),
    }
}
