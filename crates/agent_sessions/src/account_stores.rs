//! The history of an agent of which the user keeps several accounts, for the
//! CLIs whose sessions are in the home of the account they ran under.
//!
//! [`WithAccounts`] reads the CLI's own store and that of each account as one
//! list, and has what is asked about a session answered by the store that holds
//! it. Which accounts there are is not known here: the app says so through
//! [`set_account_stores`], and one that never does, as the remote server, gets
//! the CLI's own store alone.

use crate::{
    AgentCommand, AgentKind, Availability, Deletion, Fork, KimiProvider, OpenCodeProvider,
    SessionCounts, SessionProvider, SessionSummary, SubagentSummary, TranscriptHit,
    TranscriptProgress, TranscriptSearch, Utterance,
};
use anyhow::Result;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, SystemTime},
};

/// One account's store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountStore {
    pub agent: AgentKind,
    pub label: String,
    /// The account's home, which is what a launch is given to run under it.
    pub home: PathBuf,
    /// The folder in it that the CLI keeps its sessions in.
    pub store: PathBuf,
}

/// Where a session is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionHolder {
    /// In the store of the CLI's own sign-in.
    Own,
    Account(AccountStore),
}

type Source = Box<dyn Fn() -> Result<Vec<AccountStore>> + Send + Sync>;

/// The accounts' stores as last read, and which holds which session.
#[derive(Default)]
pub(crate) struct AccountStores {
    source: OnceLock<Source>,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    was_read: bool,
    stores: Vec<OpenStore>,
    /// The account's home, or `None` for the CLI's own store. Each listing
    /// replaces those of its agent, so this never outgrows the history.
    holders: HashMap<AgentKind, HashMap<Arc<str>, Option<PathBuf>>>,
}

#[derive(Clone)]
struct OpenStore {
    account: AccountStore,
    provider: Arc<dyn SessionProvider>,
}

static ACCOUNT_STORES: LazyLock<Arc<AccountStores>> = LazyLock::new(Arc::default);

/// Says where the accounts' stores are. `source` is asked again before every
/// listing and lookup, on whatever thread that is on. Only the first call
/// counts.
pub fn set_account_stores(source: impl Fn() -> Result<Vec<AccountStore>> + Send + Sync + 'static) {
    if ACCOUNT_STORES.source.set(Box::new(source)).is_err() {
        log::debug!("the accounts' stores were already named");
    }
}

/// Which account the session `id` ran under, looked up now; `None` when no
/// store has it. Blocking.
pub fn find_session_holder(agent: AgentKind, id: &str) -> Result<Option<SessionHolder>> {
    crate::provider_for(agent).find(id)?;
    Ok(ACCOUNT_STORES.holder(agent, id))
}

/// Which account the session `id` ran under, as of the last listing. `None`
/// when `agent` has no accounts, so that there is nothing to tell apart. Reads
/// nothing, so a row can ask while it is drawn.
pub fn session_holder(agent: AgentKind, id: &str) -> Option<SessionHolder> {
    let has_accounts = ACCOUNT_STORES
        .known()
        .stores
        .iter()
        .any(|store| store.account.agent == agent);
    has_accounts
        .then(|| ACCOUNT_STORES.holder(agent, id))
        .flatten()
}

/// `own`, which reads the CLI's own store at `own_store`, with the sessions of
/// every account the app named.
pub(crate) fn with_accounts(
    own: impl SessionProvider + 'static,
    own_store: PathBuf,
) -> Arc<dyn SessionProvider> {
    Arc::new(WithAccounts {
        own: Arc::new(own),
        own_store,
        accounts: ACCOUNT_STORES.clone(),
    })
}

fn open(account: &AccountStore) -> Option<Arc<dyn SessionProvider>> {
    match account.agent {
        AgentKind::OpenCode => Some(Arc::new(OpenCodeProvider::of_account(
            account.store.clone(),
        ))),
        AgentKind::Kimi => Some(Arc::new(KimiProvider::new(account.store.clone()))),
        _ => None,
    }
}

/// Whether the CLI has kept a session there yet. An account that was only
/// signed in to has no store, which is nothing to report.
fn was_used(agent: AgentKind, store: &Path) -> bool {
    match agent {
        AgentKind::OpenCode => store.join("opencode.db").is_file(),
        _ => store.join("sessions").is_dir(),
    }
}

