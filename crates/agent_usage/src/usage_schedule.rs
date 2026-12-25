//! When each agent's quota is read. Nothing here reads or keeps a clock: the
//! store says what time it is, holds the timer and asks here what is due.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};

use crate::{FailureKind, Outcome, usage_store::LocalAgent};

/// Between two regular reads while a window is watched.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// How old an answer has to be before a window coming back asks again.
pub(crate) const FRESH_GAP: Duration = Duration::from_secs(5 * 60);
/// How long a store that has read nothing waits, so that starting up is not
/// also the moment every provider is asked.
pub(crate) const START_DELAY: Duration = Duration::from_secs(1);
/// The wait after a first failure, doubled by each one after it.
const RETRY_BASE: Duration = Duration::from_secs(30);
const RETRY_CAP: Duration = POLL_INTERVAL;
const MAX_STREAK: u32 = 8;

/// A wait a server asked for, kept as its length, so that a clock set back
/// neither cuts it short nor stretches it by as long as the clock was wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    set_at: DateTime<Utc>,
    length: TimeDelta,
}

impl Wait {
    pub(crate) fn new(set_at: DateTime<Utc>, until: DateTime<Utc>) -> Self {
        Self {
            set_at,
            length: (until - set_at).max(TimeDelta::zero()),
        }
    }

    pub(crate) fn ends(self) -> DateTime<Utc> {
        self.set_at
            .checked_add_signed(self.length)
            .unwrap_or(self.set_at)
    }

    /// The wait as it stands at `now`, `None` once it is over. A `now` before
    /// the time it was set means the clock was set back since: it is counted
    /// again from `now`, its whole length.
    pub(crate) fn as_of(self, now: DateTime<Utc>) -> Option<Self> {
        let wait = Self {
            set_at: self.set_at.min(now),
            ..self
        };
        (now < wait.ends()).then_some(wait)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Agent {
    Claude,
    Codex,
    Local(LocalAgent),
}

impl Agent {
    /// Where its source and pace are kept.
    pub(crate) fn source_index(self) -> usize {
        match self {
            Self::Claude => 0,
            Self::Codex => 1,
            Self::Local(agent) => {
                2 + LocalAgent::ALL
                    .iter()
                    .position(|known| *known == agent)
                    .unwrap_or_default()
            }
        }
    }

    /// Whether it can be read again on its own. The others wait for a read of
    /// everything.
    fn read_alone(self) -> bool {
        match self {
            Self::Claude | Self::Codex => true,
            Self::Local(agent) => agent.row().retried_alone,
        }
    }
}

/// Where an agent stands after its last answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Standing {
    #[default]
    Unread,
    /// Numbers, or a settled reason there are none.
    Settled,
    /// A failure that asking again may get past.
    Failed,
    /// A failure that the timer does not ask again about.
    Waiting,
}

/// What the schedule knows of one agent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pace {
    standing: Standing,
    checked_at: Option<DateTime<Utc>>,
    /// The wait the server asked for before being asked again.
    wait: Option<Wait>,
    /// Failures in a row.
    streak: u32,
}

/// What brought the question up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// A window came to the front.
    Activation,
    /// The regular poll is due.
    Scheduled,
    /// A failed read's wait is over.
    Retry,
    /// A person asked, or the account changed.
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) agents: Vec<Agent>,
    /// A read of everything, which the next regular poll is counted from.
    pub(crate) full: bool,
}

/// The wait before the read after the `streak`-th failure in a row.
pub(crate) fn retry_delay(streak: u32) -> Duration {
    let doublings = streak.clamp(1, MAX_STREAK) - 1;
    RETRY_BASE.saturating_mul(1 << doublings).min(RETRY_CAP)
}

/// Whether `gap` has passed since `since`. A time ahead of `now` is one the
/// clock was set back from, which would otherwise hold the read off until the
/// clock caught up.
fn passed(since: Option<DateTime<Utc>>, now: DateTime<Utc>, gap: Duration) -> bool {
    since.is_none_or(|since| (now - since).to_std().map_or(true, |age| age >= gap))
}

