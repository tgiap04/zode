use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Subscription, Task,
    WeakEntity,
};
use project::{AgentId, Project};
use util::command::CommandHost;
use workspace::{RemoteConnectionIdentity, StatusBarSettings, item::Settings as _};

use crate::{
    Outcome, SourceState, UNAVAILABLE_FOR_CONNECTION, UsageWindow, antigravity, claude, codex,
    copilot, cursor, gemini, opencode_go, usage_is_shown,
};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    async fn read(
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

/// What one read brought back.
struct Answers {
    /// `None` when Claude was skipped, which leaves its source as it was.
    claude_outcome: Option<Outcome>,
    /// The raw answer, when one was asked for, to set the pace from.
    claude_answer: Option<Result<Vec<UsageWindow>, claude::Unavailable>>,
    codex: Outcome,
    /// Whose numbers these are, in the order of [`Provider::ALL`]: the config
    /// home that was read, or `None` where none was.
    homes: [Option<Option<PathBuf>>; 2],
    /// One answer per [`LocalAgent`], in [`LocalAgent::ALL`]'s order.
    local: Vec<(LocalAgent, Outcome)>,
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

/// What one refresh asks.
enum FetchTarget {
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
    _switch: Option<Task<()>>,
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
        let store = cx.new(|_| Self::new());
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
            last_polled_at: None,
            claude_polling: ClaudePolling::Reading,
            _poll: None,
            _fetch: None,
            last_switch_attempts: Default::default(),
            read_homes: Default::default(),
            _switch: None,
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
    const fn may_read_usage() -> bool {
        !cfg!(feature = "test-support")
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
        if self.fetching {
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
                    .update(cx, |this, cx| this.refresh(PollReason::Tick, cx))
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

    /// Reads both agents' quota once, concurrently.
    ///
    /// The read runs on the background executor: it spawns `codex`, may shell
    /// out to the keychain, and waits on HTTP, and any one of those blocking
    /// for a moment is a moment the whole UI does not draw.
    fn refresh(&mut self, reason: PollReason, cx: &mut Context<Self>) {
        if self.fetching {
            return;
        }

        let settings = StatusBarSettings::get_global(cx);
        let (claude_on, codex_on) = Self::agents_to_fetch(settings);
        let local_on = LocalAgent::shown(settings);
        let cursor_keychain = settings.cursor_usage_from_keychain;
        let claude = self.claude_ask(claude_on, reason, Utc::now());
        let asks_claude = matches!(claude, Some(ClaudeAsk::Ask { .. }));
        if !asks_claude && !codex_on && local_on.is_empty() {
            // Returning before `fetching` and `last_polled_at` are stamped is
            // load-bearing: stamping them and then never landing an `apply` to
            // clear `fetching` would wedge the store for good.
            return;
        }

        let Some(target) = self.fetch_target(cx) else {
            return;
        };

        self.fetching = true;
        // Stamped here rather than on the answer: this is the moment a request
        // goes out, and it is requests the throttle is trying not to duplicate.
        self.last_polled_at = Some(Utc::now());
        cx.notify();

        let http_client = cx.http_client();
        let executor = cx.background_executor().clone();
        let reading = cx.background_spawn(read_all(
            target,
            claude,
            codex_on,
            local_on,
            cursor_keychain,
            http_client,
            executor,
        ));
        self._fetch = Some(cx.spawn(async move |this, cx| {
            let answers = reading.await;
            this.update(cx, |this, cx| {
                this.apply_answers(answers, Utc::now(), jitter());
                this.switch_spent_accounts(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Moves off an account that has run out. Asks the other accounts only when
    /// one has, and then not at every tick: a spent account stays so for hours.
    fn switch_spent_accounts(&mut self, cx: &mut Context<Self>) {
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
                    http_client.clone(),
                    executor.clone(),
                    now,
                )
                .await;
                match switched {
                    Ok(Some(switched)) => {
                        cx.update(|cx| announce_switch(&switched, cx));
                        this.update(cx, |this, cx| this.read_new_account(cx)).ok();
                    }
                    Ok(None) => {}
                    Err(error) => log::warn!("switching accounts failed: {error:#}"),
                }
            }
        }));
    }

    /// Reads afresh after another account was chosen: how long to leave the one
    /// before alone says nothing about this one.
    fn read_new_account(&mut self, cx: &mut Context<Self>) {
        self.claude_polling = ClaudePolling::Reading;
        self.last_switch_attempts = Default::default();
        // One under way is about the account before.
        self._fetch = None;
        self.fetching = false;
        self.refresh_now(cx);
    }

    /// Drops the numbers of an account that is no longer the one read, so that
    /// a read that then fails does not leave them standing for the new one.
    fn note_homes(&mut self, homes: [Option<Option<PathBuf>>; 2], now: DateTime<Utc>) {
        for (index, home) in homes.into_iter().enumerate() {
            let Some(home) = home.filter(|home| *home != self.read_homes[index]) else {
                continue;
            };
            self.read_homes[index] = home;
            self.sources[index].apply(Outcome::Clear("another account is in use now".into()), now);
        }
    }

    fn apply_answers(&mut self, answers: Answers, now: DateTime<Utc>, jitter: f64) {
        self.note_homes(answers.homes, now);
        match answers.claude_outcome {
            Some(claude) => self.apply(claude, answers.codex, now),
            // Skipped: Claude's source stays exactly as it was.
            None => {
                self.fetching = false;
                self.sources[1].apply(answers.codex, now);
            }
        }
        for (agent, outcome) in answers.local {
            self.apply_local(agent, outcome, now);
        }
        if let Some(answer) = &answers.claude_answer {
            self.record_claude_answer(answer, now, jitter);
        }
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

    /// Folds both outcomes into the displayed state.
    ///
    /// Pure and separate from the fetching on purpose: the interesting decision is
    /// which failures keep the old numbers and which clear them, and that is worth
    /// asserting without a network or a subprocess in the way.
    pub(crate) fn apply(&mut self, claude: Outcome, codex: Outcome, now: DateTime<Utc>) {
        self.fetching = false;
        self.sources[0].apply(claude, now);
        self.sources[1].apply(codex, now);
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

    /// Whether a read is in flight, for the panel's refresh glyph.
    pub(crate) fn is_fetching(&self) -> bool {
        self.fetching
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
        let (found, switched) = crate::account_switch::account_with_room(
            provider,
            spent_home,
            http_client,
            executor,
            Utc::now(),
        )
        .await?;
        if let Some(switched) = switched {
            cx.update(|cx| {
                announce_switch(&switched, cx);
                account_changed(cx);
            });
        }
        Ok(found)
    })
}

/// Which account's quota to read. A list that cannot be read is an error, not
/// the CLI's own sign-in: those would be another account's numbers.
async fn selected_home(
    provider: Provider,
    executor: &gpui::BackgroundExecutor,
) -> Result<Option<std::path::PathBuf>, SharedString> {
    executor
        .spawn(async move { crate::account_switch::selected_home(provider) })
        .await
        .map_err(|error| {
            log::warn!("agent usage: the list of accounts could not be read: {error:#}");
            "the list of accounts could not be read".into()
        })
}

/// Reads every agent's quota once, concurrently, from wherever `target` says.
///
/// Concurrently, and none waits on another: one agent being absent must not
/// delay another's numbers by a process spawn. A disabled or skipped agent
/// substitutes a `ready` future rather than dropping out of the `join`, so the
/// concurrency shape is unchanged whichever agents are on. `claude` is `None`
/// when Claude is switched off; `local_on` names the local-only agents to read.
async fn read_all(
    target: FetchTarget,
    claude: Option<ClaudeAsk>,
    codex_on: bool,
    local_on: Vec<LocalAgent>,
    cursor_keychain: bool,
    http_client: Arc<dyn http_client::HttpClient>,
    executor: gpui::BackgroundExecutor,
) -> Answers {
    use futures::future::Either;

    let absent_locally = || {
        LocalAgent::ALL
            .into_iter()
            .map(|agent| (agent, Outcome::Absent))
            .collect()
    };

    let unavailable = || Answers {
        claude_outcome: match claude {
            Some(ClaudeAsk::Skip) => None,
            _ => Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
        },
        claude_answer: None,
        codex: Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
        homes: Default::default(),
        local: absent_locally(),
    };
    let (host, label) = match target {
        FetchTarget::ThisMachine => (None, None),
        FetchTarget::NoConnection => return unavailable(),
        FetchTarget::Host { label, host } => match host.await {
            Ok(host) => (Some(host), Some(label)),
            Err(error) => {
                log::warn!("agent usage: {label} could not be asked: {error:#}");
                return unavailable();
            }
        },
    };

    let local_future = {
        let reads_here = host.is_none();
        let http_client = http_client.clone();
        let executor = executor.clone();
        futures::future::join_all(LocalAgent::ALL.map(|agent| {
            let read = (reads_here && local_on.contains(&agent))
                .then(|| agent.read(http_client.clone(), executor.clone(), cursor_keychain));
            async move {
                let outcome = match read {
                    Some(read) => read.await,
                    None => Outcome::Absent,
                };
                (agent, outcome)
            }
        }))
    };
    let claude_future = match claude {
        Some(ClaudeAsk::Ask { refused }) => {
            let executor = executor.clone();
            let host = host.clone();
            let label = label.clone();
            Either::Left(async move {
                let mut read = None;
                let answer = match host {
                    Some(host) => claude::fetch_on_host(http_client, executor, host, refused).await,
                    None => match selected_home(Provider::Claude, &executor).await {
                        Ok(home) => {
                            let home = read.insert(home).as_deref();
                            claude::fetch(http_client, executor, home, refused).await
                        }
                        Err(reason) => Err(claude::Unavailable::Request(reason)),
                    },
                };
                let outcome =
                    Outcome::from_claude(answer.clone(), label.as_ref().map(SharedString::as_str));
                (Some(outcome), Some(answer), read)
            })
        }
        Some(ClaudeAsk::Skip) => Either::Right(std::future::ready((None, None, None))),
        None => Either::Right(std::future::ready((
            Some(AgentUsageStore::disabled_outcome()),
            None,
            None,
        ))),
    };
    let codex_future = if codex_on {
        Either::Left(async move {
            let mut read = None;
            let result = match host {
                Some(host) => codex::fetch_on_host(executor, host).await,
                None => match selected_home(Provider::Codex, &executor).await {
                    Ok(home) => codex::fetch(executor, read.insert(home).as_deref()).await,
                    Err(reason) => Err(codex::Unavailable::Failed(reason)),
                },
            };
            let outcome = Outcome::from_codex(result, label.as_ref().map(SharedString::as_str));
            (outcome, read)
        })
    } else {
        Either::Right(std::future::ready((
            AgentUsageStore::disabled_outcome(),
            None,
        )))
    };

    let ((claude_outcome, claude_answer, claude_home), (codex, codex_home), local) =
        futures::future::join3(claude_future, codex_future, local_future).await;
    Answers {
        claude_outcome,
        claude_answer,
        codex,
        homes: [claude_home, codex_home],
        local,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        store.note_homes([Some(None), Some(None)], now);
        store.apply(full(), full(), now);
        store.note_homes([None, Some(None)], now);
        assert_eq!(
            store.source_at(0).windows.len(),
            1,
            "not read is not changed"
        );

        store.note_homes([Some(work.clone()), Some(None)], now);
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

        let http_client = http_client::FakeHttpClient::with_404_response();
        let outcomes = read_all(
            FetchTarget::NoConnection,
            Some(ClaudeAsk::Ask { refused: None }),
            true,
            LocalAgent::ALL.to_vec(),
            false,
            http_client,
            cx.executor(),
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude_outcome, outcomes.codex);
        assert_eq!(
            outcomes,
            (
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
            )
        );
    }

    /// A host whose command cannot be built is unavailable, and nothing is
    /// read in its place.
    #[gpui::test]
    async fn a_host_that_cannot_be_built_reads_nothing_here(cx: &mut gpui::TestAppContext) {
        let http_client = http_client::FakeHttpClient::with_404_response();
        let outcomes = read_all(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                host: Task::ready(Err(anyhow::anyhow!("Ubuntu-22.04 is not connected"))),
            },
            Some(ClaudeAsk::Ask { refused: None }),
            true,
            LocalAgent::ALL.to_vec(),
            false,
            http_client,
            cx.executor(),
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude_outcome, outcomes.codex);
        assert_eq!(
            outcomes,
            (
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
            )
        );
    }

    /// The not-signed-in reasons name the host, so a reader can tell which
    /// machine to sign in on.
    #[gpui::test]
    async fn a_host_that_is_signed_out_is_named(cx: &mut gpui::TestAppContext) {
        let http_client = http_client::FakeHttpClient::with_404_response();
        let disconnected: Arc<dyn CommandHost> =
            Arc::new(crate::test_support::RecordingHost::disconnected());
        let outcomes = read_all(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                host: Task::ready(Ok(disconnected)),
            },
            Some(ClaudeAsk::Ask { refused: None }),
            true,
            LocalAgent::ALL.to_vec(),
            false,
            http_client,
            cx.executor(),
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude_outcome, outcomes.codex);
        assert_eq!(
            outcomes,
            (
                Some(Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())),
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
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