impl AccountStores {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks which accounts there are now. When that cannot be told the ones
    /// known stay: taking them for removed would tell a tab that its session is
    /// gone.
    fn read_again(&self) {
        let Some(source) = self.source.get() else {
            return;
        };
        // Also when it fails: rows being drawn must not ask over and over.
        self.known().was_read = true;
        let accounts = match source() {
            Ok(accounts) => accounts,
            Err(error) => {
                log::warn!("the agents' accounts could not be read: {error:#}");
                return;
            }
        };
        let mut known = self.known();
        let mut stores = Vec::with_capacity(accounts.len());
        for account in accounts {
            // Kept as it is when unchanged: it knows the shape of its store.
            let same = known.stores.iter().find(|store| store.account == account);
            let provider = match same {
                Some(store) => Some(store.provider.clone()),
                None => open(&account),
            };
            if let Some(provider) = provider {
                stores.push(OpenStore { account, provider });
            }
        }
        known.stores = stores;
    }

    /// The stores of the accounts of `agent`, as last read.
    fn of(&self, agent: AgentKind) -> Vec<OpenStore> {
        if !self.known().was_read {
            self.read_again();
        }
        self.known()
            .stores
            .iter()
            .filter(|store| store.account.agent == agent)
            .cloned()
            .collect()
    }

    /// Where the session `id` was last seen. `None` for one that was in no
    /// store, or in that of an account that is gone.
    fn holder(&self, agent: AgentKind, id: &str) -> Option<SessionHolder> {
        let known = self.known();
        match known.holders.get(&agent)?.get(id)? {
            None => Some(SessionHolder::Own),
            Some(home) => known
                .stores
                .iter()
                .find(|store| store.account.agent == agent && store.account.home == *home)
                .map(|store| SessionHolder::Account(store.account.clone())),
        }
    }

    fn note_holder(&self, agent: AgentKind, id: &str, home: Option<PathBuf>) {
        self.known()
            .holders
            .entry(agent)
            .or_default()
            .insert(Arc::from(id), home);
    }

    fn forget_holder(&self, agent: AgentKind, id: &str) {
        if let Some(holders) = self.known().holders.get_mut(&agent) {
            holders.remove(id);
        }
    }
}

struct WithAccounts {
    own: Arc<dyn SessionProvider>,
    own_store: PathBuf,
    accounts: Arc<AccountStores>,
}

impl WithAccounts {
    /// The session `id` and the store it is in, the CLI's own looked in first.
    /// A store that fails is passed over, and its error given only when no
    /// other has the session.
    fn look_up(&self, id: &str) -> Result<Option<(Arc<dyn SessionProvider>, SessionSummary)>> {
        let agent = self.agent();
        let mut failed = None;
        let own = [(None, self.own.clone())];
        let accounts = self.accounts.of(agent);
        let accounts = accounts
            .into_iter()
            .map(|store| (Some(store.account.home), store.provider));
        for (home, provider) in own.into_iter().chain(accounts) {
            match provider.find(id) {
                Ok(Some(session)) => {
                    self.accounts.note_holder(agent, id, home);
                    return Ok(Some((provider, session)));
                }
                Ok(None) => {}
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        self.accounts.forget_holder(agent, id);
        failed.map_or(Ok(None), Err)
    }

    /// The store that answers for the session `id`. The CLI's own for one that
    /// is in none, which then says so itself.
    fn holding(&self, id: &str) -> Arc<dyn SessionProvider> {
        let agent = self.agent();
        let accounts = self.accounts.of(agent);
        if accounts.is_empty() {
            return self.own.clone();
        }
        match self.accounts.holder(agent, id) {
            Some(SessionHolder::Own) => self.own.clone(),
            Some(SessionHolder::Account(held_by)) => accounts
                .into_iter()
                .find(|store| store.account == held_by)
                .map_or_else(|| self.own.clone(), |store| store.provider),
            None => match self.look_up(id) {
                Ok(Some((provider, _))) => provider,
                Ok(None) => self.own.clone(),
                Err(error) => {
                    log::warn!("looking for a {} session: {error:#}", agent.label());
                    self.own.clone()
                }
            },
        }
    }
}

impl SessionProvider for WithAccounts {
    fn agent(&self) -> AgentKind {
        self.own.agent()
    }

    fn availability(&self) -> Availability {
        let agent = self.agent();
        let accounts: Vec<OpenStore> = self
            .accounts
            .of(agent)
            .into_iter()
            .filter(|store| was_used(agent, &store.account.store))
            .collect();
        for store in &accounts {
            if let Availability::Unavailable(reason) = store.provider.availability() {
                return Availability::Unavailable(format!("{}: {reason}", store.account.label));
            }
        }
        match self.own.availability() {
            // Only ever used under an account, which is no fault to report.
            Availability::Unavailable(_)
                if !accounts.is_empty() && !was_used(agent, &self.own_store) =>
            {
                Availability::Ready
            }
            own => own,
        }
    }

    fn list(&self) -> Result<Vec<SessionSummary>> {
        self.accounts.read_again();
        let agent = self.agent();
        let accounts = self.accounts.of(agent);
        if accounts.is_empty() {
            return self.own.list();
        }
        let mut sessions = Vec::new();
        let mut holders: HashMap<Arc<str>, Option<PathBuf>> = HashMap::new();
        let own = [(None, self.own.clone())];
        let accounts = accounts
            .into_iter()
            .map(|store| (Some(store.account.home), store.provider));
        for (home, provider) in own.into_iter().chain(accounts) {
            match provider.list() {
                Ok(found) => {
                    for session in found {
                        // One id in two homes is a copy of a home. The first is
                        // the one a lookup finds as well.
                        if !holders.contains_key(&session.id) {
                            holders.insert(session.id.clone(), home.clone());
                            sessions.push(session);
                        }
                    }
                }
                Err(error) => log::warn!(
                    "listing the {} sessions of one account failed: {error:#}",
                    agent.label()
                ),
            }
        }
        self.accounts.known().holders.insert(agent, holders);
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        Ok(sessions)
    }

    fn find(&self, id: &str) -> Result<Option<SessionSummary>> {
        self.accounts.read_again();
        Ok(self.look_up(id)?.map(|(_, session)| session))
    }

    fn new_session_command(&self, id: &str, cwd: &Path) -> Option<AgentCommand> {
        self.own.new_session_command(id, cwd)
    }

    fn counts(&self, session: &SessionSummary) -> Result<SessionCounts> {
        self.holding(&session.id).counts(session)
    }

    fn subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        self.holding(&session.id).subagents(session)
    }

    fn all_subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        self.holding(&session.id).all_subagents(session)
    }