/// How far ahead a time may be and still be of now: a clock put right by the
/// network moves by less.
const SLIGHTLY_AHEAD: TimeDelta = TimeDelta::minutes(1);

/// How long ago `at` was, `None` where that is not known: the clock was set
/// back from it. The one place that says so for what was read or reported.
pub(crate) fn age_of(at: DateTime<Utc>, now: DateTime<Utc>) -> Option<TimeDelta> {
    let age = now - at;
    (age >= -SLIGHTLY_AHEAD).then(|| age.max(TimeDelta::zero()))
}

fn later(at: DateTime<Utc>, wait: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(wait)
        .ok()
        .and_then(|wait| at.checked_add_signed(wait))
        .unwrap_or(at)
}

/// How much one agent's state asks for.
enum Due {
    Alone,
    Everything,
}

impl Pace {
    pub(crate) fn note(&mut self, agent: Agent, outcome: &Outcome, now: DateTime<Utc>) {
        let (standing, retry_at) = match outcome {
            Outcome::Keep(failure) => {
                let standing = if waits(agent, failure.kind) {
                    Standing::Waiting
                } else {
                    Standing::Failed
                };
                (standing, failure.retry_at)
            }
            Outcome::Clear(failure) => (Standing::Settled, failure.retry_at),
            Outcome::Windows(_) | Outcome::Absent => (Standing::Settled, None),
        };
        self.streak = match outcome {
            Outcome::Keep(_) => self.streak.saturating_add(1).min(MAX_STREAK),
            _ => 0,
        };
        self.standing = standing;
        self.wait = retry_at.map(|until| Wait::new(now, until));
        self.checked_at = Some(now);
    }

    /// The server's read failed while numbers a running session brought are
    /// still fresh: they stand, and only the server's wait is kept.
    pub(crate) fn note_outlived(&mut self, retry_at: Option<DateTime<Utc>>, now: DateTime<Utc>) {
        self.standing = Standing::Settled;
        self.wait = retry_at.map(|until| Wait::new(now, until));
        self.checked_at = Some(now);
        self.streak = 0;
    }

    /// Nothing has answered for the account now read.
    pub(crate) fn is_unread(&self) -> bool {
        self.standing == Standing::Unread
    }

    /// A running session brought numbers.
    pub(crate) fn note_reported(&mut self) {
        if self.standing != Standing::Unread {
            self.standing = Standing::Settled;
            self.streak = 0;
        }
    }

    /// Makes it due at once, as a new sign-in does.
    pub(crate) fn forget_check(&mut self) {
        self.checked_at = None;
        self.wait = None;
        self.streak = 0;
    }

    /// Drops a wait that is over, and counts again from now what the clock was
    /// set back under. To be called before the pace is asked anything.
    pub(crate) fn take_up_the_clock(&mut self, now: DateTime<Utc>) {
        self.checked_at = self.checked_at.map(|checked| checked.min(now));
        self.wait = self.wait.and_then(|wait| wait.as_of(now));
    }

    /// Whether the server's wait, if it named one, is over.
    pub(crate) fn may_ask(&self, now: DateTime<Utc>) -> bool {
        self.wait.is_none_or(|wait| now >= wait.ends())
    }

    fn due(&self, agent: Agent, now: DateTime<Utc>) -> Option<Due> {
        let retried = |gap: Duration| self.may_ask(now) && passed(self.checked_at, now, gap);
        match self.standing {
            Standing::Unread => Some(Due::Everything),
            Standing::Settled => retried(FRESH_GAP).then_some(Due::Everything),
            Standing::Waiting if agent == Agent::Claude => retried(FRESH_GAP).then_some(Due::Alone),
            Standing::Failed | Standing::Waiting => {
                if agent.read_alone() {
                    retried(retry_delay(self.streak)).then_some(Due::Alone)
                } else {
                    retried(FRESH_GAP).then_some(Due::Everything)
                }
            }
        }
    }

