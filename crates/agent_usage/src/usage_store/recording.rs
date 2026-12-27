//! What goes into the history of readings: every good read this store is given,
//! of the account in use, of the ones that are not, of a running session's
//! report and of a remote host. Orca's `service-readings.ts`.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
};

use agent_toolkit::accounts::{self, Accounts, Provider};
use gpui::{App, AppContext as _, Context, Entity, SharedString, Task};
use project::AgentId;
use util::ResultExt as _;

use super::{AgentUsageStore, GlobalAgentUsageStore, UsageHost};
use crate::{
    Outcome, UsageWindow,
    usage_agents::LocalAgent,
    usage_cache::UsageCache,
    usage_parts::{Part, READS_THIS_MACHINE},
    usage_readings::{ReadingPoint, Series, window_key, window_tag},
    usage_readings_store::{Place, ReadingLog, ReadingsFile},
};

/// What an account that cannot be told apart from others goes by: a remote
/// host's sign-in, and an agent that has one only.
const DEFAULT_ACCOUNT: &str = "default";
const THIS_MACHINE: &str = "local";

/// One window's history, as it is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingSeries {
    /// The agent's name.
    pub agent: SharedString,
    /// The remote host it was read on, `None` for this machine.
    pub host: Option<SharedString>,
    /// What the account is called now, where the agent has accounts.
    pub account: Option<SharedString>,
    /// Tells one account's series from another's.
    pub account_key: SharedString,
    /// The window's name in a legend.
    pub window: SharedString,
    /// Oldest first.
    pub points: Vec<ReadingPoint>,
}

/// A good read, noted before its part is taken up.
pub(super) struct GoodRead {
    source: usize,
    account: String,
}

impl AgentUsageStore {
    /// `None` for a read that brought no numbers, or nobody's: someone else
    /// signed in while it was out, or who it was cannot be told.
    pub(super) fn good_read(&self, part: &Part) -> Option<GoodRead> {
        let (agent, outcome, sign_in) = match part {
            Part::Claude {
                outcome, sign_in, ..
            } => (project::CLAUDE_CODE_AGENT_ID, outcome, Some(sign_in)),
            Part::Codex {
                outcome, sign_in, ..
            } => (project::CODEX_AGENT_ID, outcome, Some(sign_in)),
            Part::Local(agent, outcome) => (agent.row().id, outcome, None),
        };
        if !matches!(outcome, Outcome::Windows(_)) {
            return None;
        }
        let account = match sign_in {
            // Another machine's sign-in cannot be looked at from here.
            Some(sign_in) if !self.speaks_for_another_machine() => {
                sign_in.as_ref()?.history_account()?.to_string()
            }
            _ => DEFAULT_ACCOUNT.to_string(),
        };
        let source = self
            .sources
            .iter()
            .position(|source| source.agent.as_ref() == agent)?;
        Some(GoodRead { source, account })
    }

    pub(super) fn record_read(&mut self, read: GoodRead, cx: &mut Context<Self>) {
        if let Some(source) = self.sources.get(read.source) {
            let (agent, windows) = (source.agent.clone(), source.windows.clone());
            self.record_history(&agent, &read.account, &windows, cx);
        }
    }

    /// Adds `windows`, just read of `account`, to the history.
    pub(super) fn record_history(
        &mut self,
        agent: &AgentId,
        account: &str,
        windows: &[UsageWindow],
        cx: &mut Context<Self>,
    ) {
        let Some(history) = self.history.clone() else {
            return;
        };
        let (connection, host) = match &self.host {
            UsageHost::Remote {
                connection, label, ..
            } => (Some(connection.to_string()), Some(label.clone())),
            UsageHost::ThisMachine | UsageHost::Unreachable => (None, None),
        };
        let now = self.now(cx).timestamp();
        history.update(cx, |history, cx| {
            let mut seen = HashSet::new();
            for window in windows {
                let key = window_key(window);
                if !seen.insert(key.clone()) {
                    continue;
                }
                let place = Place {
                    connection: connection.clone(),
                    agent: agent.to_string(),
                    account: account.to_string(),
                    window: key,
                };
                let resets_at = window.resets_at.map(|resets_at| resets_at.timestamp());
                let point = ReadingPoint(now, window.percent.min(100), resets_at);
                let host = host.as_ref().map(SharedString::as_str);
                history.add(place, &window_tag(window), host, point, cx);
            }
        });
    }
}

