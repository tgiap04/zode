//! Moving new sessions to another of the user's accounts when the one in use
//! has run out, for those who asked for it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use agent_toolkit::{
    accounts::{self, Accounts, Provider, Quota},
    usage_limits::UsageLimit,
};
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui::BackgroundExecutor;
use http_client::HttpClient;

use crate::{
    FailureKind, Reading, UsageWindow,
    account_left_spent::LeftSpent,
    account_switch_seen::{Seen, SeenAccounts, claude_is_signed_in},
    claude,
    claude_holds::ClaudeHolds,
    codex,
    codex_auth::{Login, Source},
    codex_guard::CodexGuard,
    inactive_accounts::{
        STAGGER,
        read::{Reader, read_codex},
    },
    usage_cache::UsageCache,
    usage_keychain::KeychainPrompts,
    usage_parts::READS_THIS_MACHINE,
    usage_resets_out::Since,
};

const RETRY_DELAY: Duration = Duration::from_secs(1);

/// The config home of the account new sessions use, or `None` for the CLI's
/// own sign-in. Blocking.
pub(crate) fn selected_home(provider: Provider) -> Result<Option<PathBuf>> {
    selected_home_in(provider, &accounts::file(), &accounts::root())
}

pub(crate) fn selected_home_in(
    provider: Provider,
    file: &Path,
    root: &Path,
) -> Result<Option<PathBuf>> {
    let accounts: Accounts = agent_toolkit::store::load(file)?;
    accounts
        .selected(provider)
        .map(|account| accounts::home(root, account))
        .transpose()
}

/// What a switch is decided on.
#[derive(Clone)]
pub(crate) struct Sources {
    file: PathBuf,
    root: PathBuf,
    /// Asks what is left under the account at a home, or under the CLI's own
    /// sign-in. The third argument says that it is the account in use, the last
    /// is the model whose own window counts too.
    read: Rc<
        dyn Fn(
            Provider,
            Option<PathBuf>,
            bool,
            Option<&'static str>,
        ) -> LocalBoxFuture<'static, Read>,
    >,
    /// What every Claude request of the app is held by.
    holds: ClaudeHolds,
    held: SeenAccounts,
    left_spent: LeftSpent,
    /// Homes the session asking will not go to, which are never put in use for
    /// it.
    refused: Vec<Option<PathBuf>>,
    /// The resets confirmed since this set out, which call the switch off.
    since: Since,
    own_claude_home: PathBuf,
    executor: BackgroundExecutor,
}

impl Sources {
    /// Asks the CLIs' own endpoints, for the accounts saved under `cache`.
    pub(crate) fn reading(
        cache: &UsageCache,
        prompts: KeychainPrompts,
        http_client: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
        holds: ClaudeHolds,
        guard: CodexGuard,
    ) -> Self {
        let own_claude_home = cache.claude_home.clone();
        let own_codex_home = cache.codex_home.clone();
        Self {
            file: cache.accounts_file.clone(),
            root: cache.accounts_root.clone(),
            holds: holds.clone(),
            held: SeenAccounts::new(),
            left_spent: LeftSpent::default(),
            refused: Vec::new(),
            since: Since::default(),
            own_claude_home: own_claude_home.clone(),
            read: Rc::new({
                let executor = executor.clone();
                move |provider, home, in_use, model| {
                    let reader = Reader {
                        http_client: http_client.clone(),
                        executor: executor.clone(),
                        prompts: prompts.clone(),
                        holds: holds.clone(),
                        guard: guard.clone(),
                    };
                    let (own_claude_home, own_codex_home) =
                        (own_claude_home.clone(), own_codex_home.clone());
                    async move {
                        match provider {
                            Provider::Claude => {
                                read_claude(home.as_deref(), &own_claude_home, &reader, model).await
                            }
                            Provider::Codex if in_use => {
                                read_codex_in_use(home.as_deref(), &reader.executor).await
                            }
                            Provider::Codex => {
                                let home = home.unwrap_or(own_codex_home);
                                read_other_codex(&home, &reader).await
                            }
                        }
                    }
                    .boxed_local()
                }
            }),
            executor,
        }
    }

    /// With the numbers already held, which are gone by where an account
    /// cannot be asked.
    pub(crate) fn knowing(mut self, held: SeenAccounts) -> Self {
        self.held = held;
        self
    }

    /// With the accounts earlier switches left as spent.
    pub(crate) fn remembering(mut self, left_spent: LeftSpent) -> Self {
        self.left_spent = left_spent;
        self
    }

    /// Called off by a reset confirmed from `since` on.
    pub(crate) fn not_during(mut self, since: Since) -> Self {
        self.since = since;
        self
    }

