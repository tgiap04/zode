//! One account's usage in a few words and bars: in the popover's account list
//! and on the agent manager's account cards. Ported from Orca's
//! `AccountUsageGauge.tsx`, `InlineProviderUsage.tsx` and
//! `account-card-usage.tsx` (MIT).

use chrono::{DateTime, Utc};
use gpui::SharedString;
use i18n::{mark, t, tr, translate};
use project::{CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX};
use settings::{AgentUsageDisplay, AgentUsagePercent};

use crate::{
    FailureKind, SourceState, UsageTone, UsageWindow, WindowKind,
    usage_blocked::blocked_reason,
    usage_chip_values::{Role, role, shown_percent, window_name},
    usage_countdown::{countdown, window_length_label, window_minutes},
    usage_detail::{percent_with_side, reset_caption},
    usage_formats::format_balance,
    usage_order::is_scoped,
    usage_roster::is_signed_out,
    usage_roster_windows::listed_with_blockers,
    usage_row_refresh::offers_refresh,
    usage_status_copy::{provider_name, status_copy},
    usage_tone,
};

/// Draws the two forms.
#[path = "usage_account_gauge_view.rs"]
mod view;

pub use view::account_summary;
pub(crate) use view::{health_bar, render_gauge};

/// What is known of one account.
#[derive(Clone)]
pub struct AccountUsage {
    pub(crate) source: SourceState,
    /// A read of it is under way or about to be.
    pub(crate) reading: bool,
}

impl AccountUsage {
    /// Whether a read of this account could change what is said of it.
    pub fn offers_refresh(&self) -> bool {
        offers_refresh(&self.source, Utc::now())
    }

    pub fn is_reading(&self) -> bool {
        self.reading
    }
}

/// One window of the stacked form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GaugeRow {
    pub(crate) label: String,
    pub(crate) used: u8,
    pub(crate) percent: u8,
    pub(crate) reset: Option<String>,
    pub(crate) blocked: Option<String>,
}

/// The gauge of a row in the account list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Gauge {
    Nothing,
    Reading,
    Unavailable(SharedString),
    NotChecked(SharedString),
    Text(SharedString),
    Stacked(Vec<GaugeRow>),
    Single {
        used: u8,
        percent: u8,
        reset: Option<String>,
    },
}

/// One window on an account card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SummaryRow {
    pub(crate) period: String,
    pub(crate) used: u8,
    pub(crate) percent: u8,
    /// `64% used`.
    pub(crate) value: String,
    pub(crate) stale: bool,
    pub(crate) blocked: Option<String>,
}

/// What an account card says of its account's usage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Summary {
    Reading,
    Unavailable(SharedString),
    NotChecked(SharedString),
    Text(SharedString),
    Rows(Vec<SummaryRow>),
}

/// What is said where nothing could be read of an account.
pub(crate) const UNREADABLE: &str = mark("Zode couldn't read this account's usage");
const WAITS_FOR_CLAUDE: &str = mark("Updates when Claude runs");
const SIGN_IN: &str = mark("Sign in to see usage");

/// How a window's bar is coloured: by how full it is, or not at all while a
/// spent window makes it of no use.
pub(crate) fn bar_tone(used: u8, blocked: bool) -> Option<UsageTone> {
    (!blocked).then(|| usage_tone(used))
}

/// A spend bar is coloured only as it nears its cap.
pub(crate) fn spend_tone(used: u8) -> Option<UsageTone> {
    Some(usage_tone(used)).filter(|tone| *tone != UsageTone::Healthy)
}

/// Whether the account needs signing in before it has any usage to show.
pub(crate) fn needs_sign_in(usage: &AccountUsage) -> bool {
    let agent = usage.source.agent.as_ref();
    usage.source.failure.as_ref().is_some_and(|failure| {
        is_signed_out(failure) || (agent == CODEX && failure.kind == FailureKind::StaleToken)
    })
}

