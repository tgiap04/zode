use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt as _};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Subscription, Task,
    WeakEntity,
};
use project::{AgentId, Project};
use util::{ResultExt as _, command::CommandHost};
use workspace::{RemoteConnectionIdentity, StatusBarSettings, item::Settings as _};

use crate::{
    Outcome, SourceState, UNAVAILABLE_FOR_CONNECTION, UsageWindow, antigravity, claude, copilot,
    cursor, gemini, live_claude, opencode_go,
    usage_cache::{self, Restored, UsageCache},
    usage_is_shown,
    usage_keychain::KeychainPrompts,
    usage_local_reads::LocalReads,
    usage_parts::{Part, Wanted, read_parts},
    usage_sign_in::SignIn,
    usage_window_ages::WindowAges,
};

/// Where a provider's source, home and last switch are kept: the order of
/// [`Provider::ALL`].
fn provider_index(provider: Provider) -> usize {
    match provider {
        Provider::Claude => 0,
        Provider::Codex => 1,
    }
}

/// What the reads of this run have said about a provider, which settles what
/// the saved numbers may still add.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Heard {
    #[default]
    Nothing,
    /// Only reads that failed, which say nothing about the numbers.
    Failure,
    /// Numbers, or a reason there are none.
    Answer,
}

impl Heard {
    fn note(&mut self, outcome: &Outcome) {
        match outcome {
            Outcome::Windows(_) | Outcome::Clear(_) => *self = Heard::Answer,
            Outcome::Keep(_) if *self == Heard::Nothing => *self = Heard::Failure,
            Outcome::Keep(_) | Outcome::Absent => {}
        }
    }
}

/// How often the quota is re-read while some window has the user's attention.
///
/// Claude's endpoint offers no push, so polling is the only way its numbers stay
/// current. A minute is short enough that a reset is noticed soon after it
/// happens and long enough that it is not traffic worth thinking about.
const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// How recent an attempt has to be for a window regaining focus to trust it
/// rather than ask again.
///
/// Regaining focus used to fetch unconditionally, so alt-tabbing in and out five
/// times was five requests in a few seconds — against an undocumented endpoint
/// this editor shares with the Claude Code CLI on one token. A manual refresh is
/// never throttled: the whole point of pressing it is to distrust what is on
/// screen.
const ACTIVATION_MIN_INTERVAL: Duration = Duration::from_secs(30);

/// Longest Claude's reads are put off after the endpoint refused for tempo,
/// whatever the server asked for.
const RATE_LIMIT_WAIT_CAP: Duration = Duration::from_secs(30 * 60);

/// How long a look at which account is selected is trusted, since another Zode
/// process can select another.
const SELECTION_AGE: Duration = Duration::from_secs(30);

/// How long between looks for an account with room, while the one in use has
/// none.
const SWITCH_INTERVAL: chrono::Duration = chrono::Duration::minutes(15);

/// A running session that has not reached its limit keeps its account.
fn announce_switch(switched: &crate::account_switch::Switched, cx: &mut App) {
    struct AccountSwitched;
    let agent = match switched.provider {
        Provider::Claude => "Claude Code",
        Provider::Codex => "Codex",
    };
    let account = match &switched.to {
        Some(label) => format!("the account \"{label}\""),
        None => "its own sign-in".to_string(),
    };
    let message = format!(
        "{agent} reached its limit. New sessions, and running ones that reach it, now use {account}."
    );
    workspace::notifications::show_app_notification(
        workspace::notifications::NotificationId::unique::<AccountSwitched>(),
        cx,
        move |cx| {
            let message = message.clone();
            cx.new(|cx| {
                workspace::notifications::simple_message_notification::MessageNotification::new(
                    message, cx,
                )
            })
        },
    );
}

/// Whether an ask came from a person, a window regaining focus or the poll
/// loop, which decides whether it may be skipped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PollReason {
    /// A window regained focus. Skippable when an attempt was made recently.
    Activation,
    /// The poll loop came round.
    Tick,
    /// Someone pressed refresh. Never skipped.
    Manual,
}

/// How Claude's quota is being read, decided by what the endpoint last said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaudePolling {
    /// The last read worked, or none has been made.
    Reading,
    /// The last read failed for a reason that asking at the usual pace does
    /// not make worse.
    Failing(claude::Unavailable),
    /// Refused for tempo: no read before `until`.
    BackingOff { refusals: u32, until: DateTime<Utc> },
    /// The token was refused. Reads go no further than the keychain until
    /// Claude Code holds a different token or someone presses refresh.
    Halted(claude::TokenFingerprint),
    /// This machine's sign-in was not given: nobody answered the prompt in
    /// time, or it was refused.
    Unanswered,
}

/// What the next read does about Claude.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaudeAsk {
    Skip,
    /// Read, but send nothing while Claude Code still holds `refused`.
    Ask {
        refused: Option<claude::TokenFingerprint>,
    },
}

pub(crate) fn claude_ask(
    polling: &ClaudePolling,
    reason: PollReason,
    now: DateTime<Utc>,
) -> ClaudeAsk {
    match polling {
        _ if reason == PollReason::Manual => ClaudeAsk::Ask { refused: None },
        ClaudePolling::Reading | ClaudePolling::Failing(_) => ClaudeAsk::Ask { refused: None },
        ClaudePolling::BackingOff { until, .. } if now < *until => ClaudeAsk::Skip,
        ClaudePolling::BackingOff { .. } => ClaudeAsk::Ask { refused: None },
        ClaudePolling::Halted(refused) => ClaudeAsk::Ask {
            refused: Some(*refused),
        },
        // Whether the keychain is asked is up to `KeychainPrompts`, which sees
        // a sign-in change.
        ClaudePolling::Unanswered => ClaudeAsk::Ask { refused: None },
    }
}

/// The pace after an answer. `jitter`, in `0..1`, takes up to a quarter off a
/// wait the server did not name, so every machine refused at once does not
/// come back at once.
pub(crate) fn next_claude_polling(
    previous: &ClaudePolling,
    answer: &Result<Vec<UsageWindow>, claude::Unavailable>,
    now: DateTime<Utc>,
    jitter: f64,
) -> ClaudePolling {
    match answer {
        Ok(_) => ClaudePolling::Reading,
        Err(claude::Unavailable::Unauthorized(token)) => ClaudePolling::Halted(*token),
        Err(claude::Unavailable::CredentialsUnanswered) => ClaudePolling::Unanswered,
        Err(claude::Unavailable::RateLimited { retry_after }) => {
            let refusals = match previous {
                ClaudePolling::BackingOff { refusals, .. } => refusals.saturating_add(1),
                _ => 1,
            };
            let wait = rate_limit_wait(refusals, *retry_after, jitter);
            let until = chrono::Duration::from_std(wait)
                .ok()
                .and_then(|wait| now.checked_add_signed(wait))
                .unwrap_or(now);
            ClaudePolling::BackingOff { refusals, until }
        }
        Err(other) => ClaudePolling::Failing(other.clone()),
    }
}

/// How long to wait after the `refusals`-th refusal in a row: what the server
/// asked for when it said, else double the poll interval per refusal. Both are
/// capped.
pub(crate) fn rate_limit_wait(
    refusals: u32,
    retry_after: Option<Duration>,
    jitter: f64,
) -> Duration {
    // A refusal that says "retry after 0" names no wait: honouring it would ask
    // again on the very next tick and be refused again, every minute.
    if let Some(asked) = retry_after.filter(|asked| !asked.is_zero()) {
        return asked.min(RATE_LIMIT_WAIT_CAP);
    }
    let doublings = refusals.min(16);
    let wait = POLL_INTERVAL
        .saturating_mul(2u32.pow(doublings))
        .min(RATE_LIMIT_WAIT_CAP);
    wait.mul_f64(1.0 - 0.25 * jitter.clamp(0.0, 1.0))
}

/// What to log when the pace changes. Nothing while it stays the same, so a
/// refusal that lasts all day is one line, not one a minute.
pub(crate) fn claude_polling_change(
    previous: &ClaudePolling,
    next: &ClaudePolling,
    now: DateTime<Utc>,
) -> Option<(log::Level, String)> {
    match (previous, next) {
        (ClaudePolling::Reading, ClaudePolling::Reading) => None,
        (_, ClaudePolling::Reading) => Some((log::Level::Info, "claude usage: reading again".into())),
        (ClaudePolling::Failing(before), ClaudePolling::Failing(after)) if before == after => None,
        (_, ClaudePolling::Failing(reason)) => Some((
            log::Level::Warn,
            format!("claude usage: no read ({reason:?})"),
        )),
        (ClaudePolling::BackingOff { .. }, ClaudePolling::BackingOff { .. }) => None,
        (_, ClaudePolling::BackingOff { until, .. }) => Some((
            log::Level::Warn,
            format!(
                "claude usage: rate limited; the next read waits {}s",
                (*until - now).num_seconds().max(0)
            ),
        )),
        (ClaudePolling::Unanswered, ClaudePolling::Unanswered) => None,
        (_, ClaudePolling::Unanswered) => Some((
            log::Level::Warn,
            "claude usage: the sign-in was not given; a keychain prompt is not raised again until refresh or a new sign-in"
                .into(),
        )),
        (ClaudePolling::Halted(_), ClaudePolling::Halted(_)) => None,
        (_, ClaudePolling::Halted(_)) => Some((
            log::Level::Warn,
            "claude usage: the endpoint refused the sign-in (401); reads stop until Claude Code signs in again or refresh is pressed".into(),
        )),
    }
}

/// A number in `0..1` that differs from call to call, for spreading waits.
fn jitter() -> f64 {
    use std::hash::{BuildHasher as _, Hasher as _};
    let bits = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// The agents whose quota is read only from this machine's own files and
/// CLIs. A remote host's are never read: nothing on the far side has been
/// taught to answer for them, so there they stay absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LocalAgent {
    Copilot,
    Antigravity,
    OpenCodeGo,
    Gemini,
    Cursor,
}

impl LocalAgent {
    pub(crate) const ALL: [Self; 5] = [
        Self::Copilot,
        Self::Antigravity,
        Self::OpenCodeGo,
        Self::Gemini,
        Self::Cursor,
    ];

    pub(crate) fn agent_id(self) -> &'static str {
        match self {
            Self::Copilot => project::COPILOT_AGENT_ID,
            Self::Antigravity => project::ANTIGRAVITY_AGENT_ID,
            Self::OpenCodeGo => project::OPENCODE_AGENT_ID,
            Self::Gemini => project::GEMINI_AGENT_ID,
            Self::Cursor => project::CURSOR_AGENT_ID,
        }
    }

    /// The agents the user wants read.
    pub(crate) fn shown(settings: &StatusBarSettings) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|agent| usage_is_shown(agent.agent_id(), settings))
            .collect()
    }

    /// `cursor_keychain` is the user's opt-in to reading Cursor's sign-in from
    /// the macOS keychain, which raises a system prompt the first time.
    pub(crate) async fn read(
        self,
        http_client: Arc<dyn http_client::HttpClient>,
        executor: gpui::BackgroundExecutor,
        cursor_keychain: bool,
    ) -> Outcome {
        match self {
            Self::Copilot => copilot::fetch(executor).await,
            Self::Antigravity => antigravity::fetch(executor).await,
            Self::OpenCodeGo => opencode_go::fetch(http_client, executor).await,
            Self::Gemini => gemini::fetch(http_client, executor).await,
            Self::Cursor => cursor::fetch(http_client, executor, cursor_keychain).await,
        }
    }
}