    /// For a session that will not go to `refused`.
    fn refusing(mut self, refused: Vec<Option<PathBuf>>) -> Self {
        self.refused = refused;
        self
    }

    /// What the numbers held of `account` still say.
    fn seen(&self, provider: Provider, account: &Option<String>) -> Option<Quota> {
        self.held
            .get(&(provider, account.clone()))
            .and_then(|seen| seen.quota_at(Utc::now()))
    }

    /// What the numbers held of the account in use still say.
    async fn held_of_selected(&self, provider: Provider) -> Result<Option<Quota>> {
        let known = self.load().await?;
        let id = known.selected(provider).map(|account| account.id.clone());
        Ok(self.seen(provider, &id))
    }

    /// Whether nothing is to be sent about a Claude account: the user has the
    /// checks switched off, or a rate limit is being waited out.
    fn claude_is_closed(&self) -> bool {
        self.holds.is_switched_off() || self.holds.others_stopped_until(Utc::now()).is_some()
    }

    async fn claude_is_signed_in(&self, home: Option<PathBuf>) -> bool {
        let home = home.unwrap_or_else(|| self.own_claude_home.clone());
        self.executor
            .spawn(async move { claude_is_signed_in(&home) })
            .await
    }

    async fn selected_home(&self, provider: Provider) -> Result<Option<PathBuf>> {
        let (file, root) = (self.file.clone(), self.root.clone());
        self.executor
            .spawn(async move { selected_home_in(provider, &file, &root) })
            .await
    }

    /// Whether an earlier session left the account in use as spent for `model`,
    /// and `known`, what was just read of it, does not say otherwise.
    async fn is_left_spent(
        &self,
        provider: Provider,
        known: Option<Quota>,
        model: Option<&'static str>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let accounts = self.load().await?;
        let id = accounts
            .selected(provider)
            .map(|account| account.id.clone());
        let seen = known.map(|quota| Seen {
            quota,
            at: now,
            failed: false,
        });
        Ok(self.left_spent.holds(provider, &id, model, now, seen))
    }

    async fn load(&self) -> Result<Accounts> {
        let file = self.file.clone();
        self.executor
            .spawn(async move { agent_toolkit::store::load(&file) })
            .await
    }

    /// Whether the user has Zode switch, and has accounts to switch between.
    /// Asked before anything else, so that turning it on takes effect at the
    /// next read.
    pub(crate) async fn may_switch(&self, provider: Provider) -> Result<bool> {
        let known = self.load().await?;
        Ok(can_switch(&known, provider))
    }
}

/// The fullest window that every model counts against. One with a label is for
/// a single model, and running out of it leaves the others.
pub(crate) fn quota(windows: &[UsageWindow]) -> Option<Quota> {
    quota_for(windows, None)
}

/// [`quota`] for a session that needs `model`, whose own window counts too.
pub(crate) fn quota_for(windows: &[UsageWindow], model: Option<&str>) -> Option<Quota> {
    let counts = |window: &&UsageWindow| match (&window.label, model) {
        (None, _) => true,
        (Some(label), Some(model)) => label.to_ascii_lowercase().contains(model),
        (Some(_), None) => false,
    };
    windows
        .iter()
        .filter(counts)
        .max_by_key(|window| (window.used(), window.resets_at))
        .map(|window| Quota {
            // One that only rounds to all of it is not spent.
            percent: window.percent.min(if window.is_spent() { 100 } else { 99 }),
            resets_at: window.resets_at,
        })
}

/// What was done, for telling the user.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Switched {
    pub(crate) provider: Provider,
    /// The account now in use; `None` is the CLI's own sign-in.
    pub(crate) to: Option<String>,
}

/// An account a stopped session can go on under. It is the one in use now.
#[derive(Debug, PartialEq, Eq)]
pub struct AccountWithRoom {
    /// Its config home; `None` is the CLI's own sign-in.
    pub home: Option<PathBuf>,
}

/// Finds an account for a session that ran out under the one at `spent_home`,
/// and puts it in use when it is not already. `None` when the user has not
/// asked for switching or no account is known to have room. None of `refused`
/// is offered or put in use.
pub(crate) async fn account_with_room(
    provider: Provider,
    spent_home: Option<PathBuf>,
    mut refused: Vec<Option<PathBuf>>,
    limit: UsageLimit,
    held: SeenAccounts,
    prompts: KeychainPrompts,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    now: DateTime<Utc>,
    since: Since,
) -> Result<(Option<AccountWithRoom>, Option<Switched>)> {
    if !READS_THIS_MACHINE {
        return Ok((None, None));
    }
    // Nor is it to go back to the one it ran out under.
    refused.push(spent_home.clone());
    let sources = Sources::reading(
        &UsageCache::of_the_user(),
        prompts,
        http_client,
        executor,
        ClaudeHolds::of_the_app(),
        CodexGuard::of_the_app().for_read(false),
    )
    .knowing(held)
    .remembering(LeftSpent::of_the_app())
    .refusing(refused)
    .not_during(since);
    find_account_with_room(&sources, provider, spent_home, limit, now).await
}

