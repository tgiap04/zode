//! What each agent's chip on the status bar says, as data: the render draws it
//! and the narrow-window layout measures it. Ported from Orca's
//! `StatusBarProviderSegment.tsx` and `usage-chip-title.ts` (MIT).

use chrono::{DateTime, Local, TimeDelta, Utc};
use gpui::SharedString;
use i18n::{t, tr};
use project::AgentId;
use settings::{AgentUsageDisplay, AgentUsagePercent};
use workspace::StatusBarSettings;

use crate::{
    Failure, FailureKind, SourceState, StatusTone, api_spend,
    api_spend::ApiSpend,
    status_copy,
    usage_agents::LocalAgent,
    usage_chip_values::{
        ValueGroup, WARNING_PERCENT, detailed_values, extra_usage_label, headline_name,
        headline_values, shown_percent,
    },
    usage_detail::percent_with_side,
    usage_format_template::{render_template, template_resets, template_values},
    usage_formats::{format_api_spend, format_balance, format_token_count},
    usage_is_shown,
    usage_order::{headline, sort_for_display},
    usage_schedule,
    usage_status_copy::provider_name,
};

/// How long numbers kept over a calm failure go unmarked.
const CALM_STALE_AFTER: TimeDelta = TimeDelta::minutes(30);

/// How much room a chip has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChipWidth {
    Full,
    /// No mini bar, no status text, the shortest spend unit.
    NoBar,
    /// One percentage and nothing named.
    Headline,
}