/// What the background step of a live report found: whose account is in use.
pub(crate) struct LiveLookup {
    generation: u64,
    /// The selected account's home, with who is signed in there when it is the
    /// reporting tab's.
    found: anyhow::Result<(Option<PathBuf>, Option<SignIn>)>,
}

struct GlobalAgentUsageStore(Entity<AgentUsageStore>);

impl Global for GlobalAgentUsageStore {}

/// One store per remote host, by the identity of its connection.
///
/// Keyed by host rather than by project: every project on a WSL distro or an
/// SSH host is spent from the account its CLIs are signed into there, so a
/// store per project would poll one account once per window. Bounded by the
/// hosts this app has opened a project on in this session.
#[derive(Default)]
struct RemoteAgentUsageStores(HashMap<RemoteConnectionIdentity, Entity<AgentUsageStore>>);

impl Global for RemoteAgentUsageStores {}

/// The one store for every project whose host this app cannot run anything
/// on. It never reads anything.
struct UnreachableAgentUsageStore(Entity<AgentUsageStore>);

impl Global for UnreachableAgentUsageStore {}

/// Where a store reads its quota.
enum UsageHost {
    /// This machine: its keychain, its home directory, its `codex`.
    ThisMachine,
    /// A WSL distro, an SSH host or a dev container, asked through whichever
    /// of its open projects is still connected.
    Remote {
        /// What the host is shown as in a reason.
        label: SharedString,
        /// Oldest first. A project leaves the moment it is released, so a
        /// read never waits on a connection whose window has closed.
        projects: Vec<RemoteProject>,
    },
    /// A project reached through the relay, whose host is a device of its
    /// own: it cannot be asked from here, and this machine's account would be
    /// the wrong one to show for it.
    Unreachable,
}

struct RemoteProject {
    project: EntityId,
    /// Weak so the store never keeps a closed window's project alive.
    handle: WeakEntity<Project>,
    _released: Subscription,
}

/// Where one read goes.
pub(crate) enum FetchTarget {
    ThisMachine,
    Host {
        label: SharedString,
        host: Task<anyhow::Result<Arc<dyn CommandHost>>>,
    },
    /// A remote store with no connected project to ask through.
    NoConnection,
}

/// The quota of one machine's account, read once for the whole application.
///
/// A quota belongs to an account, not to a project: every indicator for a
/// project on the same machine is showing the same token's numbers. A project
/// on a remote host is spent from the account its CLIs are signed into there,
/// so each such host has a store of its own (see [`Self::for_project`]).
///
/// This used to live on the indicator, which the status bar builds once per
/// `Workspace` — and this fork keeps a workspace per project inside one
/// window, so a user with eight projects open ran eight poll loops against one
/// endpoint on one token, each with its own retry chain. Every throttle in this
/// crate was written per indicator and so could not see the other seven.
///
/// One store per machine, one loop per store, however many indicators observe
/// it.
pub(crate) struct AgentUsageStore {
    host: UsageHost,
    /// Fixed order, so the numbers do not swap places between reads: Claude,
    /// Codex, then each [`LocalAgent`].
    sources: Vec<SourceState>,
    /// A fetch is in flight. Guards a click so pressing twice does not queue a
    /// second request behind the first.
    fetching: bool,
    /// The read in flight is the first, or one a person asked for. The others
    /// replace numbers already on screen, so they are not shown as under way.
    show_progress: bool,
    /// When a read was last *attempted*, whatever came back.
    ///
    /// Deliberately not "when a read last succeeded": the question the throttle
    /// asks is "have I already asked recently", and answering it with success
    /// would invert the whole thing. `Outcome::Keep` never sets a source's
    /// `fetched_at` and `Outcome::Clear` nulls it, so a persistent 429 would
    /// leave every activation unthrottled, and each one now costs a retry chain
    /// rather than one request.
    last_polled_at: Option<DateTime<Utc>>,
    /// The pace Claude is read at, set by its last answer.
    claude_polling: ClaudePolling,
    /// The interval loop, held so it stops when no window is active.
    _poll: Option<Task<()>>,
    _fetch: Option<Task<()>>,
    /// When each provider's other accounts were last looked at, in the order
    /// of [`Provider::ALL`].
    last_switch_attempts: [Option<DateTime<Utc>>; 2],
    /// The home of the account each provider's numbers are of, in that order.
    read_homes: [Option<PathBuf>; 2],
    /// Who was signed in there, where that is known.
    signed_in: [Option<SignIn>; 2],
    /// Claude's account in use as last looked up, `None` until it has been.
    claude_selected: Option<Option<PathBuf>>,
    /// When that was.
    claude_selected_at: Option<Instant>,
    /// Some of Claude's numbers were read while who was signed in could not be
    /// told, so they are nobody's to save them under.
    claude_unnamed: bool,
    /// The sign-ins of tabs whose reports were passed over for being another's,
    /// and when. Each is looked at again after [`SELECTION_AGE`]: a `/login`
    /// back may be all that changed, with no read due to say so.
    claude_rejected: Vec<(SignIn, Instant)>,
    /// The age of those of Claude's windows that differ from their source's.
    claude_ages: WindowAges,
    _switch: Option<Task<()>>,
    /// When the local-only agents were last asked.
    local_reads: LocalReads,
    /// Where numbers are saved. Only this machine's store has one.
    cache: Option<UsageCache>,
    /// The writes to it under way, each waiting for the one before.
    cache_write: Option<Task<()>>,
    /// The load of the saved numbers, dropped when they are about to be of
    /// another account.
    _restore: Option<Task<()>>,
    /// In the order of [`Provider::ALL`].
    heard: [Heard; 2],
    #[cfg(test)]
    switch_checks: usize,
    /// Bumped where Claude's numbers move to another account or sign-in, so
    /// that what was looked up or read before is not applied after.
    claude_generation: u64,
    #[cfg(test)]
    live_lookups: usize,
}