async fn find_account_with_room(
    sources: &Sources,
    provider: Provider,
    spent_home: Option<PathBuf>,
    limit: UsageLimit,
    now: DateTime<Utc>,
) -> Result<(Option<AccountWithRoom>, Option<Switched>)> {
    let (found, switched) = look_for_room(sources, provider, spent_home, limit, now).await?;
    // A reset confirmed while the accounts were asked keeps the session where
    // it is, unless the switch was made first.
    let stays = switched.is_none() && !sources.since.is_clear(provider);
    Ok((found.filter(|_| !stays), switched))
}

async fn look_for_room(
    sources: &Sources,
    provider: Provider,
    spent_home: Option<PathBuf>,
    limit: UsageLimit,
    now: DateTime<Utc>,
) -> Result<(Option<AccountWithRoom>, Option<Switched>)> {
    // Twice, since another session that ran out at the same moment may switch
    // while the accounts are asked here.
    for _ in 0..2 {
        // The session stays for a reset being spent, and is not moved on
        // numbers from before it.
        if !sources.since.is_clear(provider) {
            return Ok((None, None));
        }
        if !sources.may_switch(provider).await? {
            return Ok((None, None));
        }
        let selected = sources.selected_home(provider).await?;
        let windows = (sources.read)(provider, selected.clone(), true, limit.model).await;
        let known = match &windows {
            Read::Quota(quota) => *quota,
            Read::Lapsed | Read::Unavailable => None,
        };
        // One seen spent where another session is in it may be so for the model
        // alone, and then the others may go on there.
        let mut leaving = Leaving::SpentFor(limit.model);
        let current = if selected == spent_home {
            // The CLI was turned away, whatever the numbers say: they can be
            // late, and a limit for one model is not always among them.
            let resets_at = match limit.resets_at.filter(|resets_at| *resets_at > now) {
                Some(resets_at) => Some(resets_at),
                // The windows say nothing of when one model is served again.
                None if limit.model.is_some() => None,
                // A window with room is not what stopped the session, so its
                // reset is not either.
                None => match known
                    .filter(|quota| quota.exhausted(now))
                    .and_then(|quota| quota.resets_at)
                {
                    Some(resets_at) => Some(resets_at),
                    None => sources
                        .held_of_selected(provider)
                        .await?
                        .filter(|quota| quota.exhausted(now))
                        .and_then(|quota| quota.resets_at),
                },
            };
            Quota {
                percent: 100,
                resets_at,
            }
        } else if sources.refused.contains(&selected)
            || sources
                .is_left_spent(provider, known, limit.model, now)
                .await?
        {
            // Another session is in it, and this one would be turned away there
            // as it was before. Why was noted then.
            leaving = Leaving::NothingNew;
            Quota {
                percent: 100,
                resets_at: None,
            }
        } else {
            match known {
                Some(quota) if quota.exhausted(now) => quota,
                Some(_) => return Ok((Some(AccountWithRoom { home: selected }), None)),
                None if matches!(windows, Read::Lapsed) => {
                    return Ok((Some(AccountWithRoom { home: selected }), None));
                }
                // Unreadable, as when another session has just moved here and a
                // rate limit closed the checks: the numbers held decide, else
                // its sign-in.
                None => match sources.held_of_selected(provider).await? {
                    Some(spent) if spent.exhausted(now) => spent,
                    Some(_) => {
                        return Ok((Some(AccountWithRoom { home: selected }), None));
                    }
                    None if provider == Provider::Claude
                        && sources.claude_is_signed_in(selected.clone()).await =>
                    {
                        return Ok((Some(AccountWithRoom { home: selected }), None));
                    }
                    None => return Ok((None, None)),
                },
            }
        };
        let switched = switch_from(
            sources,
            provider,
            selected,
            current,
            leaving,
            limit.model,
            now,
        )
        .await?;
        if let Some(switched) = switched {
            let home = sources.selected_home(provider).await?;
            return Ok((Some(AccountWithRoom { home }), Some(switched)));
        }
    }
    Ok((None, None))
}

#[derive(Clone, Copy)]
enum Read {
    Quota(Option<Quota>),
    /// Its token lapsed while nobody used it; the CLI renews it when it
    /// starts.
    Lapsed,
    Unavailable,
}

