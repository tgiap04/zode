//! What goes into the history of readings: every good read this store is given,
//! of the account in use, of the ones that are not, of a running session's
//! report and of a remote host. Orca's `service-readings.ts`.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

use agent_toolkit::accounts::{self, Accounts, Provider};
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Context, Entity, Global, SharedString, Task};
use project::AgentId;
use util::ResultExt as _;

use super::{AgentUsageStore, GlobalAgentUsageStore, UsageHost};
use crate::{
    Outcome, UsageWindow,
    usage_agents::LocalAgent,
    usage_cache::UsageCache,
    usage_parts::{Part, READS_THIS_MACHINE},
    usage_reading::AccountKey,
    usage_readings::{ReadingPoint, Series, window_key, window_tag},
    usage_readings_store::{Place, ReadingLog, ReadingsFile},
    usage_sign_in,
};

/// What an account that cannot be told apart from others goes by: a remote
/// host's sign-in, and an agent that names none.
const DEFAULT_ACCOUNT: &str = "default";
const THIS_MACHINE: &str = "local";
/// The most of what an account's sign-ins said that is remembered.
const MAX_SIGN_INS_SAID: usize = 8;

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
    account: Told,
}

/// What a good read is told from those of other accounts by.
enum Told {
    /// What the history calls the account already.
    Name(String),
    /// What an agent's sign-in said of the account, and the first thing of it,
    /// to be hashed before it is written down.
    SignIn { account: AccountKey, mark: u64 },
}

/// The account each agent's readings are named for in this run.
#[derive(Default)]
struct NamedSignIns(HashMap<AgentId, NamedSignIn>);

impl Global for NamedSignIns {}

struct NamedSignIn {
    mark: u64,
    /// What reads of this account said of it, the latest last and one for each
    /// most telling thing, so that what one said stays known when a later one
    /// says less.
    said: Vec<AccountKey>,
}

impl NamedSignIn {
    fn is_of(&self, account: &AccountKey) -> bool {
        self.said.iter().any(|said| said.is_same(account))
    }

    fn take_in(&mut self, account: AccountKey) {
        self.said
            .retain(|said| said.most_telling() != account.most_telling());
        self.said.push(account);
        let excess = self.said.len().saturating_sub(MAX_SIGN_INS_SAID);
        self.said.drain(..excess);
    }
}

impl NamedSignIns {
    /// The mark `agent`'s readings of `account` already go by. A sign-in can
    /// leave out at one read what it said at another, which is not another
    /// account. No two accounts are joined by this: [`AccountKey::is_same`]
    /// compares the first thing both sign-ins say, and an id or a token is one
    /// account's alone.
    fn mark_of(&self, agent: &AgentId, account: &AccountKey) -> Option<u64> {
        let named = self.0.get(agent)?;
        named.is_of(account).then_some(named.mark)
    }