impl AgentUsageStore {
    /// The store, created on first ask.
    ///
    /// Lazily rather than from an `init`: the indicator is the only thing that
    /// wants it, it is built long after the app starts, and a store nobody asked
    /// for would poll on behalf of nobody.
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<GlobalAgentUsageStore>() {
            return global.0.clone();
        }
        let store = cx.new(|cx| {
            let mut store = Self::new();
            // A test build reads and writes none of the user's files.
            if Self::may_read_usage() && !cfg!(test) {
                store.attach_cache(UsageCache::of_the_user(), cx);
            }
            store
        });
        cx.set_global(GlobalAgentUsageStore(store.clone()));
        store
    }

    /// The store for the account `project`'s agents spend: this machine's for
    /// a local project, its host's for a remote one.
    ///
    /// Never this machine's for a project that lives elsewhere. A project
    /// whose host cannot be asked gets a store that says so instead.
    pub(crate) fn for_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let remote = {
            let project = project.read(cx);
            // A guest's agents run here, on the guest's own machine, so the
            // account they spend is this one.
            if project.is_local() || project.is_via_collab() {
                return Self::global(cx);
            }
            project
                .remote_connection_options(cx)
                .filter(|_| project.is_via_remote_server())
                .map(|options| {
                    (
                        workspace::remote_connection_identity(&options),
                        options.display_name(),
                    )
                })
                .filter(|(identity, _)| !matches!(identity, RemoteConnectionIdentity::Relay { .. }))
        };
        match remote {
            Some((identity, label)) => Self::for_remote_host(identity, label.into(), project, cx),
            None => Self::unreachable(cx),
        }
    }

    fn for_remote_host(
        identity: RemoteConnectionIdentity,
        label: SharedString,
        project: &Entity<Project>,
        cx: &mut App,
    ) -> Entity<Self> {
        let existing = cx
            .default_global::<RemoteAgentUsageStores>()
            .0
            .get(&identity)
            .cloned();
        let store = match existing {
            Some(store) => store,
            None => {
                let store = cx.new(|_| {
                    Self::with_host(UsageHost::Remote {
                        label,
                        projects: Vec::new(),
                    })
                });
                cx.default_global::<RemoteAgentUsageStores>()
                    .0
                    .insert(identity, store.clone());
                store
            }
        };
        store.update(cx, |store, cx| store.register(project, cx));
        store
    }

    fn unreachable(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<UnreachableAgentUsageStore>() {
            return global.0.clone();
        }
        let store = cx.new(|_| {
            let mut store = Self::with_host(UsageHost::Unreachable);
            let now = Utc::now();
            // The local-only agents are absent here, as on any other host.
            for source in store.sources.iter_mut().filter(|source| !source.absent) {
                source.apply(Outcome::Clear(UNAVAILABLE_FOR_CONNECTION.into()), now);
            }
            store
        });
        cx.set_global(UnreachableAgentUsageStore(store.clone()));
        store
    }

    fn register(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        let UsageHost::Remote { projects, .. } = &mut self.host else {
            return;
        };
        let project_id = project.entity_id();
        if projects.iter().any(|known| known.project == project_id) {
            return;
        }
        let released = cx.observe_release(project, move |this, _, _| {
            if let UsageHost::Remote { projects, .. } = &mut this.host {
                projects.retain(|known| known.project != project_id);
                // Nobody left to show this host's numbers to.
                if projects.is_empty() {
                    this._poll = None;
                }
            }
        });
        projects.push(RemoteProject {
            project: project_id,
            handle: project.downgrade(),
            _released: released,
        });
    }

    /// What the next refresh asks, and through which connection.
    fn fetch_target(&self, cx: &mut App) -> Option<FetchTarget> {
        match &self.host {
            UsageHost::ThisMachine => Some(FetchTarget::ThisMachine),
            UsageHost::Unreachable => None,
            UsageHost::Remote { label, projects } => {
                let connected = projects.iter().find_map(|known| {
                    known
                        .handle
                        .upgrade()
                        .filter(|project| !project.read(cx).is_disconnected(cx))
                });
                Some(match connected {
                    Some(project) => FetchTarget::Host {
                        label: label.clone(),
                        host: project.update(cx, |project, cx| project.command_host(cx)),
                    },
                    None => FetchTarget::NoConnection,
                })
            }
        }
    }

    /// Whether this store speaks for an account on some other machine.
    pub(crate) fn speaks_for_another_machine(&self) -> bool {
        !matches!(self.host, UsageHost::ThisMachine)
    }

    /// Whether a bar with no numbers is to say why. For another machine the
    /// reason is the one thing to say. On this one, a sign-in that was not
    /// given is asked for again only from the panel's refresh, and the panel
    /// opens from the bar.
    pub(crate) fn says_why_nothing_is_shown(&self) -> bool {
        self.speaks_for_another_machine() || self.claude_polling == ClaudePolling::Unanswered
    }

    /// A store for the host named `label`, with no project and no tasks.
    #[cfg(test)]
    pub(crate) fn test_for_host(label: &str) -> Self {
        Self::with_host(UsageHost::Remote {
            label: SharedString::from(label.to_string()),
            projects: Vec::new(),
        })
    }

    /// The host's name for reasons, `None` for this machine.
    #[cfg(test)]
    pub(crate) fn host_label(&self) -> Option<SharedString> {
        match &self.host {
            UsageHost::Remote { label, .. } => Some(label.clone()),
            UsageHost::ThisMachine | UsageHost::Unreachable => None,
        }
    }

    /// A store with fixed state and no tasks.
    ///
    /// Tests about `apply` and about what is drawn must not start a poll loop:
    /// that would put a real HTTP request and a real subprocess behind a unit
    /// test, which is slow, machine-dependent, and not what is being asserted.
    #[cfg(test)]
    pub(crate) fn test_new() -> Self {
        Self::new()
    }

    /// The sources, for a test that asserts on one directly.
    #[cfg(test)]
    pub(crate) fn source_at(&self, index: usize) -> &SourceState {
        &self.sources[index]
    }

    #[cfg(test)]
    pub(crate) fn saves_numbers(&self) -> bool {
        self.cache.is_some()
    }

    /// Plants a loop handle, so a test can assert what drops it.
    #[cfg(test)]
    pub(crate) fn plant_poll_task(&mut self, task: Task<()>) {
        self._poll = Some(task);
    }

    /// Whether a loop is held.
    #[cfg(test)]
    pub(crate) fn is_polling(&self) -> bool {
        self._poll.is_some()
    }

    #[cfg(test)]
    pub(crate) fn live_lookups(&self) -> usize {
        self.live_lookups
    }

    #[cfg(test)]
    pub(crate) fn claude_polling(&self) -> &ClaudePolling {
        &self.claude_polling
    }

    #[cfg(test)]
    pub(crate) fn set_claude_polling(&mut self, polling: ClaudePolling) {
        self.claude_polling = polling;
    }

    #[cfg(test)]
    pub(crate) fn last_polled_at(&self) -> Option<DateTime<Utc>> {
        self.last_polled_at
    }

    /// Marks a fetch in flight, for a test asserting that `apply` clears it.
    #[cfg(test)]
    pub(crate) fn mark_fetching(&mut self) {
        self.fetching = true;
    }

    /// Stamps the last attempt, for a test driving the throttle.
    #[cfg(test)]
    pub(crate) fn set_last_polled_at(&mut self, at: Option<DateTime<Utc>>) {
        self.last_polled_at = at;
    }

    fn new() -> Self {
        Self::with_host(UsageHost::ThisMachine)
    }

    fn with_host(host: UsageHost) -> Self {
        Self {
            host,
            sources: [
                SourceState::new(AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string())),
                SourceState::new(AgentId::new(project::CODEX_AGENT_ID.to_string())),
            ]
            .into_iter()
            .chain(
                LocalAgent::ALL.map(|agent| {
                    SourceState::new_absent(AgentId::new(agent.agent_id().to_string()))
                }),
            )
            .collect(),
            fetching: false,
            show_progress: false,
            last_polled_at: None,
            claude_polling: ClaudePolling::Reading,
            _poll: None,
            _fetch: None,
            last_switch_attempts: Default::default(),
            read_homes: Default::default(),
            signed_in: Default::default(),
            claude_selected: None,
            claude_selected_at: None,
            claude_unnamed: false,
            claude_rejected: Vec::new(),
            claude_ages: WindowAges::default(),
            _switch: None,
            local_reads: LocalReads::default(),
            cache: None,
            cache_write: None,
            _restore: None,
            heard: Default::default(),
            #[cfg(test)]
            switch_checks: 0,
            claude_generation: 0,
            #[cfg(test)]
            live_lookups: 0,
        }
    }

    /// Whether this build is allowed to read a quota at all.
    ///
    /// Reading one means shelling out to the OS keychain, reading the user's home
    /// directory, calling an HTTP endpoint and spawning a CLI. That is the right
    /// behaviour in the editor and the wrong behaviour underneath a test of
    /// something else: it is real I/O the deterministic scheduler cannot account
    /// for, and it made every test that opens a workspace fail.
    ///
    /// Gated on the feature rather than on `cfg(test)`, because the tests that
    /// were failing live in another crate — `cfg(test)` is only ever set for the
    /// crate under test, so it would not have reached them.
    ///
    /// This crate's own tests stand in every reader themselves and are about
    /// the reading, so they keep it whatever features a crate tested beside
    /// them has switched on.
    const fn may_read_usage() -> bool {
        cfg!(test) || !cfg!(feature = "test-support")
    }

    /// A window gained focus.
    ///
    /// Every indicator in that window reports the same activation, so this is
    /// called once per indicator for one event. The throttle below is what
    /// collapses those into a single request.
    pub(crate) fn window_activated(&mut self, cx: &mut Context<Self>) {
        self.start_polling(PollReason::Activation, cx);
    }

    /// A window lost focus.
    ///
    /// Asks gpui which window is active rather than keeping a set of them here.
    /// A set would go stale: closing a window fires no deactivation — the
    /// observers run from the platform's active-status change alone — so a
    /// window closed while active would leave its id behind for ever and the
    /// application would keep polling on behalf of a window nobody has.
    ///
    /// Moving between two windows keeps polling, because the other one is active
    /// by the time this runs.
    pub(crate) fn window_deactivated(&mut self, cx: &mut Context<Self>) {
        if !Self::should_keep_polling(cx) {
            self._poll = None;
        }
    }

    /// Whether anyone is still looking.
    ///
    /// The single question both the deactivation path and the loop's own tick
    /// ask, so the two cannot drift apart on what "still wanted" means.
    pub(crate) fn should_keep_polling(cx: &App) -> bool {
        cx.active_window().is_some()
    }

    /// A person pressed refresh.
    pub(crate) fn refresh_now(&mut self, cx: &mut Context<Self>) {
        cx.default_global::<KeychainPrompts>().clear();
        // A read already under way answers this press too, so it is shown
        // rather than asked for a second time.
        if self.fetching {
            self.show_progress = true;
            cx.notify();
        }
        self.start_polling(PollReason::Manual, cx);
    }

    /// (Re)starts the interval loop, fetching first unless the ask may be skipped.
    ///
    /// Assigning over `_poll` drops any previous loop, so this can be called
    /// freely — on activation, or after a manual refresh — without stacking
    /// timers.
    fn start_polling(&mut self, reason: PollReason, cx: &mut Context<Self>) {
        if !Self::may_read_usage() || matches!(self.host, UsageHost::Unreachable) {
            return;
        }
        if !self.should_fetch(reason, Utc::now()) {
            // Still ensure a loop exists: it was dropped when the last window lost
            // focus, so without this the numbers would never refresh again.
            if self._poll.is_none() {
                self.restart_timer(cx);
            }
            return;
        }
        self.refresh(reason, cx);
        self.restart_timer(cx);
    }

    /// Whether an ask should become a request.
    ///
    /// Pure, and separate from `refresh`, because this is the decision that keeps
    /// eight indicators from becoming eight requests — and the only part of that
    /// claim provable without a network.
    pub(crate) fn should_fetch(&self, reason: PollReason, now: DateTime<Utc>) -> bool {
        if self.is_fetching() {
            return false;
        }
        if reason == PollReason::Manual {
            return true;
        }
        let Ok(cutoff) = chrono::Duration::from_std(ACTIVATION_MIN_INTERVAL) else {
            return true;
        };
        !self
            .last_polled_at
            .is_some_and(|polled_at| now - polled_at < cutoff)
    }

    /// The interval loop on its own, with no immediate fetch.
    fn restart_timer(&mut self, cx: &mut Context<Self>) {
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                // The backstop for a window closed while active, which fires no
                // deactivation for anyone to notice. An activation starts a
                // fresh loop, so returning here costs nothing but the tick.
                if !cx.update(|cx| Self::should_keep_polling(cx)) {
                    return;
                }
                let carry_on = this
                    .update(cx, |this, cx| {
                        // The countdowns are worked out as the bar is drawn, and
                        // a tick that reads nothing would leave them standing.
                        cx.notify();
                        this.refresh(PollReason::Tick, cx)
                    })
                    .is_ok();
                if !carry_on {
                    return;
                }
            }
        }));
    }

    /// Which agents a refresh should actually ask.
    pub(crate) fn agents_to_fetch(settings: &StatusBarSettings) -> (bool, bool) {
        (settings.claude_usage_button, settings.codex_usage_button)
    }

    /// What a switched-off agent's source becomes instead of a real fetch.
    ///
    /// `Clear`, not `Keep`: it nulls the source's windows along with skipping the
    /// request, releasing the memory the same way an entitlement failure does.
    pub(crate) fn disabled_outcome() -> Outcome {
        Outcome::Clear("switched off in status bar settings".into())
    }

    /// What this read does about Claude.
    pub(crate) fn claude_ask(
        &self,
        claude_on: bool,
        reason: PollReason,
        now: DateTime<Utc>,
    ) -> Option<ClaudeAsk> {
        claude_on.then(|| claude_ask(&self.claude_polling, reason, now))
    }

    /// What a read made now asks, or `None` when there is nothing to ask.
    fn wanted(
        &mut self,
        settings: &StatusBarSettings,
        reason: PollReason,
        now: DateTime<Utc>,
    ) -> Option<Wanted> {
        let (claude_on, codex) = Self::agents_to_fetch(settings);
        let local_shown = LocalAgent::shown(settings);
        let local_due = self.local_reads.take_due(&local_shown, reason, now);
        let claude = self.claude_ask(claude_on, reason, now);
        let asks_claude = matches!(claude, Some(ClaudeAsk::Ask { .. }));
        (asks_claude || codex || !local_shown.is_empty()).then(|| Wanted {
            claude,
            codex,
            local_shown,
            local_due,
            cursor_keychain: settings.cursor_usage_from_keychain,
            cache: self.cache.clone(),
            prompts: KeychainPrompts::default(),
        })
    }

    /// Reads every agent's quota once, concurrently.
    ///
    /// The reads run on the background executor: they spawn `codex`, may shell
    /// out to the keychain, and wait on HTTP, and any one of those blocking
    /// for a moment is a moment the whole UI does not draw.
    fn refresh(&mut self, reason: PollReason, cx: &mut Context<Self>) {
        if self.fetching {
            return;
        }

        let prompts = cx.default_global::<KeychainPrompts>().clone();
        let settings = StatusBarSettings::get_global(cx);
        let Some(mut wanted) = self.wanted(settings, reason, Utc::now()) else {
            // Returning before `fetching` and `last_polled_at` are stamped keeps
            // a read of nothing from counting as an attempt.
            return;
        };

        let Some(target) = self.fetch_target(cx) else {
            return;
        };

        self.show_progress = reason == PollReason::Manual || self.last_polled_at.is_none();
        self.fetching = true;
        // Stamped here rather than on the answer: this is the moment a request
        // goes out, and it is requests the throttle is trying not to duplicate.
        self.last_polled_at = Some(Utc::now());
        cx.notify();

        wanted.prompts = prompts;
        let parts = read_parts(
            target,
            wanted,
            cx.http_client(),
            cx.background_executor().clone(),
        );
        self.apply_parts(parts, cx);
    }

    /// Draws each answer of a read as it arrives, and ends the read after the
    /// last. The read is this task's, so dropping it cancels every part.
    pub(crate) fn apply_parts(
        &mut self,
        parts: impl Stream<Item = Part> + 'static,
        cx: &mut Context<Self>,
    ) {
        let generation = self.claude_generation;
        self._fetch = Some(cx.spawn(async move |this, cx| {
            let mut parts = std::pin::pin!(parts);
            while let Some(part) = parts.next().await {
                let applied = this.update(cx, |this, cx| {
                    if this.overtaken(&part, generation) {
                        return;
                    }
                    let now = Utc::now();
                    if matches!(part, Part::Claude { home: Some(_), .. }) {
                        this.claude_selected_at = Some(cx.background_executor().now());
                    }
                    this.remember(&part, now, cx);
                    this.apply_part(part, now);
                    cx.notify();
                });
                if applied.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.stop_reading();
                this.switch_spent_accounts(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Whether `part`, of a read begun at `generation`, is of an account or a
    /// sign-in Claude's numbers have since moved away from.
    fn overtaken(&self, part: &Part, generation: u64) -> bool {
        let Part::Claude {
            home: Some(home),
            sign_in,
            ..
        } = part
        else {
            return false;
        };
        let index = provider_index(Provider::Claude);
        generation != self.claude_generation
            && !(*home == self.read_homes[index]
                && sign_in.is_some()
                && *sign_in == self.signed_in[index])
    }

    /// Starts saving numbers to `cache`, and shows what it holds until the
    /// reads answer.
    pub(crate) fn attach_cache(&mut self, cache: UsageCache, cx: &mut Context<Self>) {
        if self.speaks_for_another_machine() {
            return;
        }
        self.cache = Some(cache.clone());
        self._restore = Some(cx.spawn(async move |this, cx| {
            let restored = cx
                .background_spawn(async move { cache.restorable(Utc::now()) })
                .await;
            this.update(cx, |this, cx| {
                for saved in restored {
                    if saved.provider == Provider::Claude {
                        this.claude_selected_at = Some(cx.background_executor().now());
                    }
                    this.restore(saved);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows saved numbers, marked as such, where no read has answered.
    fn restore(&mut self, saved: Restored) {
        let index = provider_index(saved.provider);
        match self.heard[index] {
            Heard::Nothing => {}
            Heard::Failure
                if self.read_homes[index] == saved.home
                    && self.signed_in[index]
                        .as_ref()
                        .is_none_or(|held| *held == saved.sign_in) => {}
            Heard::Failure | Heard::Answer => return,
        }
        // So that the first read of this account is not taken for a change of
        // account, which would drop them.
        self.read_homes[index] = saved.home.clone();
        let named = saved.sign_in.names_who();
        self.signed_in[index] = Some(saved.sign_in).filter(|_| named);
        if saved.provider == Provider::Claude {
            self.claude_unnamed = !named;
            self.claude_selected = Some(saved.home);
            self.claude_ages.restored(&saved.windows, &saved.read_at);
        }
        let source = &mut self.sources[index];
        source.windows = saved.windows;
        source.fetched_at = saved.read_at.into_iter().max();
        source
            .reason
            .get_or_insert_with(|| usage_cache::RESTORED_REASON.into());
    }

    /// Writes what `part` changes of the saved numbers.
    fn remember(&mut self, part: &Part, now: DateTime<Utc>, cx: &mut Context<Self>) {
        if let Some((provider, entry)) = usage_cache::change(part, now) {
            self.save(provider, entry, cx);
        }
    }

    /// Saves `provider`'s entry, or deletes it, off this thread.
    fn save(
        &mut self,
        provider: Provider,
        entry: Option<usage_cache::Entry>,
        cx: &mut Context<Self>,
    ) {
        let Some(cache) = self.cache.clone() else {
            return;
        };
        let previous = self.cache_write.take();
        self.cache_write = Some(cx.background_spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            cache.record(provider, entry).log_err();
        }));
    }

    /// Moves off an account that has run out. Asks the other accounts only when
    /// one has, and then not at every tick: a spent account stays so for hours.
    fn switch_spent_accounts(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.switch_checks += 1;
        }
        let now = Utc::now();
        if !matches!(self.host, UsageHost::ThisMachine) {
            return;
        }
        let spent: Vec<_> = [(Provider::Claude, 0), (Provider::Codex, 1)]
            .into_iter()
            .filter(|(_, index)| {
                self.last_switch_attempts[*index].is_none_or(|at| now - at >= SWITCH_INTERVAL)
            })
            .filter_map(|(provider, index)| {
                let source = &self.sources[index];
                let spent = source.reason.is_none()
                    && crate::account_switch::quota(&source.windows)
                        .is_some_and(|quota| quota.exhausted(now));
                spent.then(|| {
                    let home = self.read_homes[index].clone();
                    (provider, index, home, source.windows.clone())
                })
            })
            .collect();
        if spent.is_empty() {
            return;
        }
        let http_client = cx.http_client();
        let executor = cx.background_executor().clone();
        let prompts = cx.default_global::<KeychainPrompts>().clone();
        self._switch = Some(cx.spawn(async move |this, cx| {
            for (provider, index, home, windows) in spent {
                match crate::account_switch::may_switch(provider, &executor).await {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        log::warn!("switching accounts failed: {error:#}");
                        continue;
                    }
                }
                let noted = this.update(cx, |this, _| {
                    this.last_switch_attempts[index] = Some(now);
                });
                if noted.is_err() {
                    return;
                }
                let switched = crate::account_switch::switch_if_spent(
                    provider,
                    home,
                    windows,
                    prompts.clone(),
                    http_client.clone(),
                    executor.clone(),
                    now,
                )
                .await;
                match switched {
                    Ok(Some(switched)) => {
                        cx.update(|cx| announce_switch(&switched, cx));
                        this.update(cx, |this, cx| {
                            this.read_switched_account(switched.provider, cx)
                        })
                        .ok();
                    }
                    Ok(None) => {}
                    Err(error) => log::warn!("switching accounts failed: {error:#}"),
                }
            }
        }));
    }

    /// Reads afresh after Zode itself moved `provider` to another account.
    pub(crate) fn read_switched_account(&mut self, provider: Provider, cx: &mut Context<Self>) {
        if provider == Provider::Claude {
            self.read_new_account(cx);
            return;
        }
        // What is known about Claude's account still holds.
        self.last_switch_attempts[provider_index(provider)] = None;
        self._fetch = None;
        self.stop_reading();
        if Self::may_read_usage() && !matches!(self.host, UsageHost::Unreachable) {
            self.refresh(PollReason::Tick, cx);
            self.restart_timer(cx);
        }
    }

    /// Reads afresh after another account was chosen: how long to leave the one
    /// before alone says nothing about this one.
    pub(crate) fn read_new_account(&mut self, cx: &mut Context<Self>) {
        self.claude_polling = ClaudePolling::Reading;
        self.last_switch_attempts = Default::default();
        self.claude_selected = None;
        self.claude_rejected.clear();
        self.claude_generation += 1;
        // One under way is about the account before, and so is a load of the
        // saved numbers.
        self._fetch = None;
        self._restore = None;
        self.stop_reading();
        // Not `refresh_now`: Zode gets here by itself too.
        self.start_polling(PollReason::Manual, cx);
    }

    /// Drops the numbers of an account that is no longer the one read, so that
    /// a read that then fails does not leave them standing for the new one.
    fn note_home(&mut self, provider: Provider, home: Option<Option<PathBuf>>, now: DateTime<Utc>) {
        let index = provider_index(provider);
        let Some(home) = home.filter(|home| *home != self.read_homes[index]) else {
            return;
        };
        self.read_homes[index] = home;
        self.drop_numbers(provider, "another account is in use now", now);
    }

    /// As [`Self::note_home`], for another sign-in under the same home: a
    /// `/login`, after which the numbers held are of whoever was there before.
    fn note_sign_in(&mut self, provider: Provider, sign_in: &SignIn, now: DateTime<Utc>) {
        let held = &self.signed_in[provider_index(provider)];
        // One that cannot be told says nothing: the file that names it may be
        // half written.
        if sign_in.names_who() && held.as_ref().is_some_and(|held| held != sign_in) {
            self.drop_numbers(provider, "another account is signed in now", now);
        }
    }

    fn drop_numbers(&mut self, provider: Provider, reason: &'static str, now: DateTime<Utc>) {
        let index = provider_index(provider);
        self.signed_in[index] = None;
        if provider == Provider::Claude {
            self.claude_ages.clear();
            self.claude_unnamed = false;
            self.claude_rejected.clear();
            self.claude_generation += 1;
        }
        self.sources[index].apply(Outcome::Clear(reason.into()), now);
    }

    /// Settles whose numbers a source holds before `outcome` is folded into it.
    fn note_read(
        &mut self,
        provider: Provider,
        home: Option<Option<PathBuf>>,
        sign_in: Option<SignIn>,
        outcome: &Outcome,
        now: DateTime<Utc>,
    ) {
        if provider == Provider::Claude {
            if let Some(home) = &home {
                self.claude_selected = Some(home.clone());
            }
            match outcome {
                Outcome::Keep(_) => self.claude_ages.doubt(),
                _ => self.claude_ages.clear(),
            }
            // A read settles who is signed in, for the tabs passed over too.
            self.claude_rejected.clear();
        }
        self.note_home(provider, home, now);
        if let Some(sign_in) = &sign_in {
            self.note_sign_in(provider, sign_in, now);
        }
        let index = provider_index(provider);
        if provider == Provider::Claude {
            match outcome {
                Outcome::Windows(_) => {
                    self.claude_unnamed = !sign_in.as_ref().is_some_and(SignIn::names_who);
                }
                Outcome::Clear(_) | Outcome::Absent => self.claude_unnamed = false,
                Outcome::Keep(_) => {}
            }
        }
        match outcome {
            Outcome::Windows(_) => self.signed_in[index] = sign_in.filter(SignIn::names_who),
            Outcome::Clear(_) | Outcome::Absent => self.signed_in[index] = None,
            Outcome::Keep(_) => {}
        }
    }

    /// Folds one agent's answer into its source, whose account is settled
    /// first. It says nothing about whether a read is over.
    pub(crate) fn apply_part(&mut self, part: Part, now: DateTime<Utc>) {
        match part {
            Part::Claude {
                outcome,
                answer,
                home,
                sign_in,
            } => {
                self.note_read(Provider::Claude, home, sign_in, &outcome, now);
                self.heard[provider_index(Provider::Claude)].note(&outcome);
                self.sources[provider_index(Provider::Claude)].apply(outcome, now);
                if let Some(answer) = &answer {
                    self.record_claude_answer(answer, now, jitter());
                }
            }
            Part::Codex {
                outcome,
                home,
                sign_in,
            } => {
                self.note_read(Provider::Codex, home, sign_in, &outcome, now);
                self.heard[provider_index(Provider::Codex)].note(&outcome);
                self.sources[provider_index(Provider::Codex)].apply(outcome, now);
            }
            Part::Local(agent, outcome) => self.apply_local(agent, outcome, now),
        }
    }

    /// Merges the numbers a running session reported into Claude's, when that
    /// session is under the account in use. The polling is left as it is.
    pub(crate) fn take_live_claude(
        &mut self,
        reported: Vec<UsageWindow>,
        account_home: Option<PathBuf>,
        launched_as: Option<SignIn>,
        cx: &mut Context<Self>,
    ) {
        let Some(lookup) = self.live_lookup(&reported, &account_home, launched_as.clone(), cx)
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let found = lookup.await;
            this.update(cx, |this, cx| {
                this.apply_live_claude(reported, launched_as, found, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Finds, off this thread, whose account is in use. `None` for a report
    /// that changes nothing whatever the answer, which costs no read of the
    /// disk: a session repeats itself many times a second.
    pub(crate) fn live_lookup(
        &mut self,
        reported: &[UsageWindow],
        account_home: &Option<PathBuf>,
        launched_as: Option<SignIn>,
        cx: &mut Context<Self>,
    ) -> Option<Task<LiveLookup>> {
        let index = provider_index(Provider::Claude);
        let launched_as = launched_as.filter(SignIn::names_who)?;
        let cache = self.cache.clone()?;
        let now = cx.background_executor().now();
        let lately = |at: Instant| now.saturating_duration_since(at) < SELECTION_AGE;
        if self.claude_selected_at.is_some_and(lately)
            && self
                .claude_selected
                .as_ref()
                .is_some_and(|selected| selected != account_home)
            || self
                .claude_rejected
                .iter()
                .any(|(rejected, at)| *rejected == launched_as && lately(*at))
        {
            return None;
        }
        if self.read_homes[index] == *account_home
            && self.signed_in[index]
                .as_ref()
                .is_none_or(|held| *held == launched_as)
        {
            let mut windows = self.sources[index].windows.clone();
            if live_claude::merge(&mut windows, reported).is_empty() {
                return None;
            }
        }
        #[cfg(test)]
        {
            self.live_lookups += 1;
        }
        let generation = self.claude_generation;
        let account_home = account_home.clone();
        Some(cx.background_spawn(async move {
            let found = cache.selected_home(Provider::Claude).map(|selected| {
                let signed_in = (selected == account_home)
                    .then(|| cache.sign_in(Provider::Claude, selected.as_deref()));
                (selected, signed_in)
            });
            LiveLookup { generation, found }
        }))
    }

    pub(crate) fn apply_live_claude(
        &mut self,
        reported: Vec<UsageWindow>,
        launched_as: Option<SignIn>,
        lookup: LiveLookup,
        cx: &mut Context<Self>,
    ) {
        let index = provider_index(Provider::Claude);
        if lookup.generation != self.claude_generation {
            return;
        }
        let (selected, signed_in) = match lookup.found {
            Ok(found) => found,
            Err(error) => {
                log::warn!("agent usage: a live report is passed over: {error:#}");
                return;
            }
        };
        self.claude_selected = Some(selected.clone());
        self.claude_selected_at = Some(cx.background_executor().now());
        // `None` where the tab's account is not the selected one.
        let Some(signed_in) = signed_in.filter(SignIn::names_who) else {
            return;
        };
        let now = Utc::now();
        // Chosen or signed in and not read yet: what is shown is another's.
        let held = self.claude_generation;
        self.note_home(Provider::Claude, Some(selected), now);
        self.note_sign_in(Provider::Claude, &signed_in, now);
        if self.claude_generation != held {
            cx.notify();
        }
        // A tab started under another sign-in goes on reporting its numbers.
        if launched_as.as_ref() != Some(&signed_in) {
            if let Some(launched_as) = launched_as {
                let now = cx.background_executor().now();
                self.claude_rejected.retain(|(rejected, at)| {
                    *rejected != launched_as && now.saturating_duration_since(*at) < SELECTION_AGE
                });
                self.claude_rejected.push((launched_as, now));
            }
            return;
        }
        let source = &mut self.sources[index];
        let taken = live_claude::merge(&mut source.windows, &reported);
        if taken.is_empty() {
            return;
        }
        for kind in taken {
            self.claude_ages.reported(kind, now);
        }
        // A window the report leaves out, or only repeats, is as old as it was.
        let read_at = *source.fetched_at.get_or_insert(now);
        if self.claude_ages.all_reported(&source.windows) {
            source.reason = None;
        }
        source.absent = false;
        // A read begun before this is of whoever it names, not of who was held.
        if self.signed_in[index].as_ref() != Some(&signed_in) {
            self.signed_in[index] = Some(signed_in.clone());
            self.claude_generation += 1;
        }
        self.heard[index] = Heard::Answer;
        let (ages, unnamed) = (&self.claude_ages, self.claude_unnamed);
        let entry = usage_cache::Entry::aged(
            signed_in,
            source
                .windows
                .iter()
                .filter(|window| !unnamed || ages.from_report(window))
                .map(|window| (window, ages.read_at(window).unwrap_or(read_at))),
            now,
        );
        self.save(Provider::Claude, entry, cx);
        cx.notify();
    }

    /// Sets Claude's pace from its answer, and says so when it changes.
    pub(crate) fn record_claude_answer(
        &mut self,
        answer: &Result<Vec<UsageWindow>, claude::Unavailable>,
        now: DateTime<Utc>,
        jitter: f64,
    ) {
        let next = next_claude_polling(&self.claude_polling, answer, now, jitter);
        if let Some((level, line)) = claude_polling_change(&self.claude_polling, &next, now) {
            log::log!(level, "{line}");
        }
        self.claude_polling = next;
    }

    /// Both providers' answers at once, ending the read: how a test puts the
    /// store in a state.
    #[cfg(test)]
    pub(crate) fn apply(&mut self, claude: Outcome, codex: Outcome, now: DateTime<Utc>) {
        self.stop_reading();
        self.sources[0].apply(claude, now);
        self.sources[1].apply(codex, now);
    }

    fn stop_reading(&mut self) {
        self.fetching = false;
        self.show_progress = false;
    }

    /// Folds one local-only agent's outcome into its source.
    pub(crate) fn apply_local(&mut self, agent: LocalAgent, outcome: Outcome, now: DateTime<Utc>) {
        if let Some(source) = self
            .sources
            .iter_mut()
            .find(|source| source.agent.as_ref() == agent.agent_id())
        {
            source.apply(outcome, now);
        }
    }

    /// Whether a read is in flight, which holds back another.
    pub(crate) fn is_fetching(&self) -> bool {
        self.fetching
    }

    /// Whether the indicator and the panel show a read as under way.
    pub(crate) fn is_spinning(&self) -> bool {
        self.fetching && self.show_progress
    }

    /// The state as it stands, for the indicator and the panel to render.
    pub(crate) fn source_states(&self) -> Vec<SourceState> {
        self.sources.clone()
    }
}

/// Reads this machine's quota afresh after the user chose another account. Does
/// nothing when no usage is shown.
pub fn account_changed(cx: &mut App) {
    let Some(store) = cx.try_global::<GlobalAgentUsageStore>() else {
        return;
    };
    let store = store.0.clone();
    store.update(cx, |store, cx| store.read_new_account(cx));
}

/// Takes Claude's numbers from the status line of a session that runs under the
/// account whose home is `account_home`, `None` for the CLI's own sign-in. Does
/// nothing when no usage is shown, or Claude's is switched off.
pub fn claude_status_line(
    report: &[u8],
    account_home: Option<PathBuf>,
    sign_in: Option<&SignIn>,
    cx: &mut App,
) {
    if !StatusBarSettings::get_global(cx).claude_usage_button {
        return;
    }
    let Some(store) = cx.try_global::<GlobalAgentUsageStore>() else {
        return;
    };
    let store = store.0.clone();
    let reported = live_claude::parse_status_line(report, Utc::now());
    if !reported.is_empty() {
        let sign_in = sign_in.cloned();
        store.update(cx, |store, cx| {
            store.take_live_claude(reported, account_home, sign_in, cx)
        });
    }
}

/// Who is signed into the Claude account a launch is about to run under, to be
/// handed back with each report of that launch. `None` where it cannot be
/// told, or nothing is shown to report to.
pub fn claude_sign_in(account_home: Option<PathBuf>, cx: &App) -> Task<Option<SignIn>> {
    let cache = cx
        .try_global::<GlobalAgentUsageStore>()
        .and_then(|store| store.0.read(cx).cache.clone());
    cx.background_spawn(async move {
        Some(cache?.sign_in(Provider::Claude, account_home.as_deref())).filter(SignIn::names_who)
    })
}

/// Stands in a store that reads no quota of its own and keeps everything under
/// `directory`, and gives what reads Claude's percentages from it: for the
/// tests of another crate that feeds it.
#[cfg(any(test, feature = "test-support"))]
pub fn install_unread_store(
    directory: &std::path::Path,
    cx: &mut App,
) -> impl Fn(&App) -> Vec<u8> + use<> {
    let cache = UsageCache::under(directory);
    let store = cx.new(|_| {
        let mut store = AgentUsageStore::new();
        store.cache = Some(cache);
        store
    });
    cx.set_global(GlobalAgentUsageStore(store.clone()));
    move |cx| {
        let windows = &store.read(cx).sources[provider_index(Provider::Claude)].windows;
        windows.iter().map(|window| window.percent).collect()
    }
}

/// Finds an account a session that ran out under the one at `spent_home` can
/// go on under. See [`crate::account_switch::account_with_room`].
pub fn account_with_room(
    provider: Provider,
    spent_home: Option<std::path::PathBuf>,
    cx: &App,
) -> gpui::Task<anyhow::Result<Option<crate::AccountWithRoom>>> {
    let http_client = cx.http_client();
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        // Made here when nothing has polled yet, so it is remembered all the same.
        let prompts = cx.update(|cx| cx.default_global::<KeychainPrompts>().clone());
        let (found, switched) = crate::account_switch::account_with_room(
            provider,
            spent_home,
            prompts,
            http_client,
            executor,
            Utc::now(),
        )
        .await?;
        if let Some(switched) = switched {
            cx.update(|cx| {
                announce_switch(&switched, cx);
                if let Some(store) = cx.try_global::<GlobalAgentUsageStore>() {
                    let store = store.0.clone();
                    store.update(cx, |store, cx| {
                        store.read_switched_account(switched.provider, cx)
                    });
                }
            });
        }
        Ok(found)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex;
    #[cfg(unix)]
    use futures::FutureExt as _;
    use futures::channel::mpsc;

    fn seconds(count: i64) -> chrono::Duration {
        chrono::Duration::seconds(count)
    }

    fn rate_limited(
        retry_after: Option<Duration>,
    ) -> Result<Vec<UsageWindow>, claude::Unavailable> {
        Err(claude::Unavailable::RateLimited { retry_after })
    }

    /// The server's own wait is honoured: no read before it is up, the first
    /// tick after it reads again.
    #[test]
    fn a_rate_limit_waits_as_long_as_the_server_asked() {
        let now = Utc::now();
        let polling = next_claude_polling(
            &ClaudePolling::Reading,
            &rate_limited(Some(Duration::from_secs(300))),
            now,
            0.5,
        );
        assert_eq!(
            polling,
            ClaudePolling::BackingOff {
                refusals: 1,
                until: now + seconds(300)
            }
        );
        for reason in [PollReason::Tick, PollReason::Activation] {
            assert_eq!(
                claude_ask(&polling, reason, now + seconds(299)),
                ClaudeAsk::Skip
            );
            assert_eq!(
                claude_ask(&polling, reason, now + seconds(300)),
                ClaudeAsk::Ask { refused: None }
            );
        }
        assert_eq!(
            claude_ask(&polling, PollReason::Manual, now),
            ClaudeAsk::Ask { refused: None },
            "a person pressing refresh is never held back"
        );
    }

    #[test]
    fn a_retry_after_of_zero_backs_off_as_if_no_wait_were_named() {
        assert_eq!(
            rate_limit_wait(1, Some(Duration::ZERO), 0.0),
            rate_limit_wait(1, None, 0.0),
            "\"ask again now\" while refusing is no wait at all: the next tick would be refused too"
        );
    }

    #[test]
    fn a_rate_limit_with_no_wait_named_doubles_up_to_a_cap() {
        assert_eq!(rate_limit_wait(1, None, 0.0), Duration::from_secs(120));
        assert_eq!(rate_limit_wait(2, None, 0.0), Duration::from_secs(240));
        assert_eq!(rate_limit_wait(40, None, 0.0), RATE_LIMIT_WAIT_CAP);
        assert_eq!(
            rate_limit_wait(1, Some(Duration::from_secs(24 * 3600)), 0.0),
            RATE_LIMIT_WAIT_CAP,
            "a day-long Retry-After is capped"
        );

        let jittered = rate_limit_wait(3, None, 0.999);
        assert!(jittered < Duration::from_secs(480) && jittered >= Duration::from_secs(360));

        let now = Utc::now();
        let first = next_claude_polling(&ClaudePolling::Reading, &rate_limited(None), now, 0.0);
        let second = next_claude_polling(&first, &rate_limited(None), now, 0.0);
        assert_eq!(
            second,
            ClaudePolling::BackingOff {
                refusals: 2,
                until: now + seconds(240)
            },
            "a second refusal in a row waits longer"
        );
    }

    /// A 401 stops the reads that would only repeat it. The keychain is still
    /// read, so a new sign-in is picked up; a person pressing refresh asks the
    /// endpoint again whatever the token.
    #[test]
    fn a_refused_sign_in_stops_reading_until_it_changes_or_a_person_asks() {
        let now = Utc::now();
        let token = claude::TokenFingerprint::of("fake-token");
        let polling = next_claude_polling(
            &ClaudePolling::Reading,
            &Err(claude::Unavailable::Unauthorized(token)),
            now,
            0.0,
        );
        assert_eq!(polling, ClaudePolling::Halted(token));
        for reason in [PollReason::Tick, PollReason::Activation] {
            assert_eq!(
                claude_ask(&polling, reason, now + seconds(3600)),
                ClaudeAsk::Ask {
                    refused: Some(token)
                }
            );
        }
        assert_eq!(
            claude_ask(&polling, PollReason::Manual, now),
            ClaudeAsk::Ask { refused: None }
        );
        assert_eq!(
            next_claude_polling(&polling, &Ok(Vec::new()), now, 0.0),
            ClaudePolling::Reading
        );
    }

    #[test]
    fn a_sign_in_not_given_is_left_to_the_keychain_s_memory() {
        let now = Utc::now();
        let polling = next_claude_polling(
            &ClaudePolling::Reading,
            &Err(claude::Unavailable::CredentialsUnanswered),
            now,
            0.0,
        );
        assert_eq!(polling, ClaudePolling::Unanswered);
        // The read goes ahead as far as `KeychainPrompts`, which holds it back
        // until the sign-in changes or a person asks.
        for reason in [PollReason::Tick, PollReason::Activation] {
            assert_eq!(
                claude_ask(&polling, reason, now),
                ClaudeAsk::Ask { refused: None }
            );
        }
    }

    /// One line when the pace changes, none while it holds.
    #[test]
    fn the_pace_is_logged_once_per_change() {
        let now = Utc::now();
        let token = claude::TokenFingerprint::of("fake-token");
        let backing_off = ClaudePolling::BackingOff {
            refusals: 1,
            until: now + seconds(120),
        };
        let later = ClaudePolling::BackingOff {
            refusals: 2,
            until: now + seconds(240),
        };
        let blink = ClaudePolling::Failing(claude::Unavailable::Request("blink".into()));
        let other = ClaudePolling::Failing(claude::Unavailable::Request("down".into()));

        let level = |previous: &ClaudePolling, next: &ClaudePolling| {
            claude_polling_change(previous, next, now).map(|(level, _)| level)
        };
        assert_eq!(
            level(&ClaudePolling::Reading, &ClaudePolling::Reading),
            None
        );
        assert_eq!(
            level(&ClaudePolling::Reading, &backing_off),
            Some(log::Level::Warn)
        );
        assert_eq!(level(&backing_off, &later), None);
        assert_eq!(
            level(&later, &ClaudePolling::Reading),
            Some(log::Level::Info)
        );
        assert_eq!(level(&blink, &blink), None);
        assert_eq!(level(&blink, &other), Some(log::Level::Warn));
        assert_eq!(
            level(&ClaudePolling::Reading, &ClaudePolling::Halted(token)),
            Some(log::Level::Warn)
        );
        assert_eq!(
            level(&ClaudePolling::Halted(token), &ClaudePolling::Halted(token)),
            None
        );
    }

    /// The store holds the pace between reads: a refusal skips the next tick.
    #[test]
    fn the_store_skips_claude_while_backing_off() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        assert_eq!(
            store.claude_ask(true, PollReason::Tick, now),
            Some(ClaudeAsk::Ask { refused: None })
        );

        store.record_claude_answer(&rate_limited(None), now, 0.0);

        assert_eq!(
            store.claude_ask(true, PollReason::Tick, now + seconds(60)),
            Some(ClaudeAsk::Skip)
        );
        assert_eq!(store.claude_ask(false, PollReason::Tick, now), None);
    }

    fn store_with(last_polled_at: Option<DateTime<Utc>>, fetching: bool) -> AgentUsageStore {
        let mut store = AgentUsageStore::new();
        store.last_polled_at = last_polled_at;
        store.fetching = fetching;
        store
    }

    /// The whole point of the store: a window full of workspaces is one request.
    ///
    /// Eight indicators each report the same window's activation. The first ask
    /// becomes a request and stamps the attempt; the other seven land inside the
    /// throttle and must not.
    #[test]
    fn one_window_of_eight_indicators_asks_once() {
        let now = Utc::now();
        let mut store = store_with(None, false);

        assert!(
            store.should_fetch(PollReason::Activation, now),
            "the first activation of a session has nothing on screen to trust"
        );

        // What `refresh` stamps when it lets a request out.
        store.last_polled_at = Some(now);

        for indicator in 2..=8 {
            assert!(
                !store.should_fetch(PollReason::Activation, now),
                "indicator {indicator} in the same window must not become a second request"
            );
        }
    }

    #[test]
    fn a_fetch_in_flight_blocks_every_reason() {
        let now = Utc::now();
        let store = store_with(None, true);

        assert!(!store.should_fetch(PollReason::Activation, now));
        assert!(
            !store.should_fetch(PollReason::Manual, now),
            "two requests for one intention is the shape of a queue"
        );
    }

    #[test]
    fn a_person_is_never_throttled() {
        let now = Utc::now();
        let store = store_with(Some(now), false);

        assert!(
            !store.should_fetch(PollReason::Activation, now),
            "a fresh attempt makes regaining focus skippable"
        );
        assert!(
            store.should_fetch(PollReason::Manual, now),
            "the whole point of pressing refresh is to distrust what is on screen"
        );
    }

    /// The loop is held while a window is active and dropped when none is.
    ///
    /// Asked of gpui rather than of a set kept here, because closing a window
    /// fires no deactivation: a set would keep the dead id and this application
    /// would poll for ever on behalf of a window nobody has.
    #[gpui::test]
    fn the_loop_is_held_only_while_a_window_is_active(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| AgentUsageStore::test_new());
        let (_root, cx) = cx.add_window_view(|_, _| gpui::Empty);
        // The harness opens a window without focusing it; the platform does that
        // for itself.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        store.update(cx, |store, cx| {
            store.plant_poll_task(cx.background_executor().spawn(async {}));
            assert!(
                AgentUsageStore::should_keep_polling(cx),
                "a window is open and active"
            );
            store.window_deactivated(cx);
            assert!(
                store.is_polling(),
                "one indicator reporting its window must not stop a loop the \
                 application still wants"
            );
        });

        cx.deactivate_window();

        store.update(cx, |store, cx| {
            assert!(
                !AgentUsageStore::should_keep_polling(cx),
                "nothing is active now"
            );
            store.window_deactivated(cx);
            assert!(
                !store.is_polling(),
                "with no window active the loop must go, or it polls at a machine \
                 nobody is sitting at"
            );
        });
    }

    #[test]
    fn the_throttle_lapses_after_the_interval() {
        let now = Utc::now();
        let store = store_with(Some(now), false);

        let just_inside = now + chrono::Duration::seconds(29);
        let just_outside = now + chrono::Duration::seconds(31);

        assert!(!store.should_fetch(PollReason::Activation, just_inside));
        assert!(store.should_fetch(PollReason::Activation, just_outside));
    }

    fn a_window(percent: u8) -> crate::UsageWindow {
        crate::UsageWindow {
            percent,
            resets_at: None,
            label: None,
            kind: crate::WindowKind::Session,
        }
    }

    /// Every answer of one read, however they were ordered.
    #[derive(Default)]
    struct Answers {
        claude: Option<Outcome>,
        codex: Option<Outcome>,
        local: Vec<(LocalAgent, Outcome)>,
    }

    /// Reads all there is to read from `target`, and collects the answers.
    async fn read_all(target: FetchTarget, cx: &mut gpui::TestAppContext) -> Answers {
        let wanted = Wanted {
            claude: Some(ClaudeAsk::Ask { refused: None }),
            codex: true,
            local_shown: LocalAgent::ALL.to_vec(),
            local_due: LocalAgent::ALL.to_vec(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
        };
        let http_client = http_client::FakeHttpClient::with_404_response();
        let parts = read_parts(target, wanted, http_client, cx.executor())
            .collect::<Vec<_>>()
            .await;
        let mut answers = Answers::default();
        for part in parts {
            match part {
                Part::Claude { outcome, .. } => {
                    assert_eq!(answers.claude.replace(outcome), None, "Claude answers once");
                }
                Part::Codex { outcome, .. } => {
                    assert_eq!(answers.codex.replace(outcome), None, "Codex answers once");
                }
                Part::Local(agent, outcome) => answers.local.push((agent, outcome)),
            }
        }
        answers
            .local
            .sort_by_key(|(agent, _)| LocalAgent::ALL.iter().position(|known| known == agent));
        answers
    }

    /// Another machine's local-only agents are never read from this one.
    fn assert_local_agents_are_absent(answers: &Answers) {
        assert_eq!(
            answers.local,
            LocalAgent::ALL
                .into_iter()
                .map(|agent| (agent, Outcome::Absent))
                .collect::<Vec<_>>()
        );
    }

    /// A local-only agent stays out of sight until it has something to say,
    /// and goes again when it is not set up any more; Claude and Codex are
    /// untouched either way.
    #[test]
    fn a_local_agent_appears_with_its_answer_and_leaves_when_absent() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        let copilot = |store: &AgentUsageStore| {
            store
                .source_states()
                .into_iter()
                .find(|source| source.agent.as_ref() == project::COPILOT_AGENT_ID)
                .expect("a Copilot source")
        };
        assert!(copilot(&store).absent, "absent before the first answer");

        store.apply_local(
            LocalAgent::Copilot,
            Outcome::Windows(vec![a_window(12)]),
            now,
        );
        let shown = copilot(&store);
        assert!(!shown.absent);
        assert_eq!(shown.windows, vec![a_window(12)]);

        store.apply_local(LocalAgent::Copilot, Outcome::Keep("blink".into()), now);
        assert_eq!(
            copilot(&store).windows,
            vec![a_window(12)],
            "a blink keeps the numbers"
        );

        store.apply_local(LocalAgent::Copilot, Outcome::Absent, now);
        let gone = copilot(&store);
        assert!(gone.absent && gone.windows.is_empty() && gone.reason.is_none());
        assert!(!store.source_at(0).absent && !store.source_at(1).absent);
    }

    #[test]
    fn numbers_do_not_outlive_the_account_they_are_of() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        let full = || Outcome::Windows(vec![a_window(100)]);
        let work = Some(PathBuf::from("/accounts/work"));

        store.note_home(Provider::Claude, Some(None), now);
        store.note_home(Provider::Codex, Some(None), now);
        store.apply(full(), full(), now);
        store.note_home(Provider::Claude, None, now);
        store.note_home(Provider::Codex, Some(None), now);
        assert_eq!(
            store.source_at(0).windows.len(),
            1,
            "not read is not changed"
        );

        store.note_home(Provider::Claude, Some(work.clone()), now);
        store.note_home(Provider::Codex, Some(None), now);
        assert!(store.source_at(0).windows.is_empty());
        assert_eq!(store.read_homes[0], work);
        assert_eq!(store.source_at(1).windows.len(), 1);
    }

    struct RemoteRig {
        project: Entity<Project>,
        host_name: String,
        _server: Entity<()>,
    }

    async fn remote_project(
        cx: &mut gpui::TestAppContext,
        server_cx: &mut gpui::TestAppContext,
    ) -> RemoteRig {
        let fs = fs::FakeFs::new(cx.executor());
        let (project, server) = Project::test_remote(fs, cx, server_cx).await;
        let host_name = project.read_with(cx, |project, cx| {
            project
                .remote_connection_options(cx)
                .expect("a remote project has connection options")
                .display_name()
        });
        RemoteRig {
            project,
            host_name,
            _server: server,
        }
    }

    async fn local_project(cx: &mut gpui::TestAppContext) -> Entity<Project> {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                let settings_store = settings::SettingsStore::test(cx);
                cx.set_global(settings_store);
            }
        });
        let fs = fs::FakeFs::new(cx.executor());
        Project::test(fs, [], cx).await
    }

    /// The account a remote project's agents spend is its host's, so its
    /// numbers live in a store of their own, and neither store's answer
    /// reaches the other.
    #[gpui::test]
    async fn a_remote_project_s_store_is_its_host_s_and_independent_of_this_machine_s(
        cx: &mut gpui::TestAppContext,
        server_cx: &mut gpui::TestAppContext,
    ) {
        let remote = remote_project(cx, server_cx).await;
        let local = local_project(cx).await;

        let remote_store = cx.update(|cx| AgentUsageStore::for_project(&remote.project, cx));
        let local_store = cx.update(|cx| AgentUsageStore::for_project(&local, cx));
        let this_machine = cx.update(|cx| AgentUsageStore::global(cx));

        assert_eq!(local_store.entity_id(), this_machine.entity_id());
        assert_ne!(
            remote_store.entity_id(),
            local_store.entity_id(),
            "a remote project must never read this machine's account"
        );
        assert_eq!(
            cx.update(|cx| AgentUsageStore::for_project(&remote.project, cx))
                .entity_id(),
            remote_store.entity_id(),
            "one store per host, however often it is asked for"
        );
        remote_store.read_with(cx, |store, _| {
            assert_eq!(
                store.host_label().as_ref().map(SharedString::as_str),
                Some(remote.host_name.as_str())
            );
        });

        let now = Utc::now();
        remote_store.update(cx, |store, _| {
            store.apply(
                Outcome::Windows(vec![a_window(71)]),
                Outcome::Keep("unchanged".into()),
                now,
            );
        });
        local_store.update(cx, |store, _| {
            store.apply(
                Outcome::Windows(vec![a_window(4)]),
                Outcome::Keep("unchanged".into()),
                now,
            );
        });

        remote_store.read_with(cx, |store, _| {
            assert_eq!(store.source_at(0).windows, vec![a_window(71)]);
        });
        local_store.read_with(cx, |store, _| {
            assert_eq!(store.source_at(0).windows, vec![a_window(4)]);
        });
    }

    /// A host with no connected project to ask through says so, rather than
    /// reading anything here.
    #[gpui::test]
    async fn a_host_with_no_connection_is_unavailable_for_this_connection(
        cx: &mut gpui::TestAppContext,
        server_cx: &mut gpui::TestAppContext,
    ) {
        let remote = remote_project(cx, server_cx).await;
        let store = cx.update(|cx| AgentUsageStore::for_project(&remote.project, cx));
        let remote_client = remote.project.read_with(cx, |project, _| {
            project
                .remote_client()
                .expect("a remote project has a remote client")
        });
        remote_client.update(cx, |remote_client, cx| {
            remote_client.force_server_not_running(cx)
        });

        let target = store.update(cx, |store, cx| store.fetch_target(cx));
        assert!(
            matches!(target, Some(FetchTarget::NoConnection)),
            "a disconnected host is asked through nothing"
        );

        let outcomes = read_all(FetchTarget::NoConnection, cx).await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude, outcomes.codex);
        assert_eq!(
            outcomes,
            (
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
            )
        );
    }

    /// A host whose command cannot be built is unavailable, and nothing is
    /// read in its place.
    #[gpui::test]
    async fn a_host_that_cannot_be_built_reads_nothing_here(cx: &mut gpui::TestAppContext) {
        let outcomes = read_all(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                host: Task::ready(Err(anyhow::anyhow!("Ubuntu-22.04 is not connected"))),
            },
            cx,
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude, outcomes.codex);
        assert_eq!(
            outcomes,
            (
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
            )
        );
    }

    /// The not-signed-in reasons name the host, so a reader can tell which
    /// machine to sign in on.
    #[gpui::test]
    async fn a_host_that_is_signed_out_is_named(cx: &mut gpui::TestAppContext) {
        let disconnected: Arc<dyn CommandHost> =
            Arc::new(crate::test_support::RecordingHost::disconnected());
        let outcomes = read_all(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                host: Task::ready(Ok(disconnected)),
            },
            cx,
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude, outcomes.codex);
        assert_eq!(
            outcomes,
            (
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
            ),
            "a host that could not run the read is unavailable, not signed out"
        );

        assert_eq!(
            Outcome::from_claude(
                Err(claude::Unavailable::NoCredentials),
                Some("Ubuntu-22.04")
            ),
            Outcome::Clear("not signed in on Ubuntu-22.04".into())
        );
        assert_eq!(
            Outcome::from_codex(Err(codex::Unavailable::NotInstalled), Some("Ubuntu-22.04")),
            Outcome::Clear("codex CLI not installed on Ubuntu-22.04".into())
        );
        assert_eq!(
            Outcome::from_claude(Err(claude::Unavailable::NoCredentials), None),
            Outcome::Clear("no Claude Code sign-in was found on this machine".into()),
            "this machine's wording is unchanged"
        );
    }

    /// A guest's agents run on the guest's own machine, so a collaborator's
    /// project reads this machine's account, as it always has.
    #[gpui::test]
    async fn a_collaborator_s_project_reads_this_machine_s_account(cx: &mut gpui::TestAppContext) {
        let project = local_project(cx).await;
        project.update(cx, |project, _| project.mark_as_collab_for_testing());

        let store = cx.update(|cx| AgentUsageStore::for_project(&project, cx));

        assert_eq!(
            store.entity_id(),
            cx.update(|cx| AgentUsageStore::global(cx)).entity_id()
        );
    }

    #[gpui::test]
    fn an_automatic_codex_switch_leaves_claude_as_it_was(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        switch_every_usage_off(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let waiting = ClaudePolling::BackingOff {
            refusals: 2,
            until: Utc::now() + seconds(600),
        };
        let polling = |provider, cx: &mut gpui::TestAppContext| {
            store.update(cx, |store, cx| {
                store.set_claude_polling(waiting.clone());
                store.read_switched_account(provider, cx);
                store.claude_polling().clone()
            })
        };

        assert_eq!(polling(Provider::Codex, cx), waiting);
        assert_eq!(polling(Provider::Claude, cx), ClaudePolling::Reading);
    }

    /// Choosing an account is another keychain item, and no press of refresh.
    #[gpui::test]
    async fn only_refresh_has_the_keychain_asked_again(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        switch_every_usage_off(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let prompts = cx.update(|cx| cx.default_global::<KeychainPrompts>().clone());
        let executor = cx.background_executor.clone();
        let nowhere = tempfile::tempdir().unwrap();
        let asked = async || {
            prompts
                .ask(
                    None,
                    nowhere.path(),
                    &executor,
                    || futures::future::ready(()),
                    |_| true,
                )
                .await
                .is_some()
        };
        assert!(asked().await);
        assert!(!asked().await);

        store.update(cx, |store, cx| store.read_new_account(cx));
        cx.run_until_parked();
        assert!(!asked().await, "another account was chosen");

        store.update(cx, |store, cx| store.refresh_now(cx));
        assert!(asked().await, "a person pressed refresh");
    }

    /// The keychain's prompt is raised for the person, not for a store, so one
    /// refusal holds for every store there is.
    #[gpui::test]
    async fn a_prompt_refused_to_one_store_is_not_raised_by_another(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        switch_every_usage_off(cx);
        cx.executor().allow_parking();
        let machine = crate::usage_cache_tests::Machine::new();
        machine.select_work();
        let (prompts, asked) = KeychainPrompts::stand_in(Some(128));
        cx.update(|cx| {
            use gpui::UpdateGlobal as _;
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .status_bar
                        .get_or_insert_default()
                        .claude_usage_button = Some(true);
                });
            });
            cx.set_global(prompts);
            cx.set_http_client(http_client::FakeHttpClient::with_200_response());
        });

        for _ in 0..2 {
            let store = machine.started(cx);
            store.update(cx, |store, cx| store.refresh(PollReason::Tick, cx));
            cx.run_until_parked();
        }

        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    fn init_settings(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    fn switch_every_usage_off(cx: &mut gpui::TestAppContext) {
        use gpui::UpdateGlobal as _;
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    for item in crate::status_bar_items::TOGGLEABLE_ITEMS {
                        (item.write)(content.status_bar.get_or_insert_default(), false);
                    }
                });
            });
        });
    }

    /// A read the poll loop or a focused window made is nobody's to wait for,
    /// so it turns nothing; one a person asked for does. A host with no
    /// connected project is read through nothing, so these reads do no I/O.
    #[gpui::test]
    fn only_the_first_read_and_one_asked_for_spin(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let state = |cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| (store.is_fetching(), store.is_spinning()))
        };

        store.update(cx, |store, cx| store.refresh(PollReason::Activation, cx));
        assert_eq!(state(cx), (true, true), "the first load");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false), "its answer was applied");

        for reason in [PollReason::Tick, PollReason::Activation] {
            store.update(cx, |store, cx| store.refresh(reason, cx));
            assert_eq!(state(cx), (true, false), "a background read, {reason:?}");
            cx.run_until_parked();
        }

        store.update(cx, |store, cx| store.refresh_now(cx));
        assert_eq!(state(cx), (true, true), "a person asked");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false), "its answer was applied");

        store.update(cx, |store, cx| store.refresh(PollReason::Tick, cx));
        store.update(cx, |store, cx| store.refresh_now(cx));
        assert_eq!(state(cx), (true, true), "asked during a background read");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false), "its answer was applied");

        store.update(cx, |store, cx| store.refresh(PollReason::Tick, cx));
        assert_eq!(
            state(cx),
            (true, false),
            "an earlier press says nothing about the next read"
        );
    }

    /// The read under way when the account changes is about the account
    /// before, so it takes its spinner with it.
    #[gpui::test]
    fn another_account_ends_the_spinner_of_the_read_before(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        store.update(cx, |store, cx| store.refresh_now(cx));
        assert!(store.read_with(cx, |store, _| store.is_spinning()));

        // With nothing left to read, no new read takes the old one's place.
        switch_every_usage_off(cx);
        store.update(cx, |store, cx| store.read_new_account(cx));

        store.read_with(cx, |store, _| {
            assert!(!store.is_fetching());
            assert!(!store.is_spinning());
        });
    }

    /// The countdowns are worked out as the bar is drawn, so the bar has to be
    /// redrawn when there is nothing to read, too.
    #[gpui::test]
    fn an_active_window_is_redrawn_every_interval_even_with_nothing_to_read(
        cx: &mut gpui::TestAppContext,
    ) {
        init_settings(cx);
        switch_every_usage_off(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let redraws = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let redraws = redraws.clone();
            cx.observe(&store, move |_, _| redraws.set(redraws.get() + 1))
                .detach();
        });
        let (_root, cx) = cx.add_window_view(|_, _| gpui::Empty);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        store.update(cx, |store, cx| store.restart_timer(cx));
        cx.run_until_parked();
        assert_eq!(redraws.get(), 0, "not before the interval is up");

        for expected in 1..=2 {
            cx.executor().advance_clock(POLL_INTERVAL);
            cx.run_until_parked();
            assert_eq!(redraws.get(), expected, "one redraw an interval");
        }

        cx.deactivate_window();
        cx.executor().advance_clock(POLL_INTERVAL * 3);
        cx.run_until_parked();
        assert_eq!(redraws.get(), 2, "nothing is redrawn for nobody");
    }

    fn claude_part(outcome: Outcome, home: Option<Option<PathBuf>>) -> Part {
        Part::Claude {
            outcome,
            answer: None,
            home,
            sign_in: None,
        }
    }

    fn codex_part(outcome: Outcome, home: Option<Option<PathBuf>>) -> Part {
        Part::Codex {
            outcome,
            home,
            sign_in: None,
        }
    }

    fn windows(percent: u8) -> Outcome {
        Outcome::Windows(vec![a_window(percent)])
    }

    /// A read under way whose answers the test hands over one at a time. The
    /// store is a remote host's, so nothing about it touches this machine.
    fn read_under_way(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<AgentUsageStore>, mpsc::UnboundedSender<Part>) {
        init_settings(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (parts, answered) = mpsc::unbounded();
        store.update(cx, |store, cx| {
            store.fetching = true;
            store.show_progress = true;
            store.apply_parts(answered, cx);
        });
        (store, parts)
    }

    fn answer(parts: &mpsc::UnboundedSender<Part>, part: Part, cx: &mut gpui::TestAppContext) {
        parts.unbounded_send(part).expect("the read is under way");
        cx.run_until_parked();
    }

    #[gpui::test]
    fn an_answer_is_drawn_while_another_is_still_awaited(cx: &mut gpui::TestAppContext) {
        let (store, parts) = read_under_way(cx);
        let redraws = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let redraws = redraws.clone();
            cx.observe(&store, move |_, _| redraws.set(redraws.get() + 1))
                .detach();
        });

        answer(&parts, codex_part(windows(31), None), cx);

        store.read_with(cx, |store, _| {
            assert_eq!(store.source_at(1).windows, vec![a_window(31)]);
            assert!(store.source_at(0).windows.is_empty());
            assert!(store.is_fetching(), "Claude has not answered");
            assert!(store.is_spinning());
        });
        assert_eq!(redraws.get(), 1, "and it is drawn");

        answer(&parts, claude_part(windows(7), None), cx);
        store.read_with(cx, |store, _| {
            assert_eq!(store.source_at(0).windows, vec![a_window(7)]);
            assert_eq!(store.source_at(1).windows, vec![a_window(31)]);
        });
        assert_eq!(redraws.get(), 2);
    }

    /// The read itself hands an answer over without waiting for a slower one.
    /// Claude's credential script never ends here, so it cannot have answered.
    #[cfg(unix)]
    #[gpui::test]
    fn the_read_does_not_wait_for_its_slowest_agent(cx: &mut gpui::TestAppContext) {
        let host: Arc<dyn CommandHost> =
            Arc::new(crate::test_support::RecordingHost::running("exec sleep 5"));
        let wanted = Wanted {
            claude: Some(ClaudeAsk::Ask { refused: None }),
            codex: false,
            local_shown: Vec::new(),
            local_due: Vec::new(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
        };
        let mut parts = std::pin::pin!(read_parts(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                host: Task::ready(Ok(host)),
            },
            wanted,
            http_client::FakeHttpClient::with_404_response(),
            cx.executor(),
        ));
        let mut answered = Vec::new();
        for _ in 0..2 {
            while let Some(Some(part)) = parts.next().now_or_never() {
                answered.push(match part {
                    Part::Claude { .. } => "claude",
                    Part::Codex { .. } => "codex",
                    Part::Local(..) => "local",
                });
            }
            cx.run_until_parked();
        }

        assert!(answered.contains(&"codex"), "{answered:?}");
        assert!(!answered.contains(&"claude"), "{answered:?}");
    }

    #[gpui::test]
    fn a_part_for_another_home_clears_only_that_provider_before_writing(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Utc::now();
        let work = Some(PathBuf::from("/accounts/work"));
        let other = Some(PathBuf::from("/accounts/other"));
        let store = cx.new(|_| {
            let mut store = AgentUsageStore::test_new();
            store.apply_part(claude_part(windows(40), Some(None)), now);
            store.apply_part(codex_part(windows(50), Some(None)), now);
            store
        });

        store.update(cx, |store, _| {
            store.apply_part(
                claude_part(Outcome::Keep("blink".into()), Some(work.clone())),
                now,
            );
            assert!(
                store.source_at(0).windows.is_empty(),
                "the numbers of the account before are not this account's"
            );
            assert_eq!(store.source_at(1).windows, vec![a_window(50)]);
            assert_eq!(store.read_homes[0], work);

            store.apply_part(claude_part(windows(3), Some(other.clone())), now);
            assert_eq!(
                store.source_at(0).windows,
                vec![a_window(3)],
                "cleared before the answer is written, not after"
            );

            store.apply_part(
                codex_part(Outcome::Keep("blink".into()), Some(work.clone())),
                now,
            );
            assert!(store.source_at(1).windows.is_empty());
            assert_eq!(store.source_at(0).windows, vec![a_window(3)]);
        });
    }

    /// Looking once per answer would replace a switch under way with another.
    #[gpui::test]
    fn the_spent_account_switch_is_looked_at_once_a_read(cx: &mut gpui::TestAppContext) {
        let (store, parts) = read_under_way(cx);
        let looks =
            |cx: &mut gpui::TestAppContext| store.read_with(cx, |store, _| store.switch_checks);

        answer(&parts, claude_part(windows(100), None), cx);
        assert_eq!(looks(cx), 0, "not before the last answer");
        answer(&parts, codex_part(windows(100), None), cx);
        assert_eq!(looks(cx), 0);

        drop(parts);
        cx.run_until_parked();
        assert_eq!(looks(cx), 1);
    }

    /// A read ends once, whether its answers were good ones or not, and also
    /// when it stops short of them all.
    #[gpui::test]
    fn a_read_ends_after_its_last_answer_also_a_failed_or_a_missing_one(
        cx: &mut gpui::TestAppContext,
    ) {
        let (store, parts) = read_under_way(cx);
        let state = |cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| (store.is_fetching(), store.is_spinning()))
        };

        answer(
            &parts,
            claude_part(Outcome::Keep("the request timed out".into()), None),
            cx,
        );
        assert_eq!(
            state(cx),
            (true, true),
            "a failure is one answer, not the end"
        );

        // Codex never answers.
        drop(parts);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false));
        store.read_with(cx, |store, _| {
            assert_eq!(
                store.source_at(0).reason.as_ref().map(SharedString::as_str),
                Some("the request timed out")
            );
        });
    }

    #[gpui::test]
    fn another_account_cancels_the_whole_read(cx: &mut gpui::TestAppContext) {
        let (store, parts) = read_under_way(cx);
        answer(&parts, codex_part(windows(31), None), cx);
        assert!(!parts.is_closed());

        // With nothing left to read, no new read takes the old one's place.
        switch_every_usage_off(cx);
        store.update(cx, |store, cx| store.read_new_account(cx));
        cx.run_until_parked();

        assert!(parts.is_closed(), "no answer of the old read can arrive");
        store.read_with(cx, |store, _| assert!(!store.is_fetching()));
    }

    fn show_only_antigravity(cx: &mut gpui::TestAppContext) {
        use gpui::UpdateGlobal as _;
        switch_every_usage_off(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .status_bar
                        .get_or_insert_default()
                        .antigravity_usage_button = Some(true);
                });
            });
        });
    }

    /// What a read asks, as `refresh` asks it: nothing here is run.
    #[gpui::test]
    fn a_read_asks_only_the_local_agents_that_are_due(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        show_only_antigravity(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let now = Utc::now();
        let due = |reason, after: i64, cx: &mut gpui::TestAppContext| {
            store.update(cx, |store, cx| {
                let settings = StatusBarSettings::get_global(cx);
                store
                    .wanted(settings, reason, now + seconds(after))
                    .map(|wanted| wanted.local_due)
                    .unwrap_or_default()
            })
        };

        assert_eq!(due(PollReason::Tick, 0, cx), vec![LocalAgent::Antigravity]);
        assert_eq!(due(PollReason::Tick, 60, cx), Vec::new());
        assert_eq!(
            due(PollReason::Tick, 300, cx),
            vec![LocalAgent::Antigravity]
        );
        assert_eq!(
            due(PollReason::Manual, 310, cx),
            vec![LocalAgent::Antigravity]
        );

        switch_every_usage_off(cx);
        assert_eq!(due(PollReason::Tick, 320, cx), Vec::new());
        show_only_antigravity(cx);
        assert_eq!(
            due(PollReason::Tick, 330, cx),
            vec![LocalAgent::Antigravity],
            "switched off and on again, it is read at once"
        );
    }

    /// Nothing is due here, so nothing of this machine's is read.
    #[gpui::test]
    async fn an_agent_not_due_keeps_its_numbers(cx: &mut gpui::TestAppContext) {
        let now = Utc::now();
        let wanted = Wanted {
            claude: None,
            codex: false,
            local_shown: vec![LocalAgent::Antigravity],
            local_due: Vec::new(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
        };
        let parts = read_parts(
            FetchTarget::ThisMachine,
            wanted,
            http_client::FakeHttpClient::with_404_response(),
            cx.executor(),
        )
        .collect::<Vec<_>>()
        .await;

        let mut store = AgentUsageStore::test_new();
        store.apply_local(LocalAgent::Antigravity, windows(12), now);
        store.apply_local(LocalAgent::Gemini, windows(9), now);
        for part in parts {
            store.apply_part(part, now);
        }

        let source = |agent: LocalAgent| {
            store
                .source_states()
                .into_iter()
                .find(|source| source.agent.as_ref() == agent.agent_id())
                .expect("every local agent has a source")
        };
        let antigravity = source(LocalAgent::Antigravity);
        assert!(!antigravity.absent);
        assert_eq!(antigravity.windows, vec![a_window(12)]);
        assert!(
            source(LocalAgent::Gemini).absent,
            "one not shown still goes"
        );
    }

    /// A project reached through a connection this app cannot run anything
    /// on -- the relay's -- reads nothing and says why.
    #[gpui::test]
    async fn an_unreachable_host_never_polls_and_says_why(cx: &mut gpui::TestAppContext) {
        let store = cx.update(|cx| AgentUsageStore::unreachable(cx));

        store.update(cx, |store, cx| {
            store.refresh_now(cx);
            assert!(!store.is_fetching(), "nothing is read for it");
            assert!(!store.is_polling(), "and no loop runs for it");
            assert!(store.fetch_target(cx).is_none());
            let (absent, said): (Vec<_>, Vec<_>) = store
                .source_states()
                .into_iter()
                .partition(|source| source.absent);
            assert_eq!(said.len(), 2, "Claude and Codex say why");
            for source in said {
                assert_eq!(
                    source.reason.as_ref().map(SharedString::as_str),
                    Some(UNAVAILABLE_FOR_CONNECTION)
                );
                assert!(source.windows.is_empty());
            }
            assert_eq!(
                absent.len(),
                LocalAgent::ALL.len(),
                "the local-only agents are not read there"
            );
        });
    }
}