/// One request for the usage of the Claude account under `home`, `None` for
/// the CLI's own, whose sign-in is read and never renewed. The one way another
/// account than the one in use is asked about.
pub(crate) async fn ask_claude(
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    home: Option<&Path>,
    own_claude_home: &Path,
    holds: Option<&ClaudeHolds>,
    prompts: &KeychainPrompts,
) -> Result<Reading, claude::Unavailable> {
    claude::fetch(
        http_client,
        executor,
        home,
        own_claude_home,
        holds,
        prompts,
        None,
    )
    .await
}

/// Asks about a Claude account under the holds of every request of the app,
/// which keeps a wait the server named.
async fn read_claude(
    home: Option<&Path>,
    own_claude_home: &Path,
    reader: &Reader,
    model: Option<&str>,
) -> Read {
    let ask = || {
        ask_claude(
            reader.http_client.clone(),
            reader.executor.clone(),
            home,
            own_claude_home,
            Some(&reader.holds),
            &reader.prompts,
        )
    };
    let mut answer = ask().await;
    // Nothing asks about this account again later, so what passes by itself
    // gets one more try. A wait the server named is kept to.
    if let Err(claude::Unavailable::Request(failure)) = &answer
        && matches!(failure.kind, FailureKind::Network | FailureKind::Server)
        && failure.retry_at.is_none()
    {
        reader.executor.timer(RETRY_DELAY).await;
        answer = ask().await;
    }
    match answer {
        Ok(reading) => Read::Quota(quota_for(&reading.windows, model)),
        Err(claude::Unavailable::Unauthorized(_)) => Read::Lapsed,
        Err(_) => Read::Unavailable,
    }
}

/// Codex's own app-server, which may renew the token of the account it is
/// asked about: for the account in use alone.
async fn read_codex_in_use(home: Option<&Path>, executor: &BackgroundExecutor) -> Read {
    match codex::fetch(executor.clone(), home).await {
        Ok(windows) => Read::Quota(quota(&windows)),
        Err(_) => Read::Unavailable,
    }
}

/// Orca's age past a token's expiry at which its sign-in is taken for dead: a
/// refresh token rarely outlives months unused.
const DEAD_AFTER: TimeDelta = TimeDelta::days(90);

async fn codex_is_long_dead(home: &Path, executor: &BackgroundExecutor) -> bool {
    let login = Source::Local(home.to_path_buf()).login(executor).await;
    matches!(
        login,
        Some(Login::ChatGpt(tokens))
            if tokens.expires_at.is_some_and(|at| Utc::now() - at >= DEAD_AFTER)
    )
}

/// Over HTTP alone, which renews nothing of an account nobody is using.
async fn read_other_codex(home: &Path, reader: &Reader) -> Read {
    match read_codex(home, reader.http_client.clone(), reader).await {
        Ok(reading) => Read::Quota(quota(&reading.windows)),
        Err(codex::Unavailable::Answered(failure))
            if failure.kind == FailureKind::DelegatedRefresh =>
        {
            if codex_is_long_dead(home, &reader.executor).await {
                Read::Unavailable
            } else {
                Read::Lapsed
            }
        }
        Err(_) => Read::Unavailable,
    }
}

fn can_switch(known: &Accounts, provider: Provider) -> bool {
    known.auto_switch && known.of(provider).next().is_some()
}

/// Switches `provider` when `current`, the windows just read for the account
/// at `read_from`, are spent and another account has room.
pub(crate) async fn switch_if_spent(
    sources: &Sources,
    provider: Provider,
    read_from: Option<PathBuf>,
    current: Vec<UsageWindow>,
    now: DateTime<Utc>,
) -> Result<Option<Switched>> {
    let Some(current) = quota(&current).filter(|quota| quota.exhausted(now)) else {
        return Ok(None);
    };
    switch_from(
        sources,
        provider,
        read_from,
        current,
        Leaving::SpentFor(None),
        None,
        now,
    )
    .await
}

