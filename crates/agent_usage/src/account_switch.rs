//! Moving new sessions to another of the user's accounts when the one in use
//! has run out, for those who asked for it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use agent_toolkit::accounts::{self, Accounts, Provider, Quota};
use anyhow::Result;
use chrono::{DateTime, Utc};
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui::BackgroundExecutor;
use http_client::HttpClient;

use crate::{UsageWindow, claude, codex, usage_keychain::KeychainPrompts};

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
struct Sources {
    file: PathBuf,
    root: PathBuf,
    /// Asks what is left under the account at a home, or under the CLI's own
    /// sign-in.
    read: Rc<dyn Fn(Provider, Option<PathBuf>) -> LocalBoxFuture<'static, Read>>,
    executor: BackgroundExecutor,
}

impl Sources {
    fn of_the_user(
        prompts: KeychainPrompts,
        http_client: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
    ) -> Self {
        Self::reading(
            accounts::file(),
            accounts::root(),
            Provider::Claude.default_home(),
            prompts,
            http_client,
            executor,
        )
    }

    /// Asks the CLIs' own endpoints, for the accounts listed in `file`.
    fn reading(
        file: PathBuf,
        root: PathBuf,
        own_claude_home: PathBuf,
        prompts: KeychainPrompts,
        http_client: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
    ) -> Self {
        Self {
            file,
            root,
            read: Rc::new({
                let executor = executor.clone();
                move |provider, home| {
                    let (http_client, executor) = (http_client.clone(), executor.clone());
                    let (own_claude_home, prompts) = (own_claude_home.clone(), prompts.clone());
                    async move {
                        read(
                            provider,
                            home.as_deref(),
                            &own_claude_home,
                            &prompts,
                            &http_client,
                            &executor,
                        )
                        .await
                    }
                    .boxed_local()
                }
            }),
            executor,
        }
    }

    async fn selected_home(&self, provider: Provider) -> Result<Option<PathBuf>> {
        let (file, root) = (self.file.clone(), self.root.clone());
        self.executor
            .spawn(async move { selected_home_in(provider, &file, &root) })
            .await
    }

    async fn load(&self) -> Result<Accounts> {
        let file = self.file.clone();
        self.executor
            .spawn(async move { agent_toolkit::store::load(&file) })
            .await
    }

    async fn may_switch(&self, provider: Provider) -> Result<bool> {
        let known = self.load().await?;
        Ok(can_switch(&known, provider))
    }
}

