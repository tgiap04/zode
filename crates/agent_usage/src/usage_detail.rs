//! What the side panel's card says of one agent, as data: the view draws it.
//! Ported from Orca's `provider-usage-panel.tsx`,
//! `provider-extra-usage-section.tsx` and `provider-usage-error-message.tsx`
//! (MIT).

use chrono::{DateTime, Utc};
use gpui::SharedString;
use i18n::{mark, t, tr, translate};
use project::{
    AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX, CURSOR_AGENT_ID as CURSOR,
    OPENCODE_AGENT_ID as OPENCODE,
};
use settings::AgentUsagePercent;

use crate::{
    Balance, Failure, FailureKind, Money, Prepaid, SourceState, UsageWindow, WindowKind,
    usage_balance::{INSUFFICIENT_BALANCE, NO_BALANCE, UnreadBalance},
    usage_blocked::blocked_reason,
    usage_chip_values::{Role, role, shown_percent, window_name},
    usage_countdown::{countdown, window_length_label, window_minutes},
    usage_formats::{format_balance, format_money, plan_label},
    usage_roster_windows::listed_with_blockers,
    usage_schedule::age_of,
    usage_status_copy::{provider_name, status_copy},
};

/// What Orca calls numbers that a failed refresh left standing.
pub(crate) const STALE: &str = mark("Refresh failed — showing cached data");

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Card {
    pub(crate) agent: AgentId,
    pub(crate) name: SharedString,
    pub(crate) plan: Option<String>,
    /// When the numbers were read; `None` where the card has no meters to
    /// refresh or to turn round.
    pub(crate) updated: Option<String>,
    pub(crate) body: CardBody,
    /// Whether there are figures to state from the other side: none where the
    /// card asks to sign in.
    pub(crate) offers_unit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardBody {
    /// Nothing is to be had, and why.
    Unavailable(SharedString),
    /// A read that failed with nothing to show beside it.
    Failed {
        label: SharedString,
        message: SharedString,
    },
    NoData,
    Numbers {
        windows: Vec<DetailWindow>,
        extra: Option<Extra>,
        note: Option<Note>,
    },
}

/// What is said under numbers kept past a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Note {
    pub(crate) label: Option<SharedString>,
    pub(crate) message: SharedString,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DetailWindow {
    pub(crate) label: String,
    pub(crate) reset: Option<String>,
    pub(crate) used: u8,
    /// As the user's setting states it, which is how far the bar is filled.
    pub(crate) percent: u8,
    /// Why a spent window makes this one useless for now.
    pub(crate) blocked: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Extra {
    Line {
        title: &'static str,
        line: String,
    },
    /// Money that could not be read.
    Unread {
        title: &'static str,
        status: &'static str,
        why: Option<&'static str>,
    },
    /// Money paid in advance, a block for each currency of it.
    Prepaid {
        blocks: Vec<PrepaidBlock>,
        notice: Option<&'static str>,
    },
    /// Money spent against a cap.
    Capped {
        title: &'static str,
        used: u8,
        percent: u8,
        amounts: String,
        share: String,
        balance: Option<String>,
    },
}

/// What an account holds in one currency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrepaidBlock {
    pub(crate) title: String,
    pub(crate) total: String,
    pub(crate) topped_up: String,
    pub(crate) granted: String,
}

pub(crate) fn card(
    source: &SourceState,
    reading: bool,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Card {
    let agent = source.agent.as_ref();
    let body = body(source, reading, setting, now);
    // Claude's and Codex's cards head an account, so they keep their header
    // over a failure too. The others' says only the failure then.
    let has_accounts = matches!(agent, CLAUDE | CODEX);
    let billed_by_key = source
        .failure
        .as_ref()
        .is_some_and(|failure| failure.api_key_billing);
    let headed = match body {
        CardBody::Numbers { .. } => true,
        CardBody::Unavailable(_) => false,
        CardBody::Failed { .. } | CardBody::NoData => has_accounts && !billed_by_key,
    };
    Card {
        agent: source.agent.clone(),
        name: provider_name(agent).to_string().into(),
        plan: source
            .plan
            .as_deref()
            .and_then(|raw| plan_label(agent, raw)),
        updated: headed.then(|| updated(source, reading && has_accounts, now)),
        body,
        offers_unit: !asks_to_sign_in(source),
    }
}

fn body(
    source: &SourceState,
    reading: bool,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> CardBody {
    let agent = source.agent.as_ref();
    let has_data =
        !source.windows.is_empty() || source.balance.as_ref().and_then(format_balance).is_some();
    if let Some(failure) = &source.failure {
        let copy = status_copy(agent, failure);
        // A sign-in Codex has to make again: its numbers are not to be trusted.
        if asks_to_sign_in(source) {
            return CardBody::Failed {
                label: copy.label,
                message: t("Sign in to see usage.").into(),
            };
        }
        if !has_data {
            return if failure.unavailable && failure.kind != FailureKind::MissingCredentials {
                CardBody::Unavailable(copy.detail)
            } else {
                CardBody::Failed {
                    label: copy.label,
                    message: copy.detail,
                }
            };
        }
    } else if source.fetched_at.is_none() && source.reported_at.is_none() && !reading {
        return CardBody::NoData;
    }
    CardBody::Numbers {
        windows: windows(source, setting, now),
        extra: extra(agent, source.balance.as_ref(), setting),
        note: source.failure.as_ref().map(|failure| note(agent, failure)),
    }
}

/// A Codex token that only signing in again replaces.
fn asks_to_sign_in(source: &SourceState) -> bool {
    source.agent.as_ref() == CODEX
        && source
            .failure
            .as_ref()
            .is_some_and(|failure| failure.kind == FailureKind::StaleToken)
}

/// The line about numbers kept past a failure. A notice of Zode's own, whose
/// label is its whole message, is no failed refresh.
fn note(agent: &str, failure: &Failure) -> Note {
    let copy = status_copy(agent, failure);
    Note {
        label: (copy.label != copy.detail).then(|| translate(STALE).into()),
        message: copy.detail,
    }
}

/// Empty where the clock was set back since, so that the age is not known.
fn updated(source: &SourceState, refreshing: bool, now: DateTime<Utc>) -> String {
    if refreshing {
        return t("Refreshing…").to_string();
    }
    let Some(at) = source.fetched_at.max(source.reported_at) else {
        return t("Not yet updated").to_string();
    };
    let Some(age) = age_of(at, now) else {
        return String::new();
    };
    match age.num_minutes() {
        ..=0 => t("Updated just now").to_string(),
        minutes @ 1..=59 => tr!("Updated {minutes}m ago", minutes),
        minutes => tr!("Updated {minutes}h ago", minutes = minutes / 60),
    }
}

/// `64% used` or `36% left`, by which of the two the figures state.
pub(crate) fn percent_with_side(percent: u8, setting: AgentUsagePercent) -> String {
    match setting {
        AgentUsagePercent::Used => tr!("{percent}% used", percent),
        AgentUsagePercent::Remaining => tr!("{percent}% left", percent),
    }
}

fn windows(
    source: &SourceState,
    setting: AgentUsagePercent,
    now: DateTime<Utc>,
) -> Vec<DetailWindow> {
    let agent = source.agent.as_ref();
    listed_with_blockers(source)
        .into_iter()
        .map(|(window, blocker)| DetailWindow {
            label: label(agent, window, &source.windows),
            reset: window.resets_at.map(|at| reset_caption(at, now)),
            used: window.percent.min(100),
            percent: shown_percent(window.percent, setting),
            blocked: blocker
                .and_then(|blocker| blocked_reason(agent, blocker, &source.windows, now)),
        })
        .collect()
}

/// `resets in 3d 2h`, `resets now`.
pub(crate) fn reset_caption(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if at > now {
        tr!("resets in {time}", time = countdown(at - now))
    } else {
        t("resets now").to_string()
    }
}

/// A window's name on the card: its pool's or model's, else the session by its
/// length and the longer ones by what they are.
fn label(agent: &str, window: &UsageWindow, windows: &[UsageWindow]) -> String {
    if let Some(name) = window_name(agent, window, windows) {
        return name;
    }
    match (window.kind, role(agent, window, windows)) {
        // Cursor's one unnamed window is its plan's total.
        (WindowKind::Span(_), _) if agent == CURSOR => t("Plan").to_string(),
        (WindowKind::Weekly, _) => t("Weekly").to_string(),
        (_, Role::Month) => t("Monthly").to_string(),
        (kind, _) => window_minutes(kind)
            .map(window_length_label)
            .or_else(|| window.label.as_ref().map(ToString::to_string))
            .unwrap_or_else(|| t("Session").to_string()),
    }
}

/// The section for money or credits beside the windows.
fn extra(agent: &str, balance: Option<&Balance>, setting: AgentUsagePercent) -> Option<Extra> {
    let balance = balance?;
    let title = match agent {
        CLAUDE => t("Usage credits"),
        OPENCODE => t("Zen balance"),
        CODEX => t("Credits"),
        _ => t("Balance"),
    };
    let available = |money: &Money| tr!("{money} available", money = format_money(money));
    let line = match balance {
        Balance::Money(money) => available(money),
        Balance::Credits(credits) if credits.unlimited => t("Unlimited").to_string(),
        Balance::Credits(_) => tr!("{money} available", money = format_balance(balance)?),
        Balance::Spend {
            spent: Some(spent),
            limit,
            percent: Some(percent),
            balance,
        } => {
            let shown = shown_percent(*percent, setting);
            return Some(Extra::Capped {
                title,
                used: (*percent).min(100),
                percent: shown,
                amounts: format!("{} / {}", format_money(spent), format_money(limit)),
                share: percent_with_side(shown, setting),
                balance: balance
                    .as_ref()
                    .map(|money| tr!("Balance {money}", money = format_money(money))),
            });
        }
        Balance::Spend {
            balance: Some(money),
            ..
        } => available(money),
        Balance::Spend { limit, .. } => tr!("Limit {money}", money = format_money(limit)),
        Balance::Unlimited => return None,
        Balance::Prepaid(prepaid) => return Some(prepaid_extra(prepaid)),
        // Orca's words.
        Balance::Unread(unread) => {
            return Some(Extra::Unread {
                title,
                status: match unread {
                    UnreadBalance::RefreshFailed => t("Refresh failed"),
                    UnreadBalance::NotInReply | UnreadBalance::NoneNamed => t("Unavailable"),
                },
                why: (*unread == UnreadBalance::NotInReply)
                    .then_some(t("Balance is not included in this usage response.")),
            });
        }
    };
    Some(Extra::Line { title, line })
}

fn prepaid_extra(prepaid: &Prepaid) -> Extra {
    let short = (!prepaid.available).then(|| translate(INSUFFICIENT_BALANCE));
    if prepaid.entries.is_empty() {
        return Extra::Line {
            title: "Balance",
            line: short.unwrap_or_else(|| translate(NO_BALANCE)).to_string(),
        };
    }
    let several = prepaid.entries.len() > 1;
    let blocks = prepaid
        .entries
        .iter()
        .map(|entry| PrepaidBlock {
            title: if several {
                format!("Balance ({})", entry.total.currency)
            } else {
                t("Balance").to_string()
            },
            total: format_money(&entry.total),
            topped_up: tr!("Topped up {money}", money = format_money(&entry.topped_up)),
            granted: tr!("Granted {money}", money = format_money(&entry.granted)),
        })
        .collect();
    Extra::Prepaid {
        blocks,
        notice: short,
    }
}

#[cfg(test)]
#[path = "usage_detail_tests.rs"]
mod tests;