/// What leaving an account says of it to the other sessions.
enum Leaving {
    /// It ran out: for one model, or for all of them.
    SpentFor(Option<&'static str>),
    NothingNew,
}

async fn switch_from(
    sources: &Sources,
    provider: Provider,
    read_from: Option<PathBuf>,
    current_quota: Quota,
    leaving: Leaving,
    wanted: Option<&'static str>,
    now: DateTime<Utc>,
) -> Result<Option<Switched>> {
    let known = sources.load().await?;
    if !can_switch(&known, provider) {
        return Ok(None);
    }
    let selected_home = known
        .selected(provider)
        .map(|account| accounts::home(&sources.root, account))
        .transpose()?;
    if selected_home != read_from {
        // The user chose another since: these numbers are not about it.
        return Ok(None);
    }
    let selected = known.selected(provider).map(|account| account.id.clone());
    let left = selected.clone();
    let mut quotas = vec![(selected.clone(), Some(current_quota))];
    let others = std::iter::once(None)
        .chain(known.of(provider).map(|account| Some(account.clone())))
        .filter(|account| account.as_ref().map(|account| &account.id) != selected.as_ref());
    for (index, account) in others.enumerate() {
        if !sources.since.is_clear(provider) {
            return Ok(None);
        }
        let home = match &account {
            Some(account) => Some(accounts::home(&sources.root, account)?),
            None => None,
        };
        if sources.refused.contains(&home) {
            continue;
        }
        // Claude limits on bursts, and by the address that asks, so its
        // accounts are spaced and none is asked once it has said no.
        let id = account.map(|account| account.id);
        // Left as spent not long ago: not asked, and not gone back to.
        let seen = sources.held.get(&(provider, id.clone())).copied();
        if sources.left_spent.holds(provider, &id, wanted, now, seen) {
            continue;
        }
        if provider == Provider::Claude {
            if index > 0 && !sources.claude_is_closed() {
                sources.executor.timer(STAGGER.to_std()?).await;
            }
            // Not asked is not signed out: the numbers held rank it instead.
            if sources.claude_is_closed() {
                if sources.claude_is_signed_in(home).await {
                    let seen = sources.seen(provider, &id);
                    quotas.push((id, seen));
                }
                continue;
            }
        }
        // `Some(None)` is an account that is signed in and could not be read.
        let read = match (sources.read)(provider, home.clone(), false, wanted).await {
            Read::Quota(quota) => quota.map(Some),
            // It has just refused its token, so it ranks last whatever room was
            // held of it; its last numbers may still say that it is spent.
            Read::Lapsed => Some(
                sources
                    .seen(provider, &id)
                    .filter(|quota| quota.exhausted(now)),
            ),
            // The rate limit that closed Claude to requests says nothing of
            // this account's room: it ranks as one not asked.
            Read::Unavailable if provider == Provider::Claude && sources.claude_is_closed() => {
                sources
                    .claude_is_signed_in(home)
                    .await
                    .then(|| sources.seen(provider, &id))
            }
            Read::Unavailable => None,
        };
        if let Some(quota) = read {
            quotas.push((id, quota));
        }
    }
    let Some(to) = accounts::account_to_switch_to(selected.as_deref(), &quotas, now) else {
        return Ok(None);
    };
    let to = to.map(str::to_string);
    let file = sources.file.clone();
    let since = sources.since.clone();
    let left_spent = sources.left_spent.clone();
    sources
        .executor
        .spawn(async move {
            // Another Zode's change first, then this one's own, in the order
            // `store::update` takes them.
            let _locked = agent_toolkit::store::lock(&file.with_extension("lock"))?;
            let _exclusive = agent_toolkit::store::exclusive();
            // Read again: the user may have chosen while the others were asked.
            let mut accounts: Accounts = agent_toolkit::store::load(&file)?;
            let chosen = accounts
                .selected(provider)
                .map(|account| account.id.clone());
            // Under the lock a reset looks up the account in use with, so
            // that it sees this move or calls it off.
            if !accounts.auto_switch || chosen != selected || !since.is_clear(provider) {
                return Ok(None);
            }
            accounts.select(provider, to.as_deref())?;
            agent_toolkit::store::save(&file, &accounts)?;
            // With the save, so that nothing that ends the wait for this one
            // can part the two.
            if let Leaving::SpentFor(spent_for) = leaving {
                left_spent.note(provider, left, spent_for, current_quota.resets_at, now);
            }
            anyhow::Ok(Some(Switched {
                provider,
                to: accounts
                    .selected(provider)
                    .map(|account| account.label.clone()),
            }))
        })
        .await
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::WindowKind;

    #[test]
    fn a_spent_window_for_one_model_does_not_spend_the_account() {
        let window = |percent, label: Option<&'static str>| UsageWindow {
            percent,
            resets_at: None,
            label: label.map(Into::into),
            kind: WindowKind::Unknown,
            short_of_full: false,
        };
        let windows = [
            window(40, None),
            window(100, Some("Opus")),
            window(70, None),
        ];
        assert_eq!(quota(&windows).unwrap().percent, 70);
        assert_eq!(quota(&[window(100, Some("Opus"))]), None);
        assert_eq!(quota(&[]), None);

        let for_opus = |windows: &[UsageWindow]| quota_for(windows, Some("opus"));
        assert_eq!(for_opus(&windows).unwrap().percent, 100);
        assert_eq!(quota_for(&windows, Some("sonnet")).unwrap().percent, 70);
        assert_eq!(for_opus(&windows[..1]).unwrap().percent, 40, "none named");
    }

