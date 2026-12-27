//! One read of every agent's quota, handed out an agent at a time so that each
//! is drawn as soon as it answers.

use i18n::mark;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use agent_toolkit::accounts::Provider;
use futures::{FutureExt as _, Stream, StreamExt as _, stream::FuturesUnordered};
use gpui::{BackgroundExecutor, SharedString, Task};
use util::command::CommandHost;

use crate::{
    Failure, FailureKind, Outcome, Reading, UNAVAILABLE_FOR_CONNECTION, claude,
    claude_holds::ClaudeHolds,
    codex,
    codex_auth::{PRESENCE_TIMEOUT, Source},
    codex_backend::Backend,
    codex_guard::CodexGuard,
    codex_host::HostHome,
    credential_fingerprint::CredentialWatch,
    usage_agents::{Reach, Reader},
    usage_cache::UsageCache,
    usage_keychain::KeychainPrompts,
    usage_machine::Handed,
    usage_sign_in::SignIn,
    usage_store::{AgentUsageStore, FetchTarget, LocalAgent},
};

/// One agent's answer.
pub(crate) enum Part {
    Claude {
        outcome: Outcome,
        /// The raw answer, when one was asked for, to set the pace from.
        answer: Option<Result<Reading, claude::Unavailable>>,
        /// Whose numbers these are: the config home that was read, or `None`
        /// where none was.
        home: Option<Option<PathBuf>>,
        /// Who was signed in there, for the saved numbers. `None` where
        /// nothing is saved.
        sign_in: Option<SignIn>,
    },
    Codex {
        outcome: Outcome,
        home: Option<Option<PathBuf>>,
        sign_in: Option<SignIn>,
    },
    Local(LocalAgent, Outcome),
}

/// What one read does about an agent with a button of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Its button is off: what it last gave goes.
    Off,
    /// Its source stays exactly as it was.
    #[default]
    Skip,
    Read,
}

/// What one read asks.
pub(crate) struct Wanted {
    pub(crate) claude: Ask,
    pub(crate) codex: Ask,
    /// The local-only agents the user wants shown.
    pub(crate) local_shown: Vec<LocalAgent>,
    /// Those of them to read now. The others keep what they have.
    pub(crate) local_due: Vec<LocalAgent>,
    /// What those of them that read a saved secret are given to read with.
    /// One with no entry reads as absent.
    pub(crate) handed: Vec<(LocalAgent, Task<Handed>)>,
    pub(crate) cursor_keychain: bool,
    /// Where numbers are saved, when this store saves them.
    pub(crate) cache: Option<UsageCache>,
    /// What the keychain was not answered about, which is not asked again.
    pub(crate) prompts: KeychainPrompts,
    /// What may stand in for a request to Claude.
    pub(crate) holds: ClaudeHolds,
    /// How Claude's reset grants are asked for.
    pub(crate) resets: claude::AskResets,
    /// Where this machine's sign-in files are noted as they are read.
    pub(crate) watch: CredentialWatch,
    /// What may keep Codex's token from being sent again.
    pub(crate) codex_guard: CodexGuard,
}

/// How long any one part of a read may take, and the wait for its host before
/// it: longer than the slowest that ends by itself, and an end all the same,
/// because a store whose read never ends reads nothing again.
const PART_DEADLINE: Duration = Duration::from_secs(3 * 60);
const TOO_SLOW: &str = mark("the usage was not read in time");

/// Whether this build may read the machine it runs on. A test build never does:
/// it reads what a test stood in for and nothing else, so a fixture that forgets
/// to switch a reader off still starts none.
pub(crate) const READS_THIS_MACHINE: bool = !cfg!(any(test, feature = "test-support"));

/// This machine's environment variable `name`, unset in a test build.
pub(crate) fn machine_variable(name: &str) -> Option<std::ffi::OsString> {
    READS_THIS_MACHINE.then(|| std::env::var_os(name)).flatten()
}

/// What a read set going, for the test that a store with nothing stood in for
/// it starts nothing.
#[cfg(test)]
pub(crate) mod started {
    use std::cell::RefCell;

    thread_local! {
        static STARTED: RefCell<Vec<&'static str>> = RefCell::default();
    }

    pub(crate) fn note(reader: &'static str) {
        STARTED.with_borrow_mut(|started| started.push(reader));
    }

    pub(crate) fn take() -> Vec<&'static str> {
        STARTED.with_borrow_mut(std::mem::take)
    }
}

fn note_started(_reader: &'static str) {
    #[cfg(test)]
    started::note(_reader);
}

