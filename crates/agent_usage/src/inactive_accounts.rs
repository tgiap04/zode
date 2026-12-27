//! The saved accounts that are not in use, as the popover and the agent manager
//! list them: what was read of each, and when the next may be asked. Ported
//! from Orca's `service-inactive-claude-fetch.ts` and
//! `service-inactive-accounts.ts` (MIT).
//!
//! Everything read here stays in memory: none of it reaches the saved numbers.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

use agent_toolkit::accounts::{self, Accounts, Provider};
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::{SharedString, Task};
use i18n::t;
use project::AgentId;

use crate::{
    SourceState, usage_cache::UsageCache, usage_parts::machine_variable, usage_schedule::Wait,
    usage_sign_in,
};

#[path = "inactive_accounts/read.rs"]
pub(crate) mod read;

/// How long an account is left alone after it was asked.
pub(crate) const DEBOUNCE: TimeDelta = TimeDelta::seconds(60);
/// How long after one request the next account's goes out.
pub(crate) const STAGGER: TimeDelta = TimeDelta::seconds(2);
/// How long a sweep stays stopped after any refusal. A rate limit also holds it
/// for the wait kept in [`crate::claude_holds::ClaudeHolds`].
pub(crate) const STOPPED_FOR: TimeDelta = TimeDelta::seconds(60);

/// What the pacing knows of one account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) selected: bool,
    /// Its config home is the selected account's, so that reading covers it.
    pub(crate) shares_selected_home: bool,
    pub(crate) asked_at: Option<DateTime<Utc>>,
    pub(crate) retry_at: Option<DateTime<Utc>>,
}

impl Candidate {
    fn is_due(&self, now: DateTime<Utc>) -> bool {
        !self.selected
            && !self.shares_selected_home
            && self.retry_at.is_none_or(|retry_at| retry_at <= now)
            // One from a clock since set back says nothing of how long ago.
            && self
                .asked_at
                .is_none_or(|asked_at| asked_at > now || now - asked_at >= DEBOUNCE)
    }
}

/// What a sweep does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Asks the candidate at this index.
    Read(usize),
    Wait(Duration),
    Done,
}

pub(crate) fn next_read(
    candidates: &[Candidate],
    last_sent_at: Option<DateTime<Utc>>,
    stopped_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Step {
    if stopped_until.is_some_and(|until| now < until) {
        return Step::Done;
    }
    let Some(due) = candidates
        .iter()
        .position(|candidate| candidate.is_due(now))
    else {
        return Step::Done;
    };
    last_sent_at
        .map(|sent| sent + STAGGER - now)
        .filter(|wait| *wait > TimeDelta::zero() && *wait <= STAGGER)
        .and_then(|wait| wait.to_std().ok())
        .map_or(Step::Read(due), Step::Wait)
}

/// An account as listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listed {
    /// `None` for the CLI's own sign-in.
    pub(crate) id: Option<String>,
    pub(crate) label: SharedString,
    /// Who it is signed in as, where that can be told.
    pub(crate) identity: Option<String>,
    /// What tells one sign-in from another: the organization or account
    /// counts too, under one address.
    pub(crate) who: Option<String>,
    /// The config home its sign-in is in.
    pub(crate) home: PathBuf,
}

/// A provider's accounts, the CLI's own sign-in first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) accounts: Vec<Listed>,
    pub(crate) selected: Option<String>,
}

impl Listing {
    /// The accounts of `provider` saved under `cache`. Blocking.
    pub(crate) fn load(provider: Provider, cache: &UsageCache) -> Result<Self> {
        let known: Accounts = agent_toolkit::store::load(&cache.accounts_file)?;
        let own_home = own_home(provider, cache);
        let moved = machine_variable(Provider::Claude.home_variable());
        let who = |home: &Path| usage_sign_in::identity(provider, home, moved.as_deref());
        let mut listed = vec![Listed {
            id: None,
            label: t("System default").into(),
            identity: accounts::signed_in_as(provider, own_home),
            who: who(own_home),
            home: own_home.to_path_buf(),
        }];
        for account in known.of(provider) {
            let home = accounts::home(&cache.accounts_root, account)?;
            listed.push(Listed {
                id: Some(account.id.clone()),
                label: account.label.clone().into(),
                identity: accounts::signed_in_as(provider, &home),
                who: who(&home),
                home,
            });
        }
        Ok(Self {
            accounts: listed,
            selected: known.selected(provider).map(|account| account.id.clone()),
        })
    }