    pub(super) const PROVIDER: Provider = Provider::Claude;

    /// A card that names no reset.
    pub(super) const NO_LIMIT: UsageLimit = UsageLimit {
        resets_at: None,
        model: None,
    };

    pub(super) fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    pub(super) fn used(percent: u8) -> Read {
        Read::Quota(Some(Quota {
            percent,
            resets_at: None,
        }))
    }

    /// Accounts "a" and "b" beside the CLI's own sign-in, in files of their
    /// own.
    pub(super) struct Setup {
        _dir: tempfile::TempDir,
        file: PathBuf,
        root: PathBuf,
        pub(super) ids: [String; 2],
    }

    impl Setup {
        pub(super) fn new(selected: Option<usize>, auto_switch: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut accounts = Accounts {
                auto_switch,
                ..Accounts::default()
            };
            let ids = ["a", "b"].map(|label| accounts.add(PROVIDER, label).id);
            let selected = selected.map(|index| ids[index].as_str());
            accounts.select(PROVIDER, selected).unwrap();
            let file = dir.path().join("accounts.json");
            agent_toolkit::store::save(&file, &accounts).unwrap();
            Self {
                file,
                root: dir.path().to_path_buf(),
                _dir: dir,
                ids,
            }
        }

        pub(super) fn home(&self, index: usize) -> PathBuf {
            self.root.join(&self.ids[index]).join("home")
        }

        pub(super) fn select(file: &Path, id: Option<&str>) {
            agent_toolkit::store::update(file, |accounts: &mut Accounts| {
                accounts.select(PROVIDER, id)
            })
            .unwrap();
        }

        pub(super) fn selected(&self) -> Option<String> {
            let accounts: Accounts = agent_toolkit::store::load(&self.file).unwrap();
            accounts
                .selected(PROVIDER)
                .map(|account| account.label.clone())
        }

        /// What is left under the CLI's own sign-in, "a" and "b". `asked` is
        /// told each home that is asked about.
        pub(super) fn sources(
            &self,
            left: [Read; 3],
            asked: impl Fn(Option<PathBuf>) + 'static,
            cx: &gpui::TestAppContext,
        ) -> Sources {
            let homes = [None, Some(self.home(0)), Some(self.home(1))];
            Sources {
                file: self.file.clone(),
                root: self.root.clone(),
                holds: ClaudeHolds::of_the_app(),
                held: SeenAccounts::new(),
                left_spent: LeftSpent::default(),
                refused: Vec::new(),
                since: Since::default(),
                own_claude_home: self.root.join("own-claude"),
                read: Rc::new(move |_, home, _, _| {
                    let index = homes.iter().position(|known| *known == home).unwrap();
                    asked(home);
                    futures::future::ready(left[index]).boxed_local()
                }),
                executor: cx.background_executor.clone(),
            }
        }
    }

    pub(super) fn switched(to: Option<&str>) -> Option<Switched> {
        Some(Switched {
            provider: PROVIDER,
            to: to.map(str::to_string),
        })
    }

    /// Another session moved to "b" while this one ran out under "a", and "b"
    /// cannot be read just now.
    #[gpui::test]
    async fn an_unreadable_account_in_use_is_taken_if_signed_in(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        for (signed_in, expected) in [(true, Some(1)), (false, None)] {
            let setup = Setup::new(Some(1), true);
            if signed_in {
                std::fs::create_dir_all(setup.home(1)).unwrap();
                std::fs::write(
                    setup.home(1).join(".credentials.json"),
                    r#"{"claudeAiOauth":{"accessToken":"made-up"}}"#,
                )
                .unwrap();
            }
            let sources = setup.sources([used(10), used(10), Read::Unavailable], |_| (), cx);

            let (found, moved) =
                find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
                    .await
                    .unwrap();

            let expected = expected.map(|index| Some(setup.home(index)));
            assert_eq!(found.map(|found| found.home), expected, "{signed_in}");
            assert_eq!(moved, None);
        }
    }

    #[gpui::test]
    async fn a_session_that_ran_out_goes_on_under_the_account_with_most_room(
        cx: &mut gpui::TestAppContext,
    ) {
        let setup = Setup::new(Some(0), true);
        // The CLI was turned away, though the numbers do not say so yet.
        let sources = setup.sources([used(90), used(40), used(20)], |_| (), cx);
        let (found, moved) =
            find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
                .await
                .unwrap();
        assert_eq!(found.unwrap().home, Some(setup.home(1)));
        assert_eq!(moved, switched(Some("b")));
        assert_eq!(setup.selected().as_deref(), Some("b"));

        // Another session that ran out under "a" follows without a switch.
        let (found, moved) =
            find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
                .await
                .unwrap();
        assert_eq!(found.unwrap().home, Some(setup.home(1)));
        assert_eq!(moved, None);
    }