/// Why an account with no window has none, where that is not a good reading.
enum Without {
    Unread(&'static str),
    SignedOut,
    Failed(SharedString),
}

fn without(usage: &AccountUsage) -> Option<Without> {
    let source = &usage.source;
    let agent = source.agent.as_ref();
    let Some(failure) = &source.failure else {
        let never_read = source.fetched_at.is_none() && source.reported_at.is_none();
        return never_read.then_some(Without::Unread(translate(UNREADABLE)));
    };
    Some(if needs_sign_in(usage) {
        Without::SignedOut
    } else if agent == CLAUDE
        && matches!(
            failure.kind,
            FailureKind::StaleToken | FailureKind::Deferred
        )
    {
        Without::Unread(translate(WAITS_FOR_CLAUDE))
    } else if failure.unavailable {
        Without::Unread(translate(UNREADABLE))
    } else {
        Without::Failed(status_copy(agent, failure).label)
    })
}

/// What is said of an account whose only windows are a model's own.
fn not_checked(agent: &str) -> SharedString {
    tr!(
        "Updates the next time {agent} runs.",
        agent = provider_name(agent)
    )
    .into()
}

/// The windows an account is summed up by: not a model's own cap.
fn primary(source: &SourceState) -> Vec<&UsageWindow> {
    let agent = source.agent.as_ref();
    source
        .windows
        .iter()
        .filter(|window| !is_scoped(agent, window, &source.windows))
        .collect()
}

pub(crate) fn gauge(
    usage: &AccountUsage,
    display: AgentUsageDisplay,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Gauge {
    let source = &usage.source;
    let agent = source.agent.as_ref();
    if source.windows.is_empty() {
        if usage.reading {
            return Gauge::Reading;
        }
        return match without(usage) {
            Some(Without::Unread(why)) => Gauge::Unavailable(why.into()),
            Some(Without::SignedOut) => Gauge::Text(translate(SIGN_IN).into()),
            Some(Without::Failed(label)) => Gauge::Text(label),
            None => Gauge::Nothing,
        };
    }
    let Some(headline) = tightest(&primary(source)) else {
        return Gauge::NotChecked(not_checked(agent));
    };
    let pools = source
        .windows
        .iter()
        .any(|window| matches!(window.kind, WindowKind::Named { .. }));
    if display == AgentUsageDisplay::Detailed && !pools {
        return Gauge::Stacked(stacked(source, setting, now));
    }
    // With several spent, the account is free when the last of them resets.
    let resets_at = if headline.is_spent() {
        primary(source)
            .into_iter()
            .filter(|window| window.is_spent())
            .filter_map(|window| window.resets_at)
            .max()
    } else {
        headline.resets_at
    };
    Gauge::Single {
        used: headline.percent.min(100),
        percent: shown_percent(headline.percent, setting),
        reset: resets_at.map(|at| reset_caption(at, now)),
    }
}

/// The most used of `windows`; of two level, the first.
fn tightest<'a>(windows: &[&'a UsageWindow]) -> Option<&'a UsageWindow> {
    windows.iter().copied().reduce(|best, window| {
        if window.percent > best.percent {
            window
        } else {
            best
        }
    })
}

fn stacked(source: &SourceState, setting: AgentUsagePercent, now: DateTime<Utc>) -> Vec<GaugeRow> {
    let agent = source.agent.as_ref();
    let windows = &source.windows;
    let month = |window: &UsageWindow| role(agent, window, windows) == Role::Month;
    // A month is listed only for a plan that has nothing shorter.
    let shorter = windows.iter().any(|window| !month(window));
    listed_with_blockers(source)
        .into_iter()
        .filter(|(window, _)| !(shorter && month(window)))
        .map(|(window, blocker)| GaugeRow {
            label: window_name(agent, window, windows)
                .or_else(|| window_minutes(window.kind).map(window_length_label))
                .unwrap_or_default(),
            used: window.percent.min(100),
            percent: shown_percent(window.percent, setting),
            reset: window.resets_at.map(|at| countdown(at - now)),
            blocked: blocker.and_then(|blocker| blocked_reason(agent, blocker, windows, now)),
        })
        .collect()
}

pub(crate) fn summary(
    usage: &AccountUsage,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Summary {
    let source = &usage.source;
    let agent = source.agent.as_ref();
    let primary = primary(source);
    let Some(most_used) = tightest(&primary) else {
        if !source.windows.is_empty() {
            return Summary::NotChecked(not_checked(agent));
        }
        if usage.reading {
            return Summary::Reading;
        }
        let balance = source.balance.as_ref().and_then(format_balance);
        return match without(usage) {
            Some(Without::Unread(why)) => Summary::Unavailable(why.into()),
            Some(Without::SignedOut) => Summary::Text(translate(SIGN_IN).into()),
            Some(Without::Failed(label)) => Summary::Text(label),
            None => Summary::Text(balance.map_or_else(|| t("No usage data").into(), Into::into)),
        };
    };
    let of_kind = |kind| primary.iter().copied().find(|window| window.kind == kind);
    let windows = match (of_kind(WindowKind::Weekly), of_kind(WindowKind::Session)) {
        (Some(week), Some(session)) => vec![week, session],
        _ => vec![most_used],
    };
    let blocked_by = listed_with_blockers(source);
    let rows = windows.into_iter().map(|window| {
        let percent = shown_percent(window.percent, setting);
        let passed = window.resets_at.is_some_and(|at| at <= now);
        let blocker = blocked_by
            .iter()
            .find(|(other, _)| std::ptr::eq(*other, window))
            .and_then(|(_, blocker)| *blocker);
        SummaryRow {
            period: match window.kind {
                WindowKind::Weekly => t("Weekly").to_string(),
                kind => window_minutes(kind)
                    .map(window_length_label)
                    .unwrap_or_default(),
            },
            used: window.percent.min(100),
            percent,
            value: percent_with_side(percent, setting),
            stale: source.failure.is_some() || (passed && window.percent > 0),
            blocked: blocker
                .and_then(|blocker| blocked_reason(agent, blocker, &source.windows, now)),
        }
    });
    Summary::Rows(rows.collect())
}

#[cfg(test)]
#[path = "usage_account_gauge_tests.rs"]
mod tests;