#[derive(Clone, Copy)]
pub(crate) struct ChipOptions<'a> {
    pub(crate) display: AgentUsageDisplay,
    pub(crate) percent: AgentUsagePercent,
    /// Empty for the built-in words.
    pub(crate) template: &'a str,
    /// Whether an agent that is not set up is shown: on another machine, where
    /// silence would hide why there is nothing.
    pub(crate) says_why: bool,
    /// Whether a read is in flight, which an unread agent waits for.
    pub(crate) fetching: bool,
    /// The agents with an account saved in Zode.
    pub(crate) saved: &'a [AgentId],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChipBody {
    Pending(&'static str),
    /// `--`: nothing to be had, and nothing to fix.
    Dash,
    /// A muted triangle: a failure worth a look.
    Alert,
    /// A failure that sorts itself out, in words.
    Status(SharedString),
    Spend {
        amount: String,
        unit: &'static str,
        idle: bool,
    },
    /// The windows' numbers; none for an icon on its own.
    Values(Vec<ValueGroup>),
    Template(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chip {
    pub(crate) agent: AgentId,
    /// The mini bar's fill, 0 to 100.
    pub(crate) bar: Option<u8>,
    pub(crate) body: ChipBody,
    /// Money or credits, alone or after the values.
    pub(crate) balance: Option<String>,
    /// Numbers kept from before a failed read.
    pub(crate) stale: bool,
    pub(crate) tooltip: Option<String>,
    /// Whether a percentage is shown, which the unit word then names.
    pub(crate) percentage: bool,
    /// A window at 80 % used or more, whichever way it is stated.
    pub(crate) urgent: bool,
    /// The resets the chip's words count down to.
    pub(crate) countdowns: Vec<DateTime<Utc>>,
    /// The instant at which time alone changes what the chip shows.
    pub(crate) changes_at: Option<DateTime<Utc>>,
    /// The chip named in full, for where it is folded away.
    pub(crate) summary: String,
}

impl Chip {
    fn new(agent: &AgentId, body: ChipBody) -> Self {
        Self {
            agent: agent.clone(),
            bar: None,
            body,
            balance: None,
            stale: false,
            tooltip: None,
            percentage: false,
            urgent: false,
            countdowns: Vec::new(),
            changes_at: None,
            summary: String::new(),
        }
    }
}

/// Failures that only say the agent was never set up here, which Orca leaves
/// off the bar.
fn not_set_up(agent: &str, failure: &Failure) -> bool {
    match (agent, failure.kind) {
        (project::CLAUDE_CODE_AGENT_ID, FailureKind::MissingCredentials) => {
            failure.message.as_str() == crate::NO_CLAUDE_SIGN_IN
        }
        (project::CODEX_AGENT_ID, FailureKind::MissingCredentials) => {
            failure.message.as_str() == "Codex not signed in"
        }
        (project::CODEX_AGENT_ID, FailureKind::CliUnavailable) => true,
        _ => false,
    }
}

/// `Claude: Network issue`, for a chip that shows no words.
fn description(agent: &str, failure: &Failure) -> String {
    let message = match failure.kind {
        FailureKind::MissingCredentials => SharedString::from(t("not signed in")),
        _ => status_copy(agent, failure).label,
    };
    format!("{}: {message}", provider_name(agent))
}

/// The first instant of the local day after the one `now` is in.
pub(crate) fn next_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    // Half a day past a day of any length, so that the day found is the next.
    let tomorrow = api_spend::start_of_day(now, &Local) + TimeDelta::hours(36);
    api_spend::start_of_day(tomorrow, &Local)
}

fn spend_chip(agent: &AgentId, spend: &ApiSpend, narrow: bool, now: DateTime<Utc>) -> Chip {
    let provider = LocalAgent::named(agent.as_ref()).map_or_else(
        || provider_name(agent.as_ref()),
        |local| local.row().short_name,
    );
    let written = format_api_spend(spend);
    let tokens = tr!("{tokens} tokens", tokens = format_token_count(spend.tokens));
    let mut lines = vec![tr!("{provider} · API key", provider)];
    if written.idle {
        lines.push(t("Today: no usage yet").to_string());
    } else if written.tokens {
        lines.push(tr!("Today on this machine: {tokens}", tokens));
        lines.push(if spend.prices_known {
            t("Cost unknown: no list price for this model").to_string()
        } else {
            tr!("Cost unknown: {provider} logs have no prices", provider)
        });
    } else {
        lines.push(tr!(
            "Today on this machine: {amount} · {tokens}",
            amount = written.amount,
            tokens
        ));
        lines.push(
            if spend.partly_unpriced {
                t("Estimated at API list prices. Some models have no price, so the real cost is higher.")
            } else {
                t("Estimated at API list prices")
            }
            .to_string(),
        );
    }
    let unit = match (written.tokens, narrow) {
        (true, false) => t("tok today"),
        (true, true) => t("tok"),
        (false, false) => t("today"),
        (false, true) => "",
    };
    Chip {
        tooltip: Some(lines.join("\n")),
        changes_at: Some(next_midnight(now)),
        ..Chip::new(
            agent,
            ChipBody::Spend {
                amount: written.amount,
                unit,
                idle: written.idle,
            },
        )
    }
}

/// The chip of an agent with a failure and nothing to show beside it.
fn failure_chip(agent: &AgentId, failure: &Failure, narrow: bool) -> Chip {
    let copy = status_copy(agent.as_ref(), failure);
    let body = match copy.tone {
        StatusTone::Calm if narrow => ChipBody::Values(Vec::new()),
        StatusTone::Calm => return Chip::new(agent, ChipBody::Status(copy.label)),
        StatusTone::Notice => ChipBody::Dash,
        StatusTone::Alert => ChipBody::Alert,
    };
    let tooltip = (copy.tone != StatusTone::Calm).then(|| description(agent.as_ref(), failure));
    Chip {
        tooltip,
        ..Chip::new(agent, body)
    }
}

/// When numbers kept over a calm failure start to be marked, which no read
/// will say.
fn marked_from(source: &SourceState) -> Option<DateTime<Utc>> {
    let failure = source.failure.as_ref()?;
    if status_copy(source.agent.as_ref(), failure).tone != StatusTone::Calm {
        return None;
    }
    let read_at = source.fetched_at.max(source.reported_at)?;
    Some(read_at + CALM_STALE_AFTER + TimeDelta::milliseconds(1))
}

fn is_stale(source: &SourceState, now: DateTime<Utc>) -> bool {
    let Some(failure) = &source.failure else {
        return false;
    };
    match status_copy(source.agent.as_ref(), failure).tone {
        StatusTone::Notice => false,
        StatusTone::Calm => source
            .fetched_at
            .max(source.reported_at)
            .and_then(|read_at| usage_schedule::age_of(read_at, now))
            .is_none_or(|age| age > CALM_STALE_AFTER),
        StatusTone::Alert => true,
    }
}

/// What a compact chip stands for, named in full: `Claude Fable 96% used`.
fn title(source: &SourceState, percent: AgentUsagePercent) -> Option<String> {
    let agent = source.agent.as_ref();
    let provider = provider_name(agent);
    let Some(window) = headline(agent, &source.windows) else {
        let balance = source.balance.as_ref().and_then(format_balance)?;
        return Some(format!("{provider} {balance}"));
    };
    let subject = match headline_name(source) {
        Some(name) if name.starts_with(provider) => name,
        Some(name) => format!("{provider} {name}"),
        None => provider.to_string(),
    };
    Some(format!(
        "{subject} {}",
        percent_with_side(shown_percent(window.percent, percent), percent)
    ))
}

fn reading_chip(
    source: &SourceState,
    options: &ChipOptions,
    now: DateTime<Utc>,
    width: ChipWidth,
) -> Chip {
    let compact = options.display == AgentUsageDisplay::Compact || width == ChipWidth::Headline;
    let template = Some(options.template).filter(|template| !template.trim().is_empty());
    let (body, countdowns) = match template {
        Some(template) => {
            let values = template_values(source, options.percent, now, &Local);
            (
                ChipBody::Template(render_template(template, &values)),
                template_resets(source),
            )
        }
        None => {
            let groups = if compact {
                // Narrowed, a Compact chip drops the scoped week's name too.
                headline_values(source, options.percent, width == ChipWidth::Full)
            } else {
                detailed_values(source, options.percent, now)
            };
            let countdowns = groups
                .iter()
                .flat_map(|group| &group.values)
                .filter_map(|value| value.counts_to)
                .collect();
            (ChipBody::Values(groups), countdowns)
        }
    };
    let balance = match template {
        Some(_) => None,
        None if source.windows.is_empty() => source.balance.as_ref().and_then(format_balance),
        None => extra_usage_label(source),
    };
    let bar = (!compact && width == ChipWidth::Full && template.is_none())
        .then(|| headline(source.agent.as_ref(), &source.windows))
        .flatten()
        .map(|window| shown_percent(window.percent, options.percent));
    // Of the source: a format of the user's own may show none of it.
    let has_data =
        !source.windows.is_empty() || source.balance.as_ref().and_then(format_balance).is_some();
    let stale = has_data && is_stale(source, now);
    Chip {
        bar,
        balance,
        stale,
        changes_at: marked_from(source).filter(|_| has_data && !stale),
        tooltip: compact.then(|| title(source, options.percent)).flatten(),
        percentage: !source.windows.is_empty(),
        urgent: source
            .windows
            .iter()
            .any(|window| window.percent >= WARNING_PERCENT),
        countdowns,
        ..Chip::new(&source.agent, body)
    }
}

/// The chip of one agent, `None` where it has no place on the bar.
pub(crate) fn chip(
    source: &SourceState,
    options: &ChipOptions,
    now: DateTime<Utc>,
    width: ChipWidth,
) -> Option<Chip> {
    let summary = title(source, options.percent)
        .unwrap_or_else(|| provider_name(source.agent.as_ref()).to_string());
    Some(Chip {
        summary,
        ..unnamed_chip(source, options, now, width)?
    })
}

fn unnamed_chip(
    source: &SourceState,
    options: &ChipOptions,
    now: DateTime<Utc>,
    width: ChipWidth,
) -> Option<Chip> {
    if source.absent {
        return None;
    }
    let agent = source.agent.as_ref();
    let narrow = width != ChipWidth::Full;
    // A figure held over midnight is yesterday's.
    let today = api_spend::day_of(now, &Local);
    let spend = source.api_spend.as_ref().filter(|spend| spend.day == today);
    let has_data =
        !source.windows.is_empty() || source.balance.as_ref().and_then(format_balance).is_some();
    let never_read = source.fetched_at.is_none() && source.reported_at.is_none();
    if never_read && source.failure.is_none() && spend.is_none() && !has_data {
        let mark = match agent {
            project::ANTIGRAVITY_AGENT_ID => "--",
            _ => "···",
        };
        return options
            .fetching
            .then(|| Chip::new(&source.agent, ChipBody::Pending(mark)));
    }
    if let Some(spend) = spend {
        return Some(spend_chip(&source.agent, spend, narrow, now));
    }
    if let Some(failure) = &source.failure {
        // A sign-in with no plan and nothing billed to show has nothing to say,
        // unless there is another account to move to from the panel.
        if failure.api_key_billing && !has_data && !options.saved.contains(&source.agent) {
            return None;
        }
        if not_set_up(agent, failure) {
            // With an account saved, there is one to move to from the panel.
            let shown = options.says_why || options.saved.contains(&source.agent);
            return shown.then(|| Chip {
                tooltip: Some(description(agent, failure)),
                ..Chip::new(&source.agent, ChipBody::Dash)
            });
        }
        if !has_data {
            return Some(failure_chip(&source.agent, failure, narrow));
        }
    }
    Some(reading_chip(source, options, now, width))
}

#[cfg(test)]
thread_local! {
    /// How many lists of chips this thread has built.
    pub(crate) static LISTS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The chips of every agent the user wants shown, in the order they are listed.
pub(crate) fn chips(
    sources: &[SourceState],
    settings: &StatusBarSettings,
    options: &ChipOptions,
    now: DateTime<Utc>,
    width: ChipWidth,
) -> Vec<Chip> {
    #[cfg(test)]
    LISTS_BUILT.with(|built| built.set(built.get() + 1));
    let mut shown: Vec<&SourceState> = sources
        .iter()
        .filter(|source| usage_is_shown(source.agent.as_ref(), settings))
        .collect();
    sort_for_display(&mut shown);
    shown
        .into_iter()
        .filter_map(|source| chip(source, options, now, width))
        .collect()
}

#[cfg(test)]
#[path = "usage_chips_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "usage_chip_values_tests.rs"]
mod value_tests;