    /// Two Zode processes share the accounts file, and each rewrites all of
    /// it: a switch made between the other's read and its save would be lost.
    #[gpui::test]
    async fn a_switch_waits_for_another_process_s_change(cx: &mut gpui::TestAppContext) {
        use std::{sync::mpsc, time::Duration};

        cx.executor().allow_parking();
        let setup = Setup::new(Some(0), true);
        let other = Rc::new(std::cell::RefCell::new(None));
        let (file, asked_last, started) = (setup.file.clone(), Some(setup.home(1)), other.clone());
        let sources = setup.sources(
            [used(90), used(40), used(20)],
            move |home| {
                // Nothing is read between this account and the switch.
                if home != asked_last || started.borrow().is_some() {
                    return;
                }
                let (locked, is_locked) = mpsc::channel();
                let file = file.clone();
                // What `store::update` does in another process, slowly.
                *started.borrow_mut() = Some(std::thread::spawn(move || {
                    let held = agent_toolkit::store::lock(&file.with_extension("lock")).unwrap();
                    let mut accounts: Accounts = agent_toolkit::store::load(&file).unwrap();
                    locked.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(300));
                    accounts.add(PROVIDER, "c");
                    agent_toolkit::store::save(&file, &accounts).unwrap();
                    drop(held);
                }));
                is_locked.recv().unwrap();
            },
            cx,
        );