    /// [`Self::mark_of`], with what `account` says kept for the reads to come.
    /// One not known yet is named by its `first` mark.
    fn name(&mut self, agent: &AgentId, account: AccountKey, first: u64) -> u64 {
        match self.0.get_mut(agent) {
            Some(named) if named.is_of(&account) => {
                named.take_in(account);
                named.mark
            }
            _ => {
                let named = NamedSignIn {
                    mark: first,
                    said: vec![account],
                };
                self.0.insert(agent.clone(), named);
                first
            }
        }
    }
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
        let Outcome::Windows(reading) = outcome else {
            return None;
        };
        let told = match sign_in {
            // Another machine's sign-in cannot be looked at from here.
            _ if self.speaks_for_another_machine() => None,
            Some(sign_in) => Some(Told::Name(sign_in.as_ref()?.history_account()?.to_string())),
            None => reading.account.and_then(|account| {
                let mark = account.most_telling()?;
                Some(Told::SignIn { account, mark })
            }),
        };
        let account = told.unwrap_or_else(|| Told::Name(DEFAULT_ACCOUNT.to_string()));
        let source = self
            .sources
            .iter()
            .position(|source| source.agent.as_ref() == agent)?;
        Some(GoodRead { source, account })
    }

    pub(super) fn record_read(&mut self, read: GoodRead, cx: &mut Context<Self>) {
        let Some(source) = self.sources.get(read.source) else {
            return;
        };
        let (agent, windows) = (source.agent.clone(), source.windows.clone());
        let mark = match read.account {
            Told::Name(account) => {
                return self.record_history(&agent, &account, &windows, cx);
            }
            Told::SignIn { account, mark } => cx
                .default_global::<NamedSignIns>()
                .name(&agent, account, mark),
        };
        let Some(numbers) = self.cache.as_ref().map(|cache| cache.file.clone()) else {
            return;
        };
        let now = self.now(cx);
        // The key is read from disk, or made there.
        let account = cx.background_spawn(async move { hashed_mark(mark, &numbers) });
        cx.spawn(async move |this, cx| {
            // Without the key nobody can be told apart, so the read is left out.
            let Some(account) = account.await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.record_history_at(&agent, &account, &windows, now, cx);
            })
            .log_err();
        })
        .detach();
    }

    /// Adds `windows`, just read of `account`, to the history.
    pub(super) fn record_history(
        &mut self,
        agent: &AgentId,
        account: &str,
        windows: &[UsageWindow],
        cx: &mut Context<Self>,
    ) {
        let now = self.now(cx);
        self.record_history_at(agent, account, windows, now, cx);
    }

    /// [`Self::record_history`] for windows that were read at `now`.
    fn record_history_at(
        &mut self,
        agent: &AgentId,
        account: &str,
        windows: &[UsageWindow],
        now: DateTime<Utc>,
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
        let now = now.timestamp();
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

/// The name a sign-in's first mark goes by in the history. Blocking.
fn hashed_mark(mark: u64, numbers: &Path) -> Option<String> {
    usage_sign_in::hashed(&mark.to_string(), numbers)
}

/// The mark of each agent's sign-in at its last good read on this machine.
fn signed_in_now(cx: &App) -> Vec<(AgentId, u64)> {
    let Some(store) = cx.try_global::<GlobalAgentUsageStore>() else {
        return Vec::new();
    };
    let store = store.0.read(cx);
    if store.speaks_for_another_machine() {
        return Vec::new();
    }
    let named = cx.try_global::<NamedSignIns>();
    store
        .sources
        .iter()
        .filter_map(|source| {
            let account = source.account?;
            let mark = named
                .and_then(|named| named.mark_of(&source.agent, &account))
                .or_else(|| account.most_telling())?;
            Some((source.agent.clone(), mark))
        })
        .collect()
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
    let signed_in = signed_in_now(cx);
    let kept = history.read(cx).snapshot(cx);
    cx.background_spawn(async move { named(kept.await, &cache, &signed_in) })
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

/// Whether the agent keeps a list of accounts that Zode can name.
fn has_accounts(agent: &str) -> bool {
    agent == project::CLAUDE_CODE_AGENT_ID || agent == project::CODEX_AGENT_ID
}

/// The accounts of an agent that keeps no list of them, as its series on this
/// machine tell of them.
struct Seen {
    /// The oldest point of any account, and whose it is.
    first: (i64, String),
    /// The newest point of any account, and whose it is.
    last: (i64, String),
}

fn accounts_seen(kept: &BTreeMap<String, Series>) -> HashMap<String, Seen> {
    let mut seen = HashMap::<String, Seen>::new();
    for (name, series) in kept {
        let mut parts = name.split('|');
        let (Some(THIS_MACHINE), Some(agent), Some(account)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if has_accounts(agent) || account == DEFAULT_ACCOUNT {
            continue;
        }
        let (Some(oldest), Some(newest)) = (series.points.first(), series.points.last()) else {
            continue;
        };
        let first = (oldest.0, account.to_string());
        let last = (newest.0, account.to_string());
        match seen.get_mut(agent) {
            Some(seen) => {
                if first < seen.first {
                    seen.first = first;
                }
                if last > seen.last {
                    seen.last = last;
                }
            }
            None => {
                seen.insert(agent.to_string(), Seen { first, last });
            }
        }
    }
    seen
}

/// Draws what was noted under the default account before an agent's accounts
/// were told apart as the start of the series of the one seen first, so that a
/// chart goes on unbroken. `kept` is a copy: the file is left as it is.
fn join_default(kept: &mut BTreeMap<String, Series>, seen: &HashMap<String, Seen>) {
    let joined: Vec<(String, String)> = kept
        .keys()
        .filter_map(|name| {
            let mut parts = name.split('|');
            let (Some(THIS_MACHINE), Some(agent), Some(DEFAULT_ACCOUNT), Some(window)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return None;
            };
            let first = &seen.get(agent)?.first.1;
            let onto = format!("{THIS_MACHINE}|{agent}|{first}|{window}");
            Some((name.clone(), onto))
        })
        .collect();
    for (name, onto) in joined {
        let Some(before) = kept.remove(&name) else {
            continue;
        };
        let series = kept.entry(onto).or_default();
        if series.tag.is_empty() {
            series.tag = before.tag;
        }
        for point in before.points {
            series.add_in_order(point);
        }
    }
}

/// `kept` as it is shown: this machine first, the agents in the menu's order and
/// each agent's accounts in the list's. `signed_in` is what each agent's sign-in
/// said at its last read. Blocking.
fn named(
    mut kept: BTreeMap<String, Series>,
    cache: &UsageCache,
    signed_in: &[(AgentId, u64)],
) -> Vec<ReadingSeries> {
    let seen = accounts_seen(&kept);
    join_default(&mut kept, &seen);
    // Where nothing has been read in this run, the account read last is taken
    // to be the one signed in.
    let in_use: HashMap<&str, String> = seen
        .iter()
        .filter_map(|(agent, seen)| {
            let account = match signed_in.iter().find(|(id, _)| id.as_ref() == agent) {
                Some((_, mark)) => hashed_mark(*mark, &cache.file)?,
                None => seen.last.1.clone(),
            };
            Some((agent.as_str(), account))
        })
        .collect();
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
            // An account is "another sign-in" where it is neither one Zode can
            // name nor, for an agent with no list, the one signed in.
            let (order, label) = match labels.get(&(id, account.to_string())) {
                Some((order, label)) if host == THIS_MACHINE => (*order, Some(label.clone())),
                _ => {
                    let is_another = host == THIS_MACHINE
                        && (has_accounts(id)
                            || in_use.get(id).is_some_and(|in_use| in_use != account));
                    let order = if is_another { usize::MAX } else { 0 };
                    let label = is_another.then(|| i18n::t("Another sign-in").into());
                    (order, label)
                }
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