/// The history of this app and what tells its accounts apart.
fn history_of_the_app(cx: &mut App) -> Option<(UsageCache, Entity<ReadingLog>)> {
    if let Some(store) = cx.try_global::<GlobalAgentUsageStore>() {
        let store = store.0.read(cx);
        if let (Some(cache), Some(history)) = (&store.cache, &store.history) {
            return Some((cache.clone(), history.clone()));
        }
    }
    // With every indicator switched off there is no store, and the history of
    // before is still there.
    READS_THIS_MACHINE.then(|| {
        let cache = UsageCache::of_the_user();
        let history = ReadingLog::of_the_app(ReadingsFile::beside(&cache.file), cx);
        (cache, history)
    })
}

/// The history of the last fourteen days, the account in use or not.
pub fn readings(cx: &mut App) -> Task<Vec<ReadingSeries>> {
    let Some((cache, history)) = history_of_the_app(cx) else {
        return Task::ready(Vec::new());
    };
    let kept = history.read(cx).snapshot(cx);
    cx.background_spawn(async move { named(kept.await, &cache) })
}

/// Drops the history of the account that was kept in `home`, and reads afresh
/// the one now in use where that was removed. The account in use is still the
/// same one otherwise, and so is how long its server is to be left alone.
pub fn account_removed(provider: Provider, home: PathBuf, was_in_use: bool, cx: &mut App) {
    if was_in_use {
        super::account_changed(provider, cx);
    } else {
        super::inactive::list_accounts_again(cx);
    }
    let Some((cache, history)) = history_of_the_app(cx) else {
        return;
    };
    let account = cx.background_spawn(async move {
        cache
            .sign_in(provider, Some(&home))
            .history_account()
            .map(str::to_string)
    });
    cx.spawn(async move |cx| match account.await {
        Some(account) => {
            history.update(cx, |history, cx| history.remove_account(account, cx));
        }
        None => log::warn!("agent usage: the removed account's history could not be found"),
    })
    .detach();
}

/// The accounts Zode can name, by agent and by what the history calls them,
/// with their order in a list. Blocking.
fn account_labels(cache: &UsageCache) -> HashMap<(&'static str, String), (usize, SharedString)> {
    let known: Accounts = agent_toolkit::store::load(&cache.accounts_file)
        .log_err()
        .unwrap_or_default();
    let mut labels = HashMap::new();
    for (provider, agent) in [
        (Provider::Claude, project::CLAUDE_CODE_AGENT_ID),
        (Provider::Codex, project::CODEX_AGENT_ID),
    ] {
        if let Some(own) = cache.sign_in(provider, None).history_account() {
            labels.insert((agent, own.to_string()), (0, "System default".into()));
        }
        for (index, account) in known.of(provider).enumerate() {
            let Some(home) = accounts::home(&cache.accounts_root, account).log_err() else {
                continue;
            };
            if let Some(key) = cache.sign_in(provider, Some(&home)).history_account() {
                let label = account.label.clone().into();
                labels.insert((agent, key.to_string()), (index + 1, label));
            }
        }
    }
    labels
}

/// `kept` as it is shown: this machine first, the agents in the menu's order and
/// each agent's accounts in the list's. Blocking.
fn named(kept: BTreeMap<String, Series>, cache: &UsageCache) -> Vec<ReadingSeries> {
    let labels = account_labels(cache);
    let agents: Vec<(&str, &str)> = [
        (project::CLAUDE_CODE_AGENT_ID, "Claude"),
        (project::CODEX_AGENT_ID, "Codex"),
    ]
    .into_iter()
    .chain(LocalAgent::ALL.map(|agent| (agent.row().id, agent.row().name)))
    .collect();
    let mut rows: Vec<_> = kept
        .into_iter()
        .filter_map(|(name, series)| {
            let mut parts = name.split('|');
            let (host, agent, account) = (parts.next()?, parts.next()?, parts.next()?);
            let position = agents.iter().position(|(id, _)| *id == agent)?;
            let (id, agent_name) = *agents.get(position)?;
            let has_accounts = id == project::CLAUDE_CODE_AGENT_ID || id == project::CODEX_AGENT_ID;
            let (order, label) = match labels.get(&(id, account.to_string())) {
                Some((order, label)) if host == THIS_MACHINE => (*order, Some(label.clone())),
                _ => (
                    usize::MAX,
                    (has_accounts && host == THIS_MACHINE)
                        .then(|| i18n::t("Another sign-in").into()),
                ),
            };
            let shown = ReadingSeries {
                agent: agent_name.into(),
                host: series.host.map(Into::into),
                account: label,
                account_key: format!("{host}|{account}").into(),
                window: i18n::translated(&series.tag)
                    .map_or_else(|| series.tag.clone().into(), Into::into),
                points: series.points,
            };
            Some(((shown.host.clone(), position, order), shown))
        })
        .collect();
    // Stable, so that an account's windows stay in the order of their names.
    rows.sort_by(|(one, _), (other, _)| one.cmp(other));
    rows.into_iter().map(|(_, series)| series).collect()
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