/// Reads from wherever `target` says, every agent at once and none waiting on
/// another. Dropping the stream stops the reads still under way.
pub(crate) fn read_parts(
    target: FetchTarget,
    wanted: Wanted,
    http_client: Arc<dyn http_client::HttpClient>,
    executor: BackgroundExecutor,
) -> impl Stream<Item = Part> + 'static {
    futures::stream::once(start_reads(target, wanted, http_client, executor)).flatten()
}

async fn start_reads(
    target: FetchTarget,
    wanted: Wanted,
    http_client: Arc<dyn http_client::HttpClient>,
    executor: BackgroundExecutor,
) -> FuturesUnordered<Task<Part>> {
    let (host, label, connection) = match target {
        FetchTarget::ThisMachine => (None, None, None),
        FetchTarget::NoConnection => return unavailable(wanted.claude, wanted.codex),
        FetchTarget::Host {
            label,
            connection,
            host,
        } => match in_time(host, Err(anyhow::anyhow!(TOO_SLOW)), &executor).await {
            Ok(host) => (Some(host), Some(label), Some(connection)),
            Err(error) => {
                log::warn!("agent usage: {label} could not be asked: {error:#}");
                return unavailable(wanted.claude, wanted.codex);
            }
        },
    };

    let parts = FuturesUnordered::new();
    let mut handed = wanted.handed;
    for agent in LocalAgent::ALL {
        if host.is_some() || !wanted.local_shown.contains(&agent) {
            parts.push(Task::ready(Part::Local(agent, Outcome::Absent)));
        } else if wanted.local_due.contains(&agent) {
            let reach = Reach {
                http_client: http_client.clone(),
                executor: executor.clone(),
                cursor_keychain: wanted.cursor_keychain,
            };
            let read = match agent.row().reader {
                // These find the machine's folders and CLIs for themselves, so
                // nothing can stand in for it.
                Reader::Own(read) => READS_THIS_MACHINE.then(|| read(reach)),
                Reader::Handed { read, .. } => handed
                    .iter()
                    .position(|(given, _)| *given == agent)
                    .map(|at| handed.swap_remove(at).1)
                    .map(|handed| async move { read(reach, handed.await).await }.boxed()),
            };
            let Some(read) = read else {
                parts.push(Task::ready(Part::Local(agent, Outcome::Absent)));
                continue;
            };
            note_started(agent.row().id);
            let read = executor.spawn(async move { Part::Local(agent, read.await) });
            parts.push(limited(read, Part::Local(agent, too_slow()), &executor));
        }
    }
    // A host's files, or files a test made up, stand in for this machine's.
    let stood_in = READS_THIS_MACHINE || host.is_some() || wanted.cache.is_some();
    match wanted.claude {
        Ask::Read if stood_in => {
            note_started("claude");
            let read = executor.spawn(read_claude(
                host.clone().zip(connection.clone()),
                label.clone(),
                http_client.clone(),
                executor.clone(),
                wanted.cache.clone(),
                wanted.prompts,
                wanted.holds,
                wanted.watch.clone(),
                wanted.resets,
            ));
            let late = Part::Claude {
                outcome: too_slow(),
                answer: None,
                home: None,
                sign_in: None,
            };
            parts.push(limited(read, late, &executor));
        }
        Ask::Read => parts.push(Task::ready(Part::Claude {
            outcome: Outcome::from_claude(Err(claude::Unavailable::NoCredentials), None),
            answer: None,
            home: None,
            sign_in: None,
        })),
        // Nothing to say about it.
        Ask::Skip => {}
        Ask::Off => parts.push(Task::ready(Part::Claude {
            outcome: AgentUsageStore::disabled_outcome(),
            answer: None,
            home: None,
            sign_in: None,
        })),
    }
    match wanted.codex {
        Ask::Read if stood_in => {
            note_started("codex");
            let backend = Backend {
                http_client,
                executor: executor.clone(),
                guard: wanted.codex_guard,
            };
            let read = executor.spawn(read_codex(
                host.zip(connection),
                label,
                backend,
                wanted.cache,
                wanted.watch,
            ));
            let late = Part::Codex {
                outcome: too_slow(),
                home: None,
                sign_in: None,
            };
            parts.push(limited(read, late, &executor));
        }
        Ask::Read => parts.push(Task::ready(Part::Codex {
            outcome: Outcome::from_codex(Err(codex::Unavailable::NotSignedIn), None),
            home: None,
            sign_in: None,
        })),
        Ask::Skip => {}
        Ask::Off => parts.push(Task::ready(Part::Codex {
            outcome: AgentUsageStore::disabled_outcome(),
            home: None,
            sign_in: None,
        })),
    }
    parts
}