/// The fullest window that every model counts against. One with a label is for
/// a single model, and running out of it leaves the others.
pub(crate) fn quota(windows: &[UsageWindow]) -> Option<Quota> {
    windows
        .iter()
        .filter(|window| window.label.is_none())
        .max_by_key(|window| (window.percent, window.resets_at))
        .map(|window| Quota {
            percent: window.percent,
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
/// asked for switching or no account is known to have room.
pub(crate) async fn account_with_room(
    provider: Provider,
    spent_home: Option<PathBuf>,
    prompts: KeychainPrompts,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    now: DateTime<Utc>,
) -> Result<(Option<AccountWithRoom>, Option<Switched>)> {
    let sources = Sources::of_the_user(prompts, http_client, executor);
    find_account_with_room(&sources, provider, spent_home, now).await
}

async fn find_account_with_room(
    sources: &Sources,
    provider: Provider,
    spent_home: Option<PathBuf>,
    now: DateTime<Utc>,
) -> Result<(Option<AccountWithRoom>, Option<Switched>)> {
    // Twice, since another session that ran out at the same moment may switch
    // while the accounts are asked here.
    for _ in 0..2 {
        if !sources.may_switch(provider).await? {
            return Ok((None, None));
        }
        let selected = sources.selected_home(provider).await?;
        let windows = (sources.read)(provider, selected.clone()).await;
        let known = match &windows {
            Read::Quota(quota) => *quota,
            Read::Lapsed | Read::Unavailable => None,
        };
        let current = if selected == spent_home {
            // The CLI was turned away, whatever the numbers say: they can be
            // late, and a limit for one model is not among them.
            Quota {
                percent: 100,
                resets_at: known
                    .and_then(|quota| quota.resets_at)
                    .filter(|resets_at| *resets_at > now),
            }
        } else {
            match known {
                Some(quota) if quota.exhausted(now) => quota,
                Some(_) => return Ok((Some(AccountWithRoom { home: selected }), None)),
                None if matches!(windows, Read::Lapsed) => {
                    return Ok((Some(AccountWithRoom { home: selected }), None));
                }
                None => return Ok((None, None)),
            }
        };
        let switched = switch_from(sources, provider, selected, current, now).await?;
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

async fn read(
    provider: Provider,
    home: Option<&Path>,
    own_claude_home: &Path,
    prompts: &KeychainPrompts,
    http_client: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
) -> Read {
    match provider {
        Provider::Claude => {
            let answer = claude::fetch(
                http_client.clone(),
                executor.clone(),
                home,
                own_claude_home,
                None,
                prompts,
            );
            match answer.await {
                Ok(windows) => Read::Quota(quota(&windows)),
                Err(claude::Unavailable::Unauthorized(_)) => Read::Lapsed,
                Err(_) => Read::Unavailable,
            }
        }
        Provider::Codex => match codex::fetch(executor.clone(), home).await {
            Ok(windows) => Read::Quota(quota(&windows)),
            Err(_) => Read::Unavailable,
        },
    }
}

fn can_switch(known: &Accounts, provider: Provider) -> bool {
    known.auto_switch && known.of(provider).next().is_some()
}

/// Whether the user has Zode switch, and to what. Asked before anything else,
/// so that turning it on takes effect at the next read.
pub(crate) async fn may_switch(provider: Provider, executor: &BackgroundExecutor) -> Result<bool> {
    let known: Accounts = executor
        .spawn(async { agent_toolkit::store::load(&accounts::file()) })
        .await?;
    Ok(can_switch(&known, provider))
}

/// Switches `provider` when `current`, the windows just read for the account
/// at `read_from`, are spent and another account has room.
pub(crate) async fn switch_if_spent(
    provider: Provider,
    read_from: Option<PathBuf>,
    current: Vec<UsageWindow>,
    prompts: KeychainPrompts,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    now: DateTime<Utc>,
) -> Result<Option<Switched>> {
    let Some(current) = quota(&current).filter(|quota| quota.exhausted(now)) else {
        return Ok(None);
    };
    let sources = Sources::of_the_user(prompts, http_client, executor);
    switch_from(&sources, provider, read_from, current, now).await
}

async fn switch_from(
    sources: &Sources,
    provider: Provider,
    read_from: Option<PathBuf>,
    current_quota: Quota,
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
    let mut quotas = vec![(selected.clone(), Some(current_quota))];
    let others = std::iter::once(None)
        .chain(known.of(provider).map(|account| Some(account.clone())))
        .filter(|account| account.as_ref().map(|account| &account.id) != selected.as_ref());
    for account in others {
        let home = match &account {
            Some(account) => Some(accounts::home(&sources.root, account)?),
            None => None,
        };
        // `Some(None)` is an account that is signed in and could not be read.
        let read = match (sources.read)(provider, home).await {
            Read::Quota(quota) => quota.map(Some),
            Read::Lapsed => Some(None),
            Read::Unavailable => None,
        };
        if let Some(quota) = read {
            quotas.push((account.map(|account| account.id), quota));
        }
    }
    let Some(to) = accounts::account_to_switch_to(selected.as_deref(), &quotas, now) else {
        return Ok(None);
    };
    let to = to.map(str::to_string);
    let file = sources.file.clone();
    sources
        .executor
        .spawn(async move {
            let _exclusive = agent_toolkit::store::exclusive();
            // Read again: the user may have chosen while the others were asked.
            let mut accounts: Accounts = agent_toolkit::store::load(&file)?;
            let chosen = accounts
                .selected(provider)
                .map(|account| account.id.clone());
            if !accounts.auto_switch || chosen != selected {
                return Ok(None);
            }
            accounts.select(provider, to.as_deref())?;
            agent_toolkit::store::save(&file, &accounts)?;
            Ok(Some(Switched {
                provider,
                to: accounts
                    .selected(provider)
                    .map(|account| account.label.clone()),
            }))
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WindowKind;

    #[test]
    fn a_spent_window_for_one_model_does_not_spend_the_account() {
        let window = |percent, label: Option<&'static str>| UsageWindow {
            percent,
            resets_at: None,
            label: label.map(Into::into),
            kind: WindowKind::Unknown,
        };
        let windows = [
            window(40, None),
            window(100, Some("Opus")),
            window(70, None),
        ];
        assert_eq!(quota(&windows).unwrap().percent, 70);
        assert_eq!(quota(&[window(100, Some("Opus"))]), None);
        assert_eq!(quota(&[]), None);
    }

    const PROVIDER: Provider = Provider::Claude;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    fn used(percent: u8) -> Read {
        Read::Quota(Some(Quota {
            percent,
            resets_at: None,
        }))
    }

    /// Accounts "a" and "b" beside the CLI's own sign-in, in files of their
    /// own.
    struct Setup {
        _dir: tempfile::TempDir,
        file: PathBuf,
        root: PathBuf,
        ids: [String; 2],
    }

    impl Setup {
        fn new(selected: Option<usize>, auto_switch: bool) -> Self {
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

        fn home(&self, index: usize) -> PathBuf {
            self.root.join(&self.ids[index]).join("home")
        }

        fn select(file: &Path, id: Option<&str>) {
            agent_toolkit::store::update(file, |accounts: &mut Accounts| {
                accounts.select(PROVIDER, id)
            })
            .unwrap();
        }

        fn selected(&self) -> Option<String> {
            let accounts: Accounts = agent_toolkit::store::load(&self.file).unwrap();
            accounts
                .selected(PROVIDER)
                .map(|account| account.label.clone())
        }

        /// What is left under the CLI's own sign-in, "a" and "b". `asked` is
        /// told each home that is asked about.
        fn sources(
            &self,
            left: [Read; 3],
            asked: impl Fn(Option<PathBuf>) + 'static,
            cx: &gpui::TestAppContext,
        ) -> Sources {
            let homes = [None, Some(self.home(0)), Some(self.home(1))];
            Sources {
                file: self.file.clone(),
                root: self.root.clone(),
                read: Rc::new(move |_, home| {
                    let index = homes.iter().position(|known| *known == home).unwrap();
                    asked(home);
                    futures::future::ready(left[index]).boxed_local()
                }),
                executor: cx.background_executor.clone(),
            }
        }
    }

    fn switched(to: Option<&str>) -> Option<Switched> {
        Some(Switched {
            provider: PROVIDER,
            to: to.map(str::to_string),
        })
    }

    #[gpui::test]
    async fn a_session_that_ran_out_goes_on_under_the_account_with_most_room(
        cx: &mut gpui::TestAppContext,
    ) {
        let setup = Setup::new(Some(0), true);
        // The CLI was turned away, though the numbers do not say so yet.
        let sources = setup.sources([used(90), used(40), used(20)], |_| (), cx);
        let (found, moved) = find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), now())
            .await
            .unwrap();
        assert_eq!(found.unwrap().home, Some(setup.home(1)));
        assert_eq!(moved, switched(Some("b")));
        assert_eq!(setup.selected().as_deref(), Some("b"));

        // Another session that ran out under "a" follows without a switch.
        let (found, moved) = find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), now())
            .await
            .unwrap();
        assert_eq!(found.unwrap().home, Some(setup.home(1)));
        assert_eq!(moved, None);
    }

    #[gpui::test]
    async fn a_lapsed_sign_in_is_tried_and_an_unreadable_one_is_not(cx: &mut gpui::TestAppContext) {
        let setup = Setup::new(None, true);
        let sources = setup.sources([used(100), Read::Unavailable, Read::Lapsed], |_| (), cx);
        let (found, moved) = find_account_with_room(&sources, PROVIDER, None, now())
            .await
            .unwrap();
        assert_eq!(found.unwrap().home, Some(setup.home(1)));
        assert_eq!(moved, switched(Some("b")));

        let setup = Setup::new(None, true);
        let nowhere = [used(100), Read::Unavailable, used(100)];
        let sources = setup.sources(nowhere, |_| (), cx);
        let nothing = find_account_with_room(&sources, PROVIDER, None, now())
            .await
            .unwrap();
        assert_eq!(nothing, (None, None));
        assert_eq!(setup.selected(), None);

        // In use since, and nobody can tell whether it has room.
        Setup::select(&setup.file, Some(&setup.ids[0]));
        let nothing = find_account_with_room(&sources, PROVIDER, None, now())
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
            setup.file.clone(),
            setup.root.clone(),
            own_home,
            prompts.clone(),
            client,
            cx.executor(),
        );
        let look = async || {
            find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), now())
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

    #[gpui::test]
    async fn nothing_is_asked_or_changed_unless_switching_is_on(cx: &mut gpui::TestAppContext) {
        let setup = Setup::new(Some(0), false);
        let asked = |_| panic!("asked about an account");
        let sources = setup.sources([used(0), used(100), used(0)], asked, cx);
        let nothing = find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), now())
            .await
            .unwrap();
        assert_eq!(nothing, (None, None));
        let spent = Quota {
            percent: 100,
            resets_at: None,
        };
        let moved = switch_from(&sources, PROVIDER, Some(setup.home(0)), spent, now())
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
        let moved = switch_from(&sources, PROVIDER, Some(setup.home(0)), spent, now())
            .await
            .unwrap();
        assert_eq!((moved, setup.selected()), (None, None));

        // Chosen before: the numbers are about an account no longer in use.
        let moved = switch_from(&sources, PROVIDER, Some(setup.home(0)), spent, now())
            .await
            .unwrap();
        assert_eq!((moved, setup.selected()), (None, None));
    }
}