    fn work_is_settled(
        &self,
        id: &str,
        first_turn: SystemTime,
        latest_turn: SystemTime,
    ) -> Result<bool> {
        self.holding(id)
            .work_is_settled(id, first_turn, latest_turn)
    }

    fn recent(&self, session: &SessionSummary) -> Result<Vec<Utterance>> {
        self.holding(&session.id).recent(session)
    }

    fn subagent_transcript(
        &self,
        session: &SessionSummary,
        subagent: &str,
    ) -> Result<Option<Vec<Utterance>>> {
        self.holding(&session.id)
            .subagent_transcript(session, subagent)
    }

    fn search_transcript(
        &self,
        session: &SessionSummary,
        search: &TranscriptSearch,
    ) -> Result<Option<TranscriptHit>> {
        self.holding(&session.id).search_transcript(session, search)
    }

    fn transcript_progress(
        &self,
        session: &SessionSummary,
        from: u64,
    ) -> Result<TranscriptProgress> {
        self.holding(&session.id).transcript_progress(session, from)
    }

    fn transcript_progress_within(
        &self,
        session: &SessionSummary,
        from: u64,
        max_bytes: u64,
    ) -> Result<TranscriptProgress> {
        self.holding(&session.id)
            .transcript_progress_within(session, from, max_bytes)
    }

    fn successor(
        &self,
        session: &SessionSummary,
        since: SystemTime,
        claimed: &[Arc<str>],
    ) -> Result<Option<SessionSummary>> {
        self.holding(&session.id).successor(session, since, claimed)
    }

    fn background_quiet_for(&self, session: &SessionSummary) -> Result<Option<Duration>> {
        self.holding(&session.id).background_quiet_for(session)
    }

    fn reports_turns(&self) -> bool {
        self.own.reports_turns()
    }

    /// Asked for every row drawn, so it looks no session up. The same command
    /// line resumes in every account, and what a store's shape says of the CLI,
    /// which is one for all of them, holds for each.
    fn resume_command(&self, session: &SessionSummary, fork: Fork) -> Option<AgentCommand> {
        for store in self.accounts.of(self.agent()) {
            store.provider.resume_command(session, fork)?;
        }
        self.own.resume_command(session, fork)
    }

    fn deletion(&self, session: &SessionSummary) -> Deletion {
        self.holding(&session.id).deletion(session)
    }

    fn offers_delete(&self) -> bool {
        self.own.offers_delete()
    }

    fn remove_from_store(&self, id: &str) -> Result<()> {
        self.holding(id).remove_from_store(id)
    }

    fn spans_several_folders(&self, session: &SessionSummary) -> bool {
        self.holding(&session.id).spans_several_folders(session)
    }
}

#[cfg(test)]
#[path = "account_stores_tests.rs"]
mod tests;