    /// When the timer is to ask about it again by itself, if it is.
    fn retry_wake(&self, agent: Agent, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if self.standing != Standing::Failed || !agent.read_alone() {
            return None;
        }
        let delay = retry_delay(self.streak);
        let mut at = later(
            self.checked_at.map_or(now, |checked| checked.min(now)),
            delay,
        );
        if let Some(wait) = self.wait {
            at = at.max(wait.ends());
        }
        // Overdue means a read is under way or was held back: not at once.
        Some(if at > now {
            at
        } else {
            later(now, delay.min(RETRY_BASE))
        })
    }
}

/// The failures that asking again by the clock cannot mend. Claude's lapsed or
/// absent sign-in is renewed by its own CLI, so it waits for someone to look.
fn waits(agent: Agent, kind: FailureKind) -> bool {
    matches!(
        kind,
        FailureKind::MissingScope
            | FailureKind::NoSubscription
            | FailureKind::UsageUnavailable
            | FailureKind::NeedsPermission
    )
        // Grok's lapsed sign-in is renewed from here, so the clock may end it.
        || (kind == FailureKind::DelegatedRefresh && agent != Agent::Local(LocalAgent::Grok))
        || (agent == Agent::Claude
            && matches!(
                kind,
                FailureKind::StaleToken | FailureKind::MissingCredentials
            ))
}

/// Every agent of `states` a read of everything asks.
fn everything(states: &[(Agent, Pace)], trigger: Trigger, now: DateTime<Utc>) -> Plan {
    let agents = states
        .iter()
        .filter(|(agent, pace)| {
            if trigger == Trigger::Manual {
                return true;
            }
            // Claude is asked sparingly: its endpoint is shared with the CLI.
            let asked_of_late = trigger == Trigger::Activation
                && *agent == Agent::Claude
                && matches!(pace.standing, Standing::Settled | Standing::Waiting)
                && !passed(pace.checked_at, now, FRESH_GAP);
            pace.may_ask(now) && !asked_of_late
        })
        .map(|(agent, _)| *agent)
        .collect();
    Plan { agents, full: true }
}

pub(crate) fn plan(states: &[(Agent, Pace)], trigger: Trigger, now: DateTime<Utc>) -> Plan {
    let alone = match trigger {
        Trigger::Manual | Trigger::Scheduled => return everything(states, trigger, now),
        Trigger::Activation => {
            let mut alone = Vec::new();
            for (agent, pace) in states {
                match pace.due(*agent, now) {
                    Some(Due::Everything) => return everything(states, trigger, now),
                    Some(Due::Alone) => alone.push(*agent),
                    None => {}
                }
            }
            alone
        }
        Trigger::Retry => states
            .iter()
            .filter(|(agent, pace)| {
                pace.standing == Standing::Failed
                    && matches!(pace.due(*agent, now), Some(Due::Alone))
            })
            .map(|(agent, _)| *agent)
            .collect(),
    };
    Plan {
        agents: alone,
        full: false,
    }
}

/// Whether the regular poll is due, counting from `last_poll`.
pub(crate) fn regular_due(last_poll: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    passed(Some(last_poll), now, POLL_INTERVAL)
}

/// When the timer is next to fire.
pub(crate) fn next_wake(
    states: &[(Agent, Pace)],
    last_poll: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    let Some(last_poll) = last_poll else {
        return later(now, START_DELAY);
    };
    let regular = later(last_poll.min(now), POLL_INTERVAL);
    states
        .iter()
        .filter_map(|(agent, pace)| pace.retry_wake(*agent, now))
        .fold(regular, DateTime::min)
}

#[cfg(test)]
#[path = "usage_schedule_tests.rs"]
mod tests;