fn too_slow() -> Outcome {
    Outcome::Keep(Failure::new(FailureKind::Network, TOO_SLOW))
}

/// What `asked` gives, or `late` once [`PART_DEADLINE`] is over. A task of its
/// own, so that one that holds its thread is still given up on.
async fn in_time<Answer>(
    asked: Task<Answer>,
    late: Answer,
    executor: &BackgroundExecutor,
) -> Answer {
    let given_up = async {
        executor.timer(PART_DEADLINE).await;
        late
    };
    smol::future::or(asked, given_up).await
}

fn limited(read: Task<Part>, late: Part, executor: &BackgroundExecutor) -> Task<Part> {
    let timers = executor.clone();
    executor.spawn(async move { in_time(read, late, &timers).await })
}

/// The answers of a host that could not be asked. Nothing is read on this
/// machine in its place.
fn unavailable(claude: Ask, codex: Ask) -> FuturesUnordered<Task<Part>> {
    let keep = || {
        Outcome::Keep(Failure::new(
            FailureKind::Network,
            UNAVAILABLE_FOR_CONNECTION,
        ))
    };
    let claude = (claude != Ask::Skip).then(|| Part::Claude {
        outcome: keep(),
        answer: None,
        home: None,
        sign_in: None,
    });
    let codex = (codex != Ask::Skip).then(|| Part::Codex {
        outcome: keep(),
        home: None,
        sign_in: None,
    });
    claude
        .into_iter()
        .chain(codex)
        .chain(LocalAgent::ALL.map(|agent| Part::Local(agent, Outcome::Absent)))
        .map(Task::ready)
        .collect()
}

/// Which account's quota to read. A list that cannot be read is an error, not
/// the CLI's own sign-in: those would be another account's numbers.
async fn selected_home(
    provider: Provider,
    cache: Option<&UsageCache>,
    executor: &BackgroundExecutor,
) -> Result<Option<PathBuf>, SharedString> {
    let cache = cache.cloned();
    executor
        .spawn(async move {
            match cache {
                Some(cache) => cache.selected_home(provider),
                None => crate::account_switch::selected_home(provider),
            }
        })
        .await
        .map_err(|error| {
            log::warn!("agent usage: the list of accounts could not be read: {error:#}");
            "the list of accounts could not be read".into()
        })
}

/// Runs `read` and says who was signed in at `home` throughout it: `None` for
/// that where nothing is saved, or someone else signed in meanwhile, as what was
/// read may be of either. `read_from` is the directory `home` stands for.
///
/// `None` altogether, with `read` not run, where the home did not answer.
pub(crate) async fn signed_in_through<Answer>(
    watch: &CredentialWatch,
    cache: Option<&UsageCache>,
    provider: Provider,
    home: Option<PathBuf>,
    read_from: &Path,
    executor: &BackgroundExecutor,
    read: impl Future<Output = Answer>,
) -> Option<(Answer, Option<SignIn>)> {
    let look = |noting| {
        look_into(
            watch,
            cache,
            provider,
            home.clone(),
            read_from,
            noting,
            executor,
        )
    };
    let before = look(true).await?;
    let answer = read.await;
    let after = look(false).await.flatten();
    Some((
        answer,
        before.filter(|before| after.as_ref() == Some(before)),
    ))
}