    pub(crate) fn home_of(&self, id: Option<&str>) -> Option<&PathBuf> {
        self.accounts
            .iter()
            .find(|account| account.id.as_deref() == id)
            .map(|account| &account.home)
    }
}

/// Where `provider`'s CLI keeps its own sign-in.
pub(crate) fn own_home(provider: Provider, cache: &UsageCache) -> &PathBuf {
    match provider {
        Provider::Claude => &cache.claude_home,
        Provider::Codex => &cache.codex_home,
    }
}

/// What is held of one account that was listed.
pub(crate) struct Held {
    pub(crate) source: SourceState,
    pub(crate) asked_at: Option<DateTime<Utc>>,
    pub(crate) reading: bool,
    /// A person asked for the read it is due.
    pub(crate) pressed: bool,
    /// Who it was last seen signed in as, whose the numbers are.
    identity: Option<String>,
}

impl Held {
    pub(crate) fn new(agent: AgentId) -> Self {
        Self {
            source: SourceState::new(agent),
            asked_at: None,
            reading: false,
            pressed: false,
            identity: None,
        }
    }

    /// Takes up who the account is signed in as now, dropping what was read of
    /// whoever it was before, or while it was nobody. A sign-in that names
    /// nobody says nothing.
    pub(crate) fn follow_identity(&mut self, identity: Option<&str>) {
        let Some(identity) = identity else {
            return;
        };
        let another = match &self.identity {
            Some(known) => known != identity,
            None => self.source.windows.is_empty(),
        };
        if another {
            *self = Self {
                pressed: self.pressed,
                ..Self::new(self.source.agent.clone())
            };
        }
        self.identity = Some(identity.to_string());
    }
}

/// What is held of one provider's accounts.
#[derive(Default)]
pub(crate) struct Others {
    /// `None` until first looked up.
    pub(crate) listing: Option<Listing>,
    pub(crate) held: HashMap<Option<String>, Held>,
    pub(crate) last_sent_at: Option<DateTime<Utc>>,
    /// Read through [`Wait::as_of`], so that a clock set back does not
    /// lengthen it.
    pub(crate) stopped_until: Option<Wait>,
    /// Counts the changes of account, after which a list made before is old.
    pub(crate) changes: u64,
    watchers: Vec<Weak<()>>,
    /// The sweep, while one runs.
    pub(crate) sweep: Option<Task<()>>,
}

impl Others {
    /// Has no account asked before `until`, or before the end of a longer stop.
    pub(crate) fn stop_until(&mut self, now: DateTime<Utc>, until: DateTime<Utc>) {
        let until = self
            .stopped_until
            .and_then(|wait| wait.as_of(now))
            .map_or(until, |wait| wait.ends().max(until));
        self.stopped_until = Some(Wait::new(now, until));
    }

    pub(crate) fn watch(&mut self, watch: &AccountsWatch) {
        self.watchers.retain(|watcher| watcher.strong_count() > 0);
        self.watchers.push(Rc::downgrade(&watch.0));
    }

    /// Whether a list of these accounts is still on screen.
    pub(crate) fn is_watched(&self) -> bool {
        self.watchers
            .iter()
            .any(|watcher| watcher.strong_count() > 0)
    }
}

/// Held for as long as a list of accounts is on screen. Nothing is read once
/// the last one is dropped.
pub struct AccountsWatch(Rc<()>);

impl AccountsWatch {
    pub(crate) fn new() -> Self {
        Self(Rc::new(()))
    }
}

#[cfg(test)]
#[path = "inactive_accounts_tests.rs"]
mod tests;