        let (_, moved) =
            find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
                .await
                .unwrap();
        let other = other.take().expect("the other account was asked");
        other.join().unwrap();
        assert_eq!(moved, switched(Some("b")));
        assert_eq!(
            setup.selected().as_deref(),
            Some("b"),
            "the other process saved over the switch"
        );
        let accounts: Accounts = agent_toolkit::store::load(&setup.file).unwrap();
        let labels = accounts
            .of(PROVIDER)
            .map(|account| account.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, ["a", "b", "c"], "the switch saved over the account");
    }

    #[gpui::test]
    async fn a_lapsed_sign_in_is_tried_and_an_unreadable_one_is_not(cx: &mut gpui::TestAppContext) {
        let setup = Setup::new(None, true);
        let sources = setup.sources([used(100), Read::Unavailable, Read::Lapsed], |_| (), cx);
        let (found, moved) = find_account_with_room(&sources, PROVIDER, None, NO_LIMIT, now())
            .await
            .unwrap();
        assert_eq!(found.unwrap().home, Some(setup.home(1)));
        assert_eq!(moved, switched(Some("b")));

        let setup = Setup::new(None, true);
        let nowhere = [used(100), Read::Unavailable, used(100)];
        let sources = setup.sources(nowhere, |_| (), cx);
        let nothing = find_account_with_room(&sources, PROVIDER, None, NO_LIMIT, now())
            .await
            .unwrap();
        assert_eq!(nothing, (None, None));
        assert_eq!(setup.selected(), None);

        // In use since, and nobody can tell whether it has room.
        Setup::select(&setup.file, Some(&setup.ids[0]));
        let nothing = find_account_with_room(&sources, PROVIDER, None, NO_LIMIT, now())
            .await
            .unwrap();
        assert_eq!(nothing, (None, None));
    }

    #[gpui::test]
    async fn a_refused_prompt_is_not_raised_again_while_the_file_serves(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let setup = Setup::new(Some(0), true);
        let own_home = setup.root.join("own-claude-home");
        for home in [own_home.clone(), setup.home(0), setup.home(1)] {
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                home.join(".credentials.json"),
                r#"{"claudeAiOauth":{"accessToken":"made-up","subscriptionType":"max"}}"#,
            )
            .unwrap();
        }
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = requests.clone();
        let client = http_client::FakeHttpClient::create(move |_| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                Ok(http_client::Response::builder().status(200).body(
                    r#"{"limits":[{"kind":"session","percent":100,"resets_at":null}]}"#
                        .to_string()
                        .into(),
                )?)
            }
        });
        let (prompts, asked) = KeychainPrompts::stand_in(Some(128));
        let sources = Sources::reading(
            &UsageCache {
                file: setup.root.join("usage.json"),
                accounts_file: setup.file.clone(),
                accounts_root: setup.root.clone(),
                claude_home: own_home,
                codex_home: setup.root.join("own-codex-home"),
            },
            prompts.clone(),
            client,
            cx.executor(),
            ClaudeHolds::of_the_app(),
            CodexGuard::of_the_app(),
        );
        let look = async || {
            find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
                .await
                .unwrap();
        };
        // How often each item was asked for.
        let times = || {
            let mut times = std::collections::BTreeMap::new();
            for service in asked.lock().unwrap().iter() {
                *times.entry(service.clone()).or_insert(0) += 1;
            }
            times.into_values().collect::<Vec<_>>()
        };

        look().await;
        look().await;
        let asked_once = times();
        assert!(requests.load(std::sync::atomic::Ordering::SeqCst) > 0);
        assert!(asked_once.len() >= 2);
        assert!(
            asked_once.iter().all(|times| *times == 1),
            "a prompt was raised again: {asked_once:?}"
        );

        prompts.clear();
        look().await;
        assert!(times().iter().all(|times| *times == 2), "a person asked");
    }

    /// M2: nothing asks about this account again later, so what passes by
    /// itself gets one more try here. A rate limit and a refusal do not.
    #[gpui::test]
    async fn another_account_is_asked_twice_through_a_passing_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let setup = Setup::new(None, true);
        let home = setup.home(0);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"made-up","subscriptionType":"max"}}"#,
        )
        .unwrap();
        let executor = cx.executor();
        // `0` is a request that never arrives.
        let asked = async |first: u16, retry_after: Option<&'static str>| {
            let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = requests.clone();
            let client: Arc<dyn HttpClient> = http_client::FakeHttpClient::create(move |_| {
                let nth = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let status = if nth == 0 { first } else { 200 };
                async move {
                    anyhow::ensure!(status != 0, "the connection was reset");
                    let mut response = http_client::Response::builder().status(status);
                    if let Some(wait) = retry_after {
                        response = response.header("retry-after", wait);
                    }
                    let body = r#"{"limits":[{"kind":"session","percent":20,"resets_at":null}]}"#;
                    Ok(response.body(body.to_string().into())?)
                }
            });
            let (prompts, _) = KeychainPrompts::stand_in(Some(128));
            let reader = Reader {
                http_client: client,
                executor: executor.clone(),
                prompts,
                holds: ClaudeHolds::of_the_app(),
                guard: CodexGuard::of_the_app(),
            };
            let found = read_claude(
                Some(&home),
                &setup.root.join("own-claude-home"),
                &reader,
                None,
            )
            .await;
            (
                matches!(found, Read::Quota(Some(_))),
                requests.load(std::sync::atomic::Ordering::SeqCst),
            )
        };

        assert_eq!(asked(503, None).await, (true, 2), "a server error");
        assert_eq!(asked(0, None).await, (true, 2), "a network failure");
        assert_eq!(asked(503, Some("60")).await, (false, 1), "told to wait");
        assert_eq!(asked(429, None).await, (false, 1), "rate limited");
        assert_eq!(asked(401, None).await, (false, 1), "refused");
        assert_eq!(asked(403, None).await, (false, 1), "forbidden");
    }

    #[gpui::test]
    async fn nothing_is_asked_or_changed_unless_switching_is_on(cx: &mut gpui::TestAppContext) {
        let setup = Setup::new(Some(0), false);
        let asked = |_| panic!("asked about an account");
        let sources = setup.sources([used(0), used(100), used(0)], asked, cx);
        let nothing =
            find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
                .await
                .unwrap();
        assert_eq!(nothing, (None, None));
        let spent = Quota {
            percent: 100,
            resets_at: None,
        };
        let moved = switch_from(
            &sources,
            PROVIDER,
            Some(setup.home(0)),
            spent,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
        .unwrap();
        assert_eq!(moved, None);
        assert_eq!(setup.selected().as_deref(), Some("a"));
    }

    #[gpui::test]
    async fn what_the_user_chooses_meanwhile_stands(cx: &mut gpui::TestAppContext) {
        let spent = Quota {
            percent: 100,
            resets_at: None,
        };
        let setup = Setup::new(Some(0), true);
        // While the others are asked, the user goes back to their own sign-in.
        let choose = {
            let file = setup.file.clone();
            move |_| Setup::select(&file, None)
        };
        let sources = setup.sources([used(50), used(100), used(0)], choose, cx);
        let moved = switch_from(
            &sources,
            PROVIDER,
            Some(setup.home(0)),
            spent,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
        .unwrap();
        assert_eq!((moved, setup.selected()), (None, None));

        // Chosen before: the numbers are about an account no longer in use.
        let moved = switch_from(
            &sources,
            PROVIDER,
            Some(setup.home(0)),
            spent,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
        .unwrap();
        assert_eq!((moved, setup.selected()), (None, None));
    }
}

#[cfg(test)]
#[path = "account_switch_reads_tests.rs"]
mod reads_tests;

#[cfg(test)]
#[path = "account_switch_holds_tests.rs"]
mod holds_tests;