/// Who is signed in at `home`, noting its sign-in file as it is first where
/// `noting`. Looked at off this thread, once at a time, and not waited for past
/// `PRESENCE_TIMEOUT`, which is `None`.
async fn look_into(
    watch: &CredentialWatch,
    cache: Option<&UsageCache>,
    provider: Provider,
    home: Option<PathBuf>,
    read_from: &Path,
    noting: bool,
    executor: &BackgroundExecutor,
) -> Option<Option<SignIn>> {
    let mut look = watch.join_look(provider, read_from, executor, || {
        let watch = watch.clone();
        let cache = cache.cloned();
        let read_from = read_from.to_path_buf();
        async move {
            if noting {
                watch.record(provider, &read_from);
            }
            cache.map(|cache| cache.sign_in(provider, home.as_deref()))
        }
    });
    let mut timer = executor.timer(PRESENCE_TIMEOUT).fuse();
    futures::select_biased! {
        seen = look => Some(seen),
        _ = timer => {
            log::warn!("agent usage: {provider:?}'s home did not answer in time");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn read_claude(
    host: Option<(Arc<dyn CommandHost>, SharedString)>,
    label: Option<SharedString>,
    http_client: Arc<dyn http_client::HttpClient>,
    executor: BackgroundExecutor,
    cache: Option<UsageCache>,
    prompts: KeychainPrompts,
    holds: ClaudeHolds,
    watch: CredentialWatch,
    resets: claude::AskResets,
) -> Part {
    let mut read = None;
    let mut sign_in = None;
    let answer = match host {
        Some((host, connection)) => {
            claude::fetch_on_host(http_client, executor, host, &connection, Some(&holds)).await
        }
        None => match selected_home(Provider::Claude, cache.as_ref(), &executor).await {
            Ok(home) => {
                let own_home = cache.as_ref().map_or_else(
                    || Provider::Claude.default_home(),
                    |cache| cache.claude_home.clone(),
                );
                let read_from = home.clone().unwrap_or_else(|| own_home.clone());
                let fetch = claude::fetch(
                    http_client,
                    executor.clone(),
                    home.as_deref(),
                    &own_home,
                    Some(&holds),
                    &prompts,
                    Some(resets),
                );
                let through = signed_in_through(
                    &watch,
                    cache.as_ref(),
                    Provider::Claude,
                    home.clone(),
                    &read_from,
                    &executor,
                    fetch,
                )
                .await;
                read = Some(home);
                match through {
                    Some((answer, who)) => {
                        sign_in = who;
                        answer
                    }
                    None => Err(claude::Unavailable::Request(Failure::new(
                        FailureKind::Unknown,
                        mark("Claude sign-in status is unavailable"),
                    ))),
                }
            }
            Err(reason) => Err(claude::Unavailable::Request(Failure::new(
                FailureKind::KeychainUnavailable,
                reason.as_str(),
            ))),
        },
    };
    Part::Claude {
        outcome: Outcome::from_claude(answer.clone(), label.as_ref().map(SharedString::as_str)),
        answer: Some(answer),
        home: read,
        sign_in,
    }
}

async fn read_codex(
    host: Option<(Arc<dyn CommandHost>, SharedString)>,
    label: Option<SharedString>,
    backend: Backend,
    cache: Option<UsageCache>,
    watch: CredentialWatch,
) -> Part {
    let executor = backend.executor.clone();
    let mut read = None;
    let mut sign_in = None;
    let result = match host {
        Some((host, connection)) => {
            let at = HostHome::of(host).over(&connection);
            let app_server = codex::app_server_on_host(executor, at.clone());
            codex::read(&Source::Host(at), false, &backend, app_server).await
        }
        None => match codex_home(cache.as_ref(), &executor).await {
            Ok((home, own_home)) => {
                let read_from = home.clone().unwrap_or(own_home);
                let app_server = codex::app_server(executor.clone(), home.as_deref());
                let at = Source::Local(read_from.clone());
                let fetch = codex::read(&at, home.is_some(), &backend, app_server);
                let through = signed_in_through(
                    &watch,
                    cache.as_ref(),
                    Provider::Codex,
                    home.clone(),
                    &read_from,
                    &executor,
                    fetch,
                )
                .await;
                read = Some(home);
                match through {
                    Some((result, who)) => {
                        sign_in = who;
                        result
                    }
                    None => Err(codex::Unavailable::Answered(Failure::new(
                        FailureKind::Unknown,
                        mark("Codex sign-in status is unavailable"),
                    ))),
                }
            }
            Err(reason) => Err(codex::Unavailable::Failed(reason.as_str().into())),
        },
    };
    Part::Codex {
        outcome: Outcome::from_codex(result, label.as_ref().map(SharedString::as_str)),
        home: read,
        sign_in,
    }
}

/// The home of the account in use, `None` for Codex's own, and where Codex's
/// own is.
async fn codex_home(
    cache: Option<&UsageCache>,
    executor: &BackgroundExecutor,
) -> Result<(Option<PathBuf>, PathBuf), SharedString> {
    let home = selected_home(Provider::Codex, cache, executor).await?;
    let own_home = cache.map_or_else(
        || Provider::Codex.default_home(),
        |cache| cache.codex_home.clone(),
    );
    Ok((home, own_home))
}

#[cfg(test)]
mod tests {
    /// `PATH` is set on every machine, so a test build that could see one of
    /// this machine's variables would see it.
    #[test]
    fn a_test_build_sees_no_variable_of_this_machine() {
        // Not compared, so that a failure prints nothing of this machine.
        assert!(super::machine_variable("PATH").is_none());
    }
}
