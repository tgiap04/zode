//! What each row of the usage popover says, as data: the view draws it. Ported
//! from Orca's `UsageRosterPanel.tsx`, `usage-roster-row-state.ts` and
//! `usage-roster-formatting.ts` (MIT).

use chrono::{DateTime, Local, Utc};
use gpui::SharedString;
use i18n::{t, tr, translate};
use project::{ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, AgentId};
use settings::{AgentUsageDisplay, AgentUsagePercent};
use workspace::StatusBarSettings;

use crate::{
    Balance, Failure, FailureKind, Prepaid, SourceState, api_spend,
    api_spend::ApiSpend,
    status_copy,
    usage_agents::{KIMI_AGENT_ID, LocalAgent, MUSE_AGENT_ID},
    usage_balance::{INSUFFICIENT_BALANCE, NO_BALANCE},
    usage_chips::{ChipOptions, ChipWidth, chips},
    usage_failure_words::says,
    usage_formats::{
        format_api_spend, format_balance, format_money, format_token_count, plan_label,
    },
    usage_roster_windows::{CompactUsage, Meter, compact_usage, detailed_usage},
    usage_row_refresh::offers_refresh,
    usage_status_copy::provider_name,
    usage_store::resetting::ResetButton,
};

#[derive(Clone, Copy)]
pub(crate) struct RowOptions {
    pub(crate) display: AgentUsageDisplay,
    pub(crate) percent: AgentUsagePercent,
    pub(crate) now: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RosterRow {
    pub(crate) agent: AgentId,
    pub(crate) name: SharedString,
    pub(crate) plan: Option<String>,
    pub(crate) body: RowBody,
    /// Whether a read of this agent alone could change what the row says.
    pub(crate) offers_refresh: bool,
    /// The way to lift its limit early, which only the store can tell.
    pub(crate) reset: Option<ResetButton>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowBody {
    Detailed {
        reset: Option<String>,
        meters: Vec<Meter>,
    },
    Compact(CompactUsage),
    /// Money or credits where there are no windows.
    Balance(String),
    Status(Status),
}

/// A row without numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) text: SharedString,
    /// A second line under the row.
    pub(crate) second: Option<String>,
    /// The failure's long message, where the text is short for it.
    pub(crate) hint: Option<SharedString>,
    /// `--` where a percentage would stand.
    pub(crate) dashes: bool,
    /// The row leads to signing in.
    pub(crate) sign_in: bool,
}

impl RosterRow {
    pub(crate) fn signs_in(&self) -> bool {
        matches!(&self.body, RowBody::Status(status) if status.sign_in)
    }
}

/// Words that say nobody is signed in, for a failure no kind names.
const SIGNED_OUT_PHRASES: [&str; 13] = [
    "not signed in",
    "not logged in",
    "logged out",
    "authentication required",
    "sign in required",
    "sign-in required",
    "signin required",
    "log in required",
    "log-in required",
    "login required",
    "please sign in",
    "please log in",
    "please reauthenticate",
];

pub(crate) fn is_signed_out(failure: &Failure) -> bool {
    match failure.kind {
        FailureKind::MissingCredentials => true,
        FailureKind::Unknown => {
            let message = failure.message.to_lowercase();
            SIGNED_OUT_PHRASES
                .iter()
                .any(|phrase| says(&message, phrase))
        }
        _ => false,
    }
}

/// Today's spend, where the source has one.
fn todays_spend(source: &SourceState, now: DateTime<Utc>) -> Option<&ApiSpend> {
    let today = api_spend::day_of(now, &Local);
    source.api_spend.as_ref().filter(|spend| spend.day == today)
}

fn spend_status(spend: &ApiSpend, display: AgentUsageDisplay) -> Status {
    let written = format_api_spend(spend);
    if display == AgentUsageDisplay::Compact {
        return Status {
            text: written.today().into(),
            ..Status::default()
        };
    }
    let tokens = tr!("{tokens} tok", tokens = format_token_count(spend.tokens));
    let value = if written.tokens {
        tokens
    } else if spend.tokens > 0 {
        format!("{} · {tokens}", written.amount)
    } else {
        written.amount
    };
    Status {
        text: t("API key · est.").into(),
        second: Some(tr!("today {value}", value)),
        ..Status::default()
    }
}

/// Whether the accounts page has a card for `agent`, for a row to lead to.
fn has_a_card(agent: &str) -> bool {
    agent != KIMI_AGENT_ID && agent != MUSE_AGENT_ID
}

fn failure_status(agent: &str, failure: &Failure) -> Status {
    let copy = status_copy(agent, failure);
    let signed_out = is_signed_out(failure);
    let text = if signed_out {
        t("not signed in").into()
    } else {
        copy.label
    };
    // A sign-in failure's detail is a sentence about sessions, which would
    // hide how to sign in.
    let hint = if signed_out {
        let message = failure.message.shown();
        match &failure.host {
            _ if message.is_empty() => SharedString::default(),
            Some(host) => tr!("{message} (on {host})", message, host).into(),
            None => message.to_string().into(),
        }
    } else {
        copy.detail
    };
    Status {
        hint: (!hint.is_empty() && hint != text).then_some(hint),
        text,
        sign_in: signed_out && has_a_card(agent),
        ..Status::default()
    }
}

fn status_of(source: &SourceState, options: &RowOptions) -> Status {
    let agent = source.agent.as_ref();
    let never_read = source.fetched_at.is_none() && source.reported_at.is_none();
    let status = if let Some(spend) = todays_spend(source, options.now) {
        spend_status(spend, options.display)
    } else if let Some(failure) = &source.failure {
        failure_status(agent, failure)
    } else {
        let text = if never_read {
            t("Loading usage…")
        } else {
            t("No usage data")
        };
        Status {
            text: text.into(),
            ..Status::default()
        }
    };
    Status {
        dashes: agent == ANTIGRAVITY,
        ..status
    }
}

fn body_of(source: &SourceState, options: &RowOptions) -> RowBody {
    if !source.windows.is_empty() {
        return match options.display {
            AgentUsageDisplay::Detailed => detailed_usage(source, options),
            AgentUsageDisplay::Compact => RowBody::Compact(compact_usage(source, options)),
        };
    }
    let balance = match (&source.balance, options.display) {
        (Some(Balance::Prepaid(prepaid)), AgentUsageDisplay::Detailed) => {
            Some(detailed_prepaid(prepaid))
        }
        (balance, _) => balance.as_ref().and_then(format_balance),
    };
    match balance {
        Some(balance) => RowBody::Balance(balance),
        None => RowBody::Status(status_of(source, options)),
    }
}

/// Each currency's total, with where the money came from when it came from
/// both, and that it has run short when it has.
fn detailed_prepaid(prepaid: &Prepaid) -> String {
    if prepaid.entries.is_empty() {
        return if prepaid.available {
            translate(NO_BALANCE)
        } else {
            translate(INSUFFICIENT_BALANCE)
        }
        .to_string();
    }
    let mut parts: Vec<String> = prepaid
        .entries
        .iter()
        .map(|entry| {
            let total = format_money(&entry.total);
            if entry.granted.minor > 0 && entry.topped_up.minor > 0 {
                tr!(
                    "{total} ({topped_up} topped up · {granted} granted)",
                    total,
                    topped_up = format_money(&entry.topped_up),
                    granted = format_money(&entry.granted)
                )
            } else {
                total
            }
        })
        .collect();
    if !prepaid.available {
        parts.push(t("Insufficient balance").to_string());
    }
    parts.join("   ")
}

pub(crate) fn roster_row(source: &SourceState, options: &RowOptions) -> RosterRow {
    let agent = source.agent.as_ref();
    let name = match LocalAgent::named(agent) {
        Some(local) if todays_spend(source, options.now).is_some() => local.row().short_name,
        _ => provider_name(agent),
    };
    let body = body_of(source, options);
    let plan = source
        .plan
        .as_deref()
        .or_else(|| source.failure.as_ref()?.plan.as_deref())
        .and_then(|plan| plan_label(agent, plan));
    let signs_in = matches!(&body, RowBody::Status(status) if status.sign_in);
    RosterRow {
        agent: source.agent.clone(),
        name: name.to_string().into(),
        plan,
        offers_refresh: !signs_in && offers_refresh(source, options.now),
        body,
        reset: None,
    }
}

/// The rows of the agents the bar may show, in the bar's order.
pub(crate) fn roster_rows(
    sources: &[SourceState],
    settings: &StatusBarSettings,
    options: &ChipOptions,
    now: DateTime<Utc>,
) -> Vec<RosterRow> {
    let row = RowOptions {
        display: options.display,
        percent: options.percent,
        now,
    };
    chips(sources, settings, options, now, ChipWidth::Full)
        .iter()
        .filter_map(|chip| sources.iter().find(|source| source.agent == chip.agent))
        .map(|source| roster_row(source, &row))
        .collect()
}

#[cfg(test)]
#[path = "usage_roster_tests.rs"]
mod tests;
