//! One read of every agent's quota, handed out an agent at a time so that each
//! is drawn as soon as it answers.

use std::{path::PathBuf, sync::Arc};

use agent_toolkit::accounts::Provider;
use futures::{Stream, StreamExt as _, stream::FuturesUnordered};
use gpui::{BackgroundExecutor, SharedString, Task};
use util::command::CommandHost;

use crate::{
    Outcome, UNAVAILABLE_FOR_CONNECTION, UsageWindow, claude, codex,
    usage_cache::UsageCache,
    usage_keychain::KeychainPrompts,
    usage_sign_in::SignIn,
    usage_store::{AgentUsageStore, ClaudeAsk, FetchTarget, LocalAgent},
};

/// One agent's answer.
pub(crate) enum Part {
    Claude {
        outcome: Outcome,
        /// The raw answer, when one was asked for, to set the pace from.
        answer: Option<Result<Vec<UsageWindow>, claude::Unavailable>>,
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

/// What one read asks.
pub(crate) struct Wanted {
    /// `None` when Claude is switched off.
    pub(crate) claude: Option<ClaudeAsk>,
    pub(crate) codex: bool,
    /// The local-only agents the user wants shown.
    pub(crate) local_shown: Vec<LocalAgent>,
    /// Those of them to read now. The others keep what they have.
    pub(crate) local_due: Vec<LocalAgent>,
    pub(crate) cursor_keychain: bool,
    /// Where numbers are saved, when this store saves them.
    pub(crate) cache: Option<UsageCache>,
    /// What the keychain was not answered about, which is not asked again.
    pub(crate) prompts: KeychainPrompts,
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
    let (host, label) = match target {
        FetchTarget::ThisMachine => (None, None),
        FetchTarget::NoConnection => return unavailable(wanted.claude),
        FetchTarget::Host { label, host } => match host.await {
            Ok(host) => (Some(host), Some(label)),
            Err(error) => {
                log::warn!("agent usage: {label} could not be asked: {error:#}");
                return unavailable(wanted.claude);
            }
        },
    };

    let parts = FuturesUnordered::new();
    for agent in LocalAgent::ALL {
        if host.is_some() || !wanted.local_shown.contains(&agent) {
            parts.push(Task::ready(Part::Local(agent, Outcome::Absent)));
        } else if wanted.local_due.contains(&agent) {
            let read = agent.read(
                http_client.clone(),
                executor.clone(),
                wanted.cursor_keychain,
            );
            parts.push(executor.spawn(async move { Part::Local(agent, read.await) }));
        }
    }
    match wanted.claude {
        Some(ClaudeAsk::Ask { refused }) => parts.push(executor.spawn(read_claude(
            refused,
            host.clone(),
            label.clone(),
            http_client,
            executor.clone(),
            wanted.cache.clone(),
            wanted.prompts,
        ))),
        // Nothing to say about it: its source stays exactly as it was.
        Some(ClaudeAsk::Skip) => {}
        None => parts.push(Task::ready(Part::Claude {
            outcome: AgentUsageStore::disabled_outcome(),
            answer: None,
            home: None,
            sign_in: None,
        })),
    }
    parts.push(if wanted.codex {
        executor.spawn(read_codex(host, label, executor.clone(), wanted.cache))
    } else {
        Task::ready(Part::Codex {
            outcome: AgentUsageStore::disabled_outcome(),
            home: None,
            sign_in: None,
        })
    });
    parts
}

/// The answers of a host that could not be asked. Nothing is read on this
/// machine in its place.
fn unavailable(claude: Option<ClaudeAsk>) -> FuturesUnordered<Task<Part>> {
    let keep = || Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into());
    let claude = (claude != Some(ClaudeAsk::Skip)).then(|| Part::Claude {
        outcome: keep(),
        answer: None,
        home: None,
        sign_in: None,
    });
    let codex = Part::Codex {
        outcome: keep(),
        home: None,
        sign_in: None,
    };
    claude
        .into_iter()
        .chain([codex])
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

/// Runs `read` and says who was signed in at `home` throughout it. `None` where
/// nothing is saved, or someone else signed in meanwhile: what was read may be
/// of either.
pub(crate) async fn signed_in_through<Answer>(
    cache: Option<&UsageCache>,
    provider: Provider,
    home: Option<PathBuf>,
    executor: &BackgroundExecutor,
    read: impl Future<Output = Answer>,
) -> (Answer, Option<SignIn>) {
    let before = sign_in_at(cache, provider, home.clone(), executor).await;
    let answer = read.await;
    let after = sign_in_at(cache, provider, home, executor).await;
    (
        answer,
        before.filter(|before| after.as_ref() == Some(before)),
    )
}

async fn sign_in_at(
    cache: Option<&UsageCache>,
    provider: Provider,
    home: Option<PathBuf>,
    executor: &BackgroundExecutor,
) -> Option<SignIn> {
    let cache = cache?.clone();
    Some(
        executor
            .spawn(async move { cache.sign_in(provider, home.as_deref()) })
            .await,
    )
}

async fn read_claude(
    refused: Option<claude::TokenFingerprint>,
    host: Option<Arc<dyn CommandHost>>,
    label: Option<SharedString>,
    http_client: Arc<dyn http_client::HttpClient>,
    executor: BackgroundExecutor,
    cache: Option<UsageCache>,
    prompts: KeychainPrompts,
) -> Part {
    let mut read = None;
    let mut sign_in = None;
    let answer = match host {
        Some(host) => claude::fetch_on_host(http_client, executor, host, refused).await,
        None => match selected_home(Provider::Claude, cache.as_ref(), &executor).await {
            Ok(home) => {
                let own_home = cache.as_ref().map_or_else(
                    || Provider::Claude.default_home(),
                    |cache| cache.claude_home.clone(),
                );
                let fetch = claude::fetch(
                    http_client,
                    executor.clone(),
                    home.as_deref(),
                    &own_home,
                    refused,
                    &prompts,
                );
                let (answer, who) = signed_in_through(
                    cache.as_ref(),
                    Provider::Claude,
                    home.clone(),
                    &executor,
                    fetch,
                )
                .await;
                sign_in = who;
                read = Some(home);
                answer
            }
            Err(reason) => Err(claude::Unavailable::Request(reason)),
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
    host: Option<Arc<dyn CommandHost>>,
    label: Option<SharedString>,
    executor: BackgroundExecutor,
    cache: Option<UsageCache>,
) -> Part {
    let mut read = None;
    let mut sign_in = None;
    let result = match host {
        Some(host) => codex::fetch_on_host(executor, host).await,
        None => match selected_home(Provider::Codex, cache.as_ref(), &executor).await {
            Ok(home) => {
                let fetch = codex::fetch(executor.clone(), home.as_deref());
                let (result, who) = signed_in_through(
                    cache.as_ref(),
                    Provider::Codex,
                    home.clone(),
                    &executor,
                    fetch,
                )
                .await;
                sign_in = who;
                read = Some(home);
                result
            }
            Err(reason) => Err(codex::Unavailable::Failed(reason)),
        },
    };
    Part::Codex {
        outcome: Outcome::from_codex(result, label.as_ref().map(SharedString::as_str)),
        home: read,
        sign_in,
    }
}
