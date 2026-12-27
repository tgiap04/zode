use i18n::tr;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

pub(crate) use crate::usage_agents::LocalAgent;
use crate::{
    AgentUsageSettings, Failure, FailureKind, Outcome, SourceState, UNAVAILABLE_FOR_CONNECTION,
    UsageWindow, WindowKind,
    account_left_spent::LeftSpent,
    api_spend::SpendReads,
    claude,
    claude_holds::ClaudeHolds,
    codex_guard::CodexGuard,
    credential_fingerprint::CredentialWatch,
    live_claude,
    usage_cache::{self, Restored, UsageCache},
    usage_keychain::KeychainPrompts,
    usage_machine::{Machine, ReaderMemory},
    usage_parts::{Part, READS_THIS_MACHINE},
    usage_readings_store::{ReadingLog, ReadingsFile},
    usage_result_policy,
    usage_schedule::{Agent, Pace},
    usage_sign_in::SignIn,
    usage_status_copy::{ACCOUNT_IN_USE_CHANGED, FROM_LAST_SESSION, SIGN_IN_CHANGED, SWITCHED_OFF},
    usage_window_ages::WindowAges,
    zcode_team::TeamMemory,
};

mod claude_switch;
pub(crate) mod inactive;
#[cfg(test)]
mod inactive_rules_tests;
#[cfg(test)]
mod inactive_tests;
mod noticing;
mod polling;
#[cfg(test)]
mod presence_tests;
#[cfg(test)]
mod read_flow_tests;
mod reading;
pub(crate) mod recording;
mod refresh_one;
mod reports_before_reset;
pub(crate) mod resetting;
pub(crate) mod saved_keys;
mod spending;
#[cfg(test)]
mod spending_tests;
mod switching;

use reading::Queued;
use reports_before_reset::ReportsBeforeReset;
use resetting::Resetting;

/// Where a provider's source, home and last switch are kept: the order of
/// [`Provider::ALL`].
pub(crate) fn provider_index(provider: Provider) -> usize {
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

/// How often a session that only repeats itself is looked at again.
const CONFIRMATION_INTERVAL: chrono::Duration = chrono::Duration::seconds(30);

fn confirmation_due(reported_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    reported_at.is_none_or(|at| now < at || now - at >= CONFIRMATION_INTERVAL)
}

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
    let message = match &switched.to {
        Some(label) => tr!(
            "{agent} reached its limit. New sessions, and running ones that reach it, now use the account \"{label}\".",
            agent,
            label
        ),
        None => tr!(
            "{agent} reached its limit. New sessions, and running ones that reach it, now use its own sign-in.",
            agent
        ),
    };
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

/// What the background step of a live report found: whose account is in use.
pub(crate) struct LiveLookup {
    generation: u64,
    /// The selected account's home, with who is signed in there when it is the
    /// reporting tab's.
    found: anyhow::Result<(Option<PathBuf>, Option<SignIn>)>,
}

pub(crate) struct GlobalAgentUsageStore(pub(crate) Entity<AgentUsageStore>);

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
        /// The connection's identity, which two hosts of one name do not share.
        connection: SharedString,
        /// Oldest first. A project leaves the moment it is released, so a
        /// read never waits on a connection whose window has closed.
        projects: Vec<RemoteProject>,
        /// The last of them was released, so there is nobody to read for.
        released: bool,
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
        connection: SharedString,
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
    /// When the last read of everything went out, which the next regular poll
    /// is counted from. `None` until one has.
    last_polled_at: Option<DateTime<Utc>>,
    /// What the schedule knows of each source, in their order.
    paces: [Pace; 2 + LocalAgent::ALL.len()],
    /// Whether any read has begun.
    has_read: bool,
    /// Whether the read under way answers a press of refresh.
    by_hand: bool,
    /// What the read under way asks.
    reading: Vec<Agent>,
    /// Those of them that have answered.
    answered: Vec<Agent>,
    /// What is to be asked after this read.
    queued: Option<Queued>,
    /// A sign-in was written while a read was under way, to be looked at again
    /// after it.
    sign_in_unread: bool,
    /// The timer, held so it stops when no window is active.
    _poll: Option<Task<()>>,
    /// Why Claude's last read gave nothing.
    claude_trouble: Option<claude::Unavailable>,
    /// The user's switch for asking the server about Claude, as last seen.
    claude_switch: bool,
    /// Claude's windows a running session changed while the server was being
    /// asked.
    claude_reported_in_flight: Vec<WindowKind>,
    /// What may stand in for a request to Claude.
    holds: ClaudeHolds,
    /// What may keep Codex's token from being sent again.
    codex_guard: CodexGuard,
    /// The accounts switches moved off, which are not gone back to yet.
    left_spent: LeftSpent,
    /// Today's spend of the sign-ins that bill an API key.
    spend_reads: SpendReads,
    /// This machine's sign-in files as the last reads found them.
    watch: CredentialWatch,
    /// The agents shown when the settings last changed.
    last_shown: Vec<Agent>,
    _settings: Option<Subscription>,
    #[cfg(test)]
    clock: Option<(DateTime<Utc>, Instant)>,
    _fetch: Option<Task<()>>,
    /// When each provider's other accounts were last looked at, in the order
    /// of [`Provider::ALL`].
    last_switch_attempts: [Option<DateTime<Utc>>; 2],
    /// The home of the account each provider's numbers are of, in that order.
    read_homes: [Option<PathBuf>; 2],
    /// What is held of each provider's accounts for the lists of them.
    others: [crate::inactive_accounts::Others; 2],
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
    /// The automatic switch under way of each provider.
    _switch: [Option<Task<()>>; 2],
    /// Counts what may have changed who is saved or signed in, for the bars,
    /// which look at the files then and not at every notice.
    account_changes: usize,
    /// Counts up with each secret saved or deleted.
    secret_changes: usize,
    /// Where numbers are saved. Only this machine's store has one.
    cache: Option<UsageCache>,
    /// Where every good read is added to.
    history: Option<Entity<ReadingLog>>,
    /// The writes to it under way, each waiting for the one before.
    cache_write: Option<Task<()>>,
    /// The load of the saved numbers, dropped when they are about to be of
    /// another account.
    _restore: Option<Task<()>>,
    /// In the order of [`Provider::ALL`].
    heard: [Heard; 2],
    #[cfg(test)]
    switch_checks: usize,
    /// What each read asked, in order.
    #[cfg(test)]
    reads: Vec<Vec<Agent>>,
    /// The machine the readers of saved keys are given, `None` in a test that
    /// stood none in, where they are given nothing.
    machine: Option<Machine>,
    /// What ZCode's reader learned of a Team plan.
    team_memory: TeamMemory,
    /// What the readers of other tools' sign-ins remember.
    reader_memory: ReaderMemory,
    /// The options those readers read with, as last seen.
    read_options: Option<AgentUsageSettings>,
    /// The agents of the read under way whose answer no longer holds.
    superseded: Vec<Agent>,
    /// Stands in for a connected project of a remote store.
    #[cfg(test)]
    stand_in_host: Option<Arc<dyn CommandHost>>,
    /// Bumped where Claude's numbers move to another account or sign-in, so
    /// that what was looked up or read before is not applied after.
    claude_generation: u64,
    /// Bumped where Zode moves Codex to another account, so that a read begun
    /// before answers for nobody.
    codex_generation: u64,
    /// The resets being used, and how that goes.
    resetting: Resetting,
    reports_before_reset: ReportsBeforeReset,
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
            if READS_THIS_MACHINE {
                let cache = UsageCache::of_the_user();
                let file = ReadingsFile::beside(&cache.file);
                store.history = Some(ReadingLog::of_the_app(file, cx));
                store.attach_cache(cache, cx);
                store.follow_settings(cx);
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
                let store = cx.new(|cx| {
                    let mut store = Self::with_host(UsageHost::Remote {
                        label,
                        connection: identity.stable_key().into(),
                        projects: Vec::new(),
                        released: false,
                    });
                    if READS_THIS_MACHINE {
                        let numbers = UsageCache::of_the_user().file;
                        let file = ReadingsFile::beside(&numbers);
                        store.history = Some(ReadingLog::of_the_app(file, cx));
                        store.follow_settings(cx);
                    }
                    store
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
                source.apply(
                    Outcome::Clear(
                        Failure::new(FailureKind::UsageUnavailable, UNAVAILABLE_FOR_CONNECTION)
                            .unavailable(),
                    ),
                    now,
                );
            }
            store
        });
        cx.set_global(UnreachableAgentUsageStore(store.clone()));
        store
    }

    fn register(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        let UsageHost::Remote {
            projects,
            released: host_released,
            ..
        } = &mut self.host
        else {
            return;
        };
        let project_id = project.entity_id();
        if projects.iter().any(|known| known.project == project_id) {
            return;
        }
        let released = cx.observe_release(project, move |this, _, _| {
            if let UsageHost::Remote {
                projects, released, ..
            } = &mut this.host
            {
                projects.retain(|known| known.project != project_id);
                // Nobody left to show this host's numbers to.
                if projects.is_empty() {
                    *released = true;
                    this._poll = None;
                    this.queued = None;
                }
            }
        });
        *host_released = false;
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
            UsageHost::Remote {
                label,
                connection,
                projects,
                ..
            } => {
                #[cfg(test)]
                if let Some(host) = &self.stand_in_host {
                    return Some(FetchTarget::Host {
                        label: label.clone(),
                        connection: connection.clone(),
                        host: Task::ready(Ok(host.clone())),
                    });
                }
                let connected = projects.iter().find_map(|known| {
                    known
                        .handle
                        .upgrade()
                        .filter(|project| !project.read(cx).is_disconnected(cx))
                });
                Some(match connected {
                    Some(project) => FetchTarget::Host {
                        label: label.clone(),
                        connection: connection.clone(),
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
        self.speaks_for_another_machine()
            || self.claude_trouble == Some(claude::Unavailable::CredentialsUnanswered)
    }

    /// A store for the host named `label`, with no project and no tasks.
    #[cfg(test)]
    pub(crate) fn test_for_host(label: &str) -> Self {
        Self::with_host(UsageHost::Remote {
            label: SharedString::from(label.to_string()),
            connection: SharedString::from(label.to_string()),
            projects: Vec::new(),
            released: false,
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

    /// A store of this machine's over the files of `cache`, with no tasks.
    #[cfg(test)]
    pub(crate) fn test_with_cache(cache: UsageCache) -> Self {
        let mut store = Self::new();
        store.cache = Some(cache);
        store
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

    /// The agents of each read begun.
    #[cfg(test)]
    pub(crate) fn reads_asked(&self) -> Vec<Vec<Agent>> {
        self.reads.clone()
    }

    /// Puts a read of `agents` that a person asked for under way.
    #[cfg(test)]
    pub(crate) fn begin_test_read(&mut self, agents: Vec<Agent>) {
        self.fetching = true;
        self.has_read = true;
        self.show_progress = true;
        self.reading = agents;
        self.answered.clear();
    }

    /// Puts a read of `agents` that nobody asked for under way.
    #[cfg(test)]
    pub(crate) fn begin_test_background_read(&mut self, agents: Vec<Agent>) {
        self.begin_test_read(agents);
        self.show_progress = false;
    }

    /// Plants a timer handle, so a test can assert what drops it.
    #[cfg(test)]
    pub(crate) fn plant_poll_task(&mut self, task: Task<()>) {
        self._poll = Some(task);
    }

    /// Whether a timer is held.
    #[cfg(test)]
    pub(crate) fn is_polling(&self) -> bool {
        self._poll.is_some()
    }

    #[cfg(test)]
    pub(crate) fn reported_in_flight(&self) -> usize {
        self.claude_reported_in_flight.len()
    }

    #[cfg(test)]
    pub(crate) fn live_lookups(&self) -> usize {
        self.live_lookups
    }

    #[cfg(test)]
    pub(crate) fn set_claude_trouble(&mut self, trouble: claude::Unavailable) {
        self.claude_trouble = Some(trouble);
    }

    #[cfg(test)]
    pub(crate) fn pace(&self, index: usize) -> Pace {
        self.paces[index]
    }

    /// Gives the readers of saved keys a machine to read.
    #[cfg(test)]
    pub(crate) fn stand_in_machine(&mut self, machine: Machine) {
        self.machine = Some(machine);
    }

    /// Ties the store's clock to the executor's, which a test can move.
    #[cfg(test)]
    pub(crate) fn follow_test_clock(&mut self, cx: &App) {
        self.clock = Some((Utc::now(), cx.background_executor().now()));
    }

    #[cfg(test)]
    pub(crate) fn last_polled_at(&self) -> Option<DateTime<Utc>> {
        self.last_polled_at
    }

    /// Marks a fetch in flight, for a test asserting that `apply` clears it.
    #[cfg(test)]
    pub(crate) fn mark_fetching(&mut self) {
        self.fetching = true;
        self.has_read = true;
    }

    /// Stamps the last read of everything, for a test driving the timer.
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
                LocalAgent::ALL
                    .map(|agent| SourceState::new_absent(AgentId::new(agent.row().id.to_string()))),
            )
            .collect(),
            fetching: false,
            show_progress: false,
            last_polled_at: None,
            paces: Default::default(),
            has_read: false,
            by_hand: false,
            reading: Vec::new(),
            answered: Vec::new(),
            queued: None,
            sign_in_unread: false,
            _poll: None,
            claude_trouble: None,
            claude_switch: true,
            claude_reported_in_flight: Vec::new(),
            holds: ClaudeHolds::of_the_app(),
            codex_guard: CodexGuard::of_the_app(),
            left_spent: LeftSpent::of_the_app(),
            spend_reads: SpendReads::default(),
            watch: CredentialWatch::default(),
            last_shown: Vec::new(),
            _settings: None,
            #[cfg(test)]
            clock: None,
            _fetch: None,
            last_switch_attempts: Default::default(),
            read_homes: Default::default(),
            others: Default::default(),
            signed_in: Default::default(),
            claude_selected: None,
            claude_selected_at: None,
            claude_unnamed: false,
            claude_rejected: Vec::new(),
            claude_ages: WindowAges::default(),
            _switch: Default::default(),
            account_changes: 0,
            secret_changes: 0,
            cache: None,
            history: None,
            cache_write: None,
            _restore: None,
            heard: Default::default(),
            #[cfg(test)]
            switch_checks: 0,
            #[cfg(test)]
            reads: Vec::new(),
            machine: Machine::this(),
            team_memory: TeamMemory::default(),
            reader_memory: ReaderMemory::default(),
            read_options: None,
            superseded: Vec::new(),
            #[cfg(test)]
            stand_in_host: None,
            claude_generation: 0,
            codex_generation: 0,
            resetting: Resetting::default(),
            reports_before_reset: ReportsBeforeReset::default(),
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

    /// Which of Claude and Codex have their buttons on.
    pub(crate) fn agents_to_fetch(settings: &StatusBarSettings) -> (bool, bool) {
        (settings.claude_usage_button, settings.codex_usage_button)
    }

    /// What a switched-off agent's source becomes instead of a real fetch.
    ///
    /// `Clear`, not `Keep`: it nulls the source's windows along with skipping the
    /// request, releasing the memory the same way an entitlement failure does.
    pub(crate) fn disabled_outcome() -> Outcome {
        Outcome::Clear(Failure::new(FailureKind::UsageUnavailable, SWITCHED_OFF).unavailable())
    }

    /// Draws each answer of a read as it arrives, and ends the read after the
    /// last. The read is this task's, so dropping it cancels every part.
    pub(crate) fn apply_parts(
        &mut self,
        parts: impl Stream<Item = Part> + 'static,
        cx: &mut Context<Self>,
    ) {
        let generation = self.claude_generation;
        let codex_generation = self.codex_generation;
        self.claude_reported_in_flight.clear();
        self._fetch = Some(cx.spawn(async move |this, cx| {
            let mut parts = std::pin::pin!(parts);
            while let Some(part) = parts.next().await {
                let part = part.with_plain_names();
                let applied = this.update(cx, |this, cx| {
                    if this.overtaken(&part, generation, codex_generation) {
                        return;
                    }
                    this.note_answered(&part);
                    this.note_codex_answered(&part);
                    let now = this.now(cx);
                    if matches!(part, Part::Claude { home: Some(_), .. }) {
                        this.claude_selected_at = Some(cx.background_executor().now());
                    }
                    let settled = this.settle(part, now);
                    if let Some(part) = settled.part {
                        let provider = match part {
                            Part::Claude { .. } => Some(Provider::Claude),
                            Part::Codex { .. } => Some(Provider::Codex),
                            Part::Local(..) => None,
                        };
                        let good = this.good_read(&part);
                        let reset_news = this.reset_news(&part);
                        this.remember(&part, now, cx);
                        this.apply_part(part, now);
                        this.keep_reported(settled.kept);
                        if let Some(good) = good {
                            this.record_read(good, cx);
                        }
                        if let Some(news) = reset_news {
                            this.follow_open_reset(news, now, cx);
                        }
                        if let Some(provider) = provider {
                            this.follow_api_spend(provider, cx);
                        }
                    }
                    cx.notify();
                });
                if applied.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| this.finish_read(cx)).ok();
        }));
    }

    /// Whether `part`, of a read begun at these generations, is of an account
    /// or a sign-in the numbers have since moved away from.
    fn overtaken(&self, part: &Part, generation: u64, codex_generation: u64) -> bool {
        if matches!(part, Part::Codex { .. }) {
            return codex_generation != self.codex_generation;
        }
        if let Part::Local(agent, _) = part {
            return self.superseded.contains(&Agent::Local(*agent));
        }
        // Until the account chosen since is read, what is held is still of the
        // one before, whose answer it would match.
        if self.superseded.contains(&Agent::Claude) {
            return true;
        }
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
                    this.restore(saved, Utc::now());
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows saved numbers, marked as such, where no read has answered.
    fn restore(&mut self, saved: Restored, now: DateTime<Utc>) {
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
        let fetched_at = saved.read_at.into_iter().max();
        source.windows = match &source.failure {
            Some(failure) => usage_result_policy::retain(
                source.agent.as_ref(),
                saved.windows,
                fetched_at,
                failure,
                now,
            ),
            None => saved.windows,
        };
        source.plan = saved.plan.filter(|_| !source.windows.is_empty());
        source.fetched_at = fetched_at;
        source
            .failure
            .get_or_insert_with(|| Failure::new(FailureKind::Deferred, FROM_LAST_SESSION));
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

    /// Nothing has answered for `agent` since it was last switched on.
    pub(crate) fn is_unread(&self, agent: LocalAgent) -> bool {
        self.paces[Agent::Local(agent).source_index()].is_unread()
    }

    /// Counts up whenever who is saved or signed in may have changed.
    pub(crate) fn account_changes(&self) -> usize {
        self.account_changes
    }

    /// The accounts in use that have run out, and are due another look.
    pub(crate) fn spent_accounts(
        &self,
        now: DateTime<Utc>,
    ) -> Vec<(Provider, usize, Option<PathBuf>, Vec<UsageWindow>)> {
        [(Provider::Claude, 0), (Provider::Codex, 1)]
            .into_iter()
            // A time ahead of the clock, which was set back, holds nothing.
            .filter(|(_, index)| {
                self.last_switch_attempts[*index]
                    .is_none_or(|at| at > now || now - at >= SWITCH_INTERVAL)
            })
            .filter(|(provider, _)| !self.is_using_reset(*provider))
            // Numbers on screen before anything answered for the account are of
            // the one before it. With Claude not polled, sessions report them.
            .filter(|(provider, index)| {
                !self.paces[*index].is_unread()
                    || (*provider == Provider::Claude && !self.claude_switch)
            })
            .filter_map(|(provider, index)| {
                let source = &self.sources[index];
                let spent = source.failure.is_none()
                    && crate::account_switch::quota(&source.windows)
                        .is_some_and(|quota| quota.exhausted(now));
                spent.then(|| {
                    let home = self.read_homes[index].clone();
                    (provider, index, home, source.windows.clone())
                })
            })
            .collect()
    }

    /// Drops the numbers of an account that is no longer the one read, so that
    /// a read that then fails does not leave them standing for the new one.
    fn note_home(&mut self, provider: Provider, home: Option<Option<PathBuf>>, now: DateTime<Utc>) {
        let index = provider_index(provider);
        let Some(home) = home.filter(|home| *home != self.read_homes[index]) else {
            return;
        };
        self.read_homes[index] = home;
        self.drop_numbers(provider, ACCOUNT_IN_USE_CHANGED, now);
    }

    /// As [`Self::note_home`], for another sign-in under the same home: a
    /// `/login`, after which the numbers held are of whoever was there before.
    fn note_sign_in(&mut self, provider: Provider, sign_in: &SignIn, now: DateTime<Utc>) {
        let held = &self.signed_in[provider_index(provider)];
        // One that cannot be told says nothing: the file that names it may be
        // half written.
        if sign_in.names_who() && held.as_ref().is_some_and(|held| held != sign_in) {
            self.drop_numbers(provider, SIGN_IN_CHANGED, now);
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
        self.sources[index].apply(
            Outcome::Clear(Failure::new(FailureKind::Deferred, reason)),
            now,
        );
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
            if !matches!(outcome, Outcome::Keep(_)) {
                self.claude_ages.clear();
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
                self.paces[Agent::Claude.source_index()].note(Agent::Claude, &outcome, now);
                self.sources[provider_index(Provider::Claude)].apply(outcome, now);
                if let Some(answer) = &answer {
                    self.note_claude_answer(answer);
                }
            }
            Part::Codex {
                outcome,
                home,
                sign_in,
            } => {
                self.note_read(Provider::Codex, home, sign_in, &outcome, now);
                self.heard[provider_index(Provider::Codex)].note(&outcome);
                self.paces[Agent::Codex.source_index()].note(Agent::Codex, &outcome, now);
                self.sources[provider_index(Provider::Codex)].apply(outcome, now);
            }
            Part::Local(agent, outcome) => self.apply_local(agent, outcome, now),
        }
    }

    /// Merges the numbers a running session reported into Claude's, when that
    /// session is under the account in use. The polling is left as it is.
    pub(crate) fn take_live_claude(
        &mut self,
        session: &Path,
        reported: Vec<UsageWindow>,
        account_home: Option<PathBuf>,
        launched_as: Option<SignIn>,
        cx: &mut Context<Self>,
    ) {
        let session = session.to_path_buf();
        let now = self.now(cx);
        self.reports_before_reset.note(&session, &reported, now);
        let reported =
            self.reports_before_reset
                .without_lifted(&session, reported, launched_as.as_ref());
        let Some(lookup) = self.live_lookup(&reported, &account_home, launched_as.clone(), cx)
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let found = lookup.await;
            this.update(cx, |this, cx| {
                this.apply_live_claude(&session, reported, launched_as, found, cx)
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
            let source = &self.sources[index];
            let mut windows = source.windows.clone();
            if self
                .merge_reported(&mut windows, reported, Some(&launched_as))
                .is_empty()
                && !(confirmation_due(source.reported_at, Utc::now())
                    && live_claude::confirms(&windows, reported))
            {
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
        session: &Path,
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
        let now = self.now(cx);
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
        // A reset may have ended while the account was looked up.
        let reported =
            self.reports_before_reset
                .without_lifted(session, reported, Some(&signed_in));
        let mut windows = std::mem::take(&mut self.sources[index].windows);
        let taken = self.merge_reported(&mut windows, &reported, Some(&signed_in));
        let source = &mut self.sources[index];
        source.windows = windows;
        let news = !taken.is_empty();
        if !news {
            // Nothing to draw or save, but the session still stands by what is
            // shown, which is what keeps it past a read that fails.
            if !live_claude::confirms(&source.windows, &reported) {
                return;
            }
            if source.failure.is_none() {
                source.reported_at = Some(now);
                return;
            }
        }
        for &kind in &taken {
            self.claude_ages.reported(kind, now);
            if !self.claude_reported_in_flight.contains(&kind) {
                self.claude_reported_in_flight.push(kind);
            }
        }
        // A window the report leaves out, or only repeats, is as old as it was.
        let read_at = *source.fetched_at.get_or_insert(now);
        source.reported_at = Some(now);
        // A session that answers ends the mark and the retries of a failed read,
        // and a window that has reset does not come back as current with them.
        source.windows = usage_result_policy::current(std::mem::take(&mut source.windows), now);
        source.failure = None;
        source.absent = false;
        // Shown for the failure, which is over.
        source.api_spend = None;
        self.paces[index].note_reported();
        // A read begun before this is of whoever it names, not of who was held.
        if self.signed_in[index].as_ref() != Some(&signed_in) {
            self.signed_in[index] = Some(signed_in.clone());
            self.claude_generation += 1;
        }
        self.heard[index] = Heard::Answer;
        // A confirmation changes no number, so what is saved stands.
        let account = signed_in.history_account().map(str::to_string);
        // Only what the report brought is of this moment.
        let brought: Vec<_> = source
            .windows
            .iter()
            .filter(|window| window.label.is_none() && taken.contains(&window.kind))
            .cloned()
            .collect();
        let agent = source.agent.clone();
        if news {
            let (ages, unnamed) = (&self.claude_ages, self.claude_unnamed);
            let entry = usage_cache::Entry::aged(
                signed_in,
                source
                    .windows
                    .iter()
                    .filter(|window| !unnamed || ages.from_report(window))
                    .map(|window| (window, ages.read_at(window).unwrap_or(read_at))),
                now,
            )
            .map(|entry| entry.with_plan(source.plan.as_ref()));
            self.save(Provider::Claude, entry, cx);
        }
        if let Some(account) = account {
            self.record_history(&agent, &account, &brought, cx);
        }
        cx.notify();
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
        self.reading.clear();
        self.answered.clear();
        self.fetching = false;
        self.show_progress = false;
    }

    /// Folds one local-only agent's outcome into its source.
    pub(crate) fn apply_local(&mut self, agent: LocalAgent, outcome: Outcome, now: DateTime<Utc>) {
        let agent_read = Agent::Local(agent);
        self.paces[agent_read.source_index()].note(agent_read, &outcome, now);
        if let Some(source) = self
            .sources
            .iter_mut()
            .find(|source| source.agent.as_ref() == agent.row().id)
        {
            source.apply(outcome, now);
        }
    }

    /// Whether a read is in flight, which holds back another.
    pub(crate) fn is_fetching(&self) -> bool {
        self.fetching
    }

    /// Whether any read has begun, so that an agent with nothing has been
    /// asked.
    pub(crate) fn has_read(&self) -> bool {
        self.has_read
    }

    /// Whether a read somebody pressed refresh for is under way.
    pub(crate) fn is_refreshing_by_hand(&self) -> bool {
        self.fetching && self.by_hand
    }

    /// Whether a read under way is one to be shown.
    #[cfg(test)]
    pub(crate) fn is_spinning(&self) -> bool {
        self.fetching && self.show_progress
    }

    /// The state as it stands, for the indicator and the panel to render.
    pub(crate) fn source_states(&self) -> Vec<SourceState> {
        self.sources.clone()
    }
}

/// Reads this machine's quota afresh after the user chose another account of
/// `provider`. Does nothing when no usage is shown.
pub fn account_changed(provider: Provider, cx: &mut App) {
    let Some(store) = cx.try_global::<GlobalAgentUsageStore>() else {
        return;
    };
    let store = store.0.clone();
    store.update(cx, |store, cx| store.read_new_account(provider, cx));
}

/// Takes Claude's numbers from the status line of a session that runs under the
/// account whose home is `account_home`, `None` for the CLI's own sign-in.
/// `session` is a folder of that session alone, by which its reports are told
/// from another's. Does nothing when no usage is shown, or Claude's is switched
/// off.
pub fn claude_status_line(
    session: &Path,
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
            store.take_live_claude(session, reported, account_home, sign_in, cx)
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
/// go on under, which is none of `refused`. See [`crate::account_switch::account_with_room`].
pub fn account_with_room(
    provider: Provider,
    spent_home: Option<std::path::PathBuf>,
    refused: Vec<Option<std::path::PathBuf>>,
    limit: agent_toolkit::usage_limits::UsageLimit,
    cx: &App,
) -> gpui::Task<anyhow::Result<Option<crate::AccountWithRoom>>> {
    let http_client = cx.http_client();
    let executor = cx.background_executor().clone();
    let (held, since) = cx
        .try_global::<GlobalAgentUsageStore>()
        .map(|store| {
            let store = store.0.read(cx);
            (
                store.seen_accounts(limit.model),
                store.resetting.out.since(),
            )
        })
        .unwrap_or_default();
    room_under_the_switch(ClaudeHolds::of_the_app(), cx, move |prompts| {
        crate::account_switch::account_with_room(
            provider,
            spent_home,
            refused,
            limit,
            held,
            prompts,
            http_client,
            executor,
            Utc::now(),
            since,
        )
    })
}

/// Has `find` look for a spare account with the user's switch already taken up
/// by `holds`, and tells of a switch it made.
fn room_under_the_switch<Finding>(
    holds: ClaudeHolds,
    cx: &App,
    find: impl FnOnce(KeychainPrompts) -> Finding + 'static,
) -> gpui::Task<anyhow::Result<Option<crate::AccountWithRoom>>>
where
    Finding: Future<
        Output = anyhow::Result<(
            Option<crate::AccountWithRoom>,
            Option<crate::account_switch::Switched>,
        )>,
    >,
{
    cx.spawn(async move |cx| {
        // Likewise the switch: this may be the first read of the session.
        cx.update(|cx| holds.set_polling(StatusBarSettings::get_global(cx).claude_usage_polling));
        // Made here when nothing has polled yet, so it is remembered all the same.
        let prompts = cx.update(|cx| cx.default_global::<KeychainPrompts>().clone());
        let (found, switched) = find(prompts).await?;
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
mod reach_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        codex,
        usage_parts::{Ask, Wanted, read_parts},
        usage_schedule::{self, Trigger},
    };
    #[cfg(unix)]
    use futures::FutureExt as _;
    use futures::channel::mpsc;
    use std::time::Duration;

    fn seconds(count: i64) -> chrono::Duration {
        chrono::Duration::seconds(count)
    }

    #[test]
    fn a_line_is_logged_when_the_reads_start_or_stop_failing() {
        use claude::Unavailable;

        let token = claude::TokenFingerprint::of("fake-token");
        let limited = Unavailable::RateLimited {
            retry_after: Some(Duration::from_secs(300)),
        };
        let longer = Unavailable::RateLimited {
            retry_after: Some(Duration::from_secs(900)),
        };
        let blink = Unavailable::Request("blink".into());
        let down = Unavailable::Request("down".into());
        let refused = Unavailable::Unauthorized(token);
        let level = |previous: Option<&Unavailable>, next: Option<&Unavailable>| {
            claude_switch::trouble_change(previous, next).map(|(level, _)| level)
        };

        assert_eq!(level(None, None), None);
        assert_eq!(level(None, Some(&limited)), Some(log::Level::Warn));
        assert_eq!(level(Some(&limited), Some(&longer)), None);
        assert_eq!(level(Some(&longer), None), Some(log::Level::Info));
        assert_eq!(level(Some(&blink), Some(&blink)), None);
        assert_eq!(level(Some(&blink), Some(&down)), Some(log::Level::Warn));
        assert_eq!(level(None, Some(&refused)), Some(log::Level::Warn));
        assert_eq!(level(Some(&refused), Some(&refused)), None);
    }

    /// A read of Claude as `apply_part` gets it, having failed with `trouble`.
    fn claude_failed(trouble: claude::Unavailable) -> Part {
        Part::Claude {
            outcome: Outcome::from_claude(Err(trouble.clone()), None),
            answer: Some(Err(trouble)),
            home: None,
            sign_in: None,
        }
    }

    #[gpui::test]
    fn a_rate_limit_puts_claude_off_until_the_server_said(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let now = Utc::now();
        store.update(cx, |store, cx| {
            store.apply_part(
                claude_failed(claude::Unavailable::RateLimited {
                    retry_after: Some(Duration::from_secs(1800)),
                }),
                now,
            );
            let states = store.states(StatusBarSettings::get_global(cx));
            let asks_claude = |trigger, after: i64| {
                usage_schedule::plan(&states, trigger, now + seconds(after))
                    .agents
                    .contains(&Agent::Claude)
            };
            for trigger in [Trigger::Activation, Trigger::Scheduled, Trigger::Retry] {
                assert!(!asks_claude(trigger, 1790), "{trigger:?}");
            }
            assert!(asks_claude(Trigger::Retry, 1810));
            assert!(asks_claude(Trigger::Manual, 1), "a person is not held back");
        });
    }

    #[gpui::test]
    fn a_sign_in_not_given_is_said_where_the_bar_is_empty(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| AgentUsageStore::test_new());
        store.update(cx, |store, _| {
            assert!(!store.says_why_nothing_is_shown());
            store.apply_part(
                claude_failed(claude::Unavailable::CredentialsUnanswered),
                Utc::now(),
            );
            assert!(store.says_why_nothing_is_shown());
            store.apply_part(
                claude_failed(claude::Unavailable::NoCredentials),
                Utc::now(),
            );
            assert!(!store.says_why_nothing_is_shown());
        });
    }

    /// The timer is held while a window is active and dropped when none is.
    ///
    /// Asked of gpui rather than of a set kept here, because closing a window
    /// fires no deactivation: a set would keep the dead id and this application
    /// would poll for ever on behalf of a window nobody has.
    #[gpui::test]
    fn the_timer_is_held_only_while_a_window_is_active(cx: &mut gpui::TestAppContext) {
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
                "one indicator reporting its window must not stop a timer the \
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
                "with no window active the timer must go, or it polls at a machine \
                 nobody is sitting at"
            );
        });
    }

    /// A store whose reads do no I/O: a host with no connected project, so
    /// every read fails at once. Its clock is the executor's.
    pub(super) fn timed_store(cx: &mut gpui::TestAppContext) -> Entity<AgentUsageStore> {
        init_settings(cx);
        cx.new(|cx| {
            let mut store = AgentUsageStore::test_for_host("Ubuntu-22.04");
            store.follow_test_clock(cx);
            store
        })
    }

    /// A window of the app, in front.
    pub(super) fn watched(cx: &mut gpui::TestAppContext) -> &mut gpui::VisualTestContext {
        let (_root, cx) = cx.add_window_view(|_, _| gpui::Empty);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx
    }

    pub(super) fn reads(
        store: &Entity<AgentUsageStore>,
        cx: &mut gpui::VisualTestContext,
    ) -> usize {
        store.read_with(cx, |store, _| store.reads.len())
    }

    pub(super) fn wait(cx: &mut gpui::VisualTestContext, after: u64) {
        cx.executor().advance_clock(Duration::from_secs(after));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_first_read_is_a_second_after_the_first_window(cx: &mut gpui::TestAppContext) {
        let store = timed_store(cx);
        let cx = watched(cx);
        for _ in 0..8 {
            store.update(cx, |store, cx| store.window_activated(cx));
        }
        assert_eq!(reads(&store, cx), 0);
        wait(cx, 1);
        assert_eq!(reads(&store, cx), 1, "eight indicators, one read");
    }

    /// Everything off, so that only the schedule's own times are seen.
    #[gpui::test]
    fn the_regular_poll_is_a_quarter_hour_after_the_last(cx: &mut gpui::TestAppContext) {
        let store = timed_store(cx);
        switch_every_usage_off(cx);
        let cx = watched(cx);
        store.update(cx, |store, cx| store.window_activated(cx));
        wait(cx, 1);
        let polled = |cx: &mut gpui::VisualTestContext| {
            store.read_with(cx, |store, _| store.last_polled_at())
        };
        let first = polled(cx).expect("the first read");

        wait(cx, 14 * 60 + 59);
        assert_eq!(polled(cx), Some(first));
        wait(cx, 2);
        let second = polled(cx).expect("the regular poll");
        assert!(second - first >= chrono::Duration::minutes(15), "{second}");
    }

    #[gpui::test]
    fn a_failed_read_is_tried_again_after_half_a_minute_then_a_minute(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = timed_store(cx);
        let cx = watched(cx);
        store.update(cx, |store, cx| store.window_activated(cx));
        wait(cx, 1);
        assert_eq!(reads(&store, cx), 1);

        // Due 30, 60 and 120 seconds after the read before.
        for (quiet, expected) in [(29, 2), (58, 3), (118, 4)] {
            wait(cx, quiet);
            assert_eq!(reads(&store, cx), expected - 1);
            wait(cx, 2);
            assert_eq!(reads(&store, cx), expected);
        }
    }

    #[gpui::test]
    fn no_timer_runs_and_nothing_is_read_while_no_window_is_active(cx: &mut gpui::TestAppContext) {
        let store = timed_store(cx);
        let cx = watched(cx);
        store.update(cx, |store, cx| store.window_activated(cx));
        wait(cx, 1);
        cx.deactivate_window();
        store.update(cx, |store, cx| store.window_deactivated(cx));

        wait(cx, 24 * 60 * 60);
        assert_eq!(reads(&store, cx), 1);
        store.update(cx, |store, cx| store.refresh_now(cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(!store.is_polling(), "a press sets no timer for nobody");
        });
    }

    /// Coming back reads what is five minutes old and no sooner, and a person
    /// is never made to wait.
    #[gpui::test]
    fn coming_back_reads_only_after_five_minutes(cx: &mut gpui::TestAppContext) {
        let store = timed_store(cx);
        let cx = watched(cx);
        store.update(cx, |store, cx| {
            store.refresh_now(cx);
            store.apply_parts(
                futures::stream::iter([
                    claude_part(windows(1), None),
                    codex_part(windows(2), None),
                ]),
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(reads(&store, cx), 1);

        wait(cx, 4 * 60 + 59);
        store.update(cx, |store, cx| store.window_activated(cx));
        cx.run_until_parked();
        assert_eq!(reads(&store, cx), 1);
        wait(cx, 2);
        store.update(cx, |store, cx| store.window_activated(cx));
        cx.run_until_parked();
        assert_eq!(reads(&store, cx), 2);

        store.update(cx, |store, cx| store.refresh_now(cx));
        cx.run_until_parked();
        assert_eq!(reads(&store, cx), 3);
    }

    /// A read asked for while another is under way follows it only when that
    /// one does not cover it and a person or the regular poll asked.
    #[gpui::test]
    fn a_read_under_way_holds_back_another(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let only = |agent| usage_schedule::Plan {
            agents: vec![agent],
            full: false,
        };
        store.update(cx, |store, cx| {
            store.read(only(Agent::Codex), false, false, cx);
            store.read(only(Agent::Codex), true, false, cx);
            assert_eq!(store.queued, None, "covered by the read under way");
            store.read(only(Agent::Claude), false, false, cx);
            assert_eq!(store.queued, None, "due again soon enough");
            store.read(only(Agent::Claude), true, false, cx);
            let queued = Queued {
                plan: only(Agent::Claude),
                forced: vec![Agent::Claude],
                pressed: false,
                by_hand: false,
            };
            assert_eq!(store.queued, Some(queued));
        });
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert_eq!(store.reads.len(), 2);
            assert!(!store.is_fetching());
        });
    }

    /// What a host that could not be asked answers for an agent.
    fn unreachable_host() -> Outcome {
        Outcome::Keep(Failure::new(
            FailureKind::Network,
            UNAVAILABLE_FOR_CONNECTION,
        ))
    }

    pub(super) fn a_window(percent: u8) -> crate::UsageWindow {
        crate::UsageWindow {
            percent,
            resets_at: None,
            label: None,
            kind: crate::WindowKind::Session,
            short_of_full: false,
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
            claude: Ask::Read,
            codex: Ask::Read,
            local_shown: LocalAgent::ALL.to_vec(),
            local_due: LocalAgent::ALL.to_vec(),
            handed: Vec::new(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
            holds: Default::default(),
            resets: Default::default(),
            watch: Default::default(),
            codex_guard: Default::default(),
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
            Outcome::Windows(vec![a_window(12)].into()),
            now,
        );
        let shown = copilot(&store);
        assert!(!shown.absent);
        assert_eq!(shown.windows, vec![a_window(12)]);

        store.apply_local(
            LocalAgent::Copilot,
            Outcome::Keep(crate::Failure::from("blink")),
            now,
        );
        assert_eq!(
            copilot(&store).windows,
            vec![a_window(12)],
            "a blink keeps the numbers"
        );

        store.apply_local(LocalAgent::Copilot, Outcome::Absent, now);
        let gone = copilot(&store);
        assert!(gone.absent && gone.windows.is_empty() && gone.failure.is_none());
        assert!(!store.source_at(0).absent && !store.source_at(1).absent);
    }

    #[test]
    fn numbers_do_not_outlive_the_account_they_are_of() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        let full = || Outcome::Windows(vec![a_window(100)].into());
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

    pub(super) async fn local_project(cx: &mut gpui::TestAppContext) -> Entity<Project> {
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
                Outcome::Windows(vec![a_window(71)].into()),
                Outcome::Keep(crate::Failure::from("unchanged")),
                now,
            );
        });
        local_store.update(cx, |store, _| {
            store.apply(
                Outcome::Windows(vec![a_window(4)].into()),
                Outcome::Keep(crate::Failure::from("unchanged")),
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
            (Some(unreachable_host()), Some(unreachable_host()),)
        );
    }

    /// A host whose command cannot be built is unavailable, and nothing is
    /// read in its place.
    #[gpui::test]
    async fn a_host_that_cannot_be_built_reads_nothing_here(cx: &mut gpui::TestAppContext) {
        let outcomes = read_all(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                connection: "Ubuntu-22.04".into(),
                host: Task::ready(Err(anyhow::anyhow!("Ubuntu-22.04 is not connected"))),
            },
            cx,
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude, outcomes.codex);
        assert_eq!(
            outcomes,
            (Some(unreachable_host()), Some(unreachable_host()),)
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
                connection: "Ubuntu-22.04".into(),
                host: Task::ready(Ok(disconnected)),
            },
            cx,
        )
        .await;
        assert_local_agents_are_absent(&outcomes);
        let outcomes = (outcomes.claude, outcomes.codex);
        let unreachable = Some(Outcome::Keep(
            Failure::new(FailureKind::Network, UNAVAILABLE_FOR_CONNECTION)
                .on_host(Some("Ubuntu-22.04")),
        ));
        assert_eq!(
            outcomes,
            (unreachable.clone(), unreachable),
            "a host that could not run the read is unavailable, not signed out"
        );

        for (outcome, label) in [
            (
                Outcome::from_claude(
                    Err(claude::Unavailable::NoCredentials),
                    Some("Ubuntu-22.04"),
                ),
                "Sign in again",
            ),
            (
                Outcome::from_codex(Err(codex::Unavailable::NotInstalled), Some("Ubuntu-22.04")),
                "Usage unavailable",
            ),
        ] {
            let Outcome::Clear(failure) = outcome else {
                panic!("nothing to keep on a host with no sign-in: {outcome:?}");
            };
            let agent = if label == "Sign in again" {
                project::CLAUDE_CODE_AGENT_ID
            } else {
                project::CODEX_AGENT_ID
            };
            let copy = crate::status_copy(agent, &failure);
            assert_eq!(copy.label.as_str(), label, "no host name in the label");
            assert!(copy.detail.contains("Ubuntu-22.04"), "{}", copy.detail);
        }

        let Outcome::Clear(here) =
            Outcome::from_claude(Err(claude::Unavailable::NoCredentials), None)
        else {
            panic!("no sign-in on this machine clears");
        };
        assert_eq!(here.kind, FailureKind::MissingCredentials);
        assert_eq!(here.host, None);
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
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let now = Utc::now();
        let waiting = store.update(cx, |store, _| {
            store.apply_part(
                claude_failed(claude::Unavailable::RateLimited {
                    retry_after: Some(Duration::from_secs(600)),
                }),
                now,
            );
            store.pace(0)
        });
        let pace = |provider, cx: &mut gpui::TestAppContext| {
            store.update(cx, |store, cx| store.read_switched_account(provider, cx));
            cx.run_until_parked();
            store.read_with(cx, |store, _| store.pace(0))
        };

        assert_eq!(pace(Provider::Codex, cx), waiting);
        assert!(!waiting.may_ask(now));
        assert!(pace(Provider::Claude, cx).may_ask(now));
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

        store.update(cx, |store, cx| store.read_new_account(Provider::Claude, cx));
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
            store.update(cx, |store, cx| store.run(Trigger::Scheduled, cx));
            cx.run_until_parked();
        }

        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    pub(crate) fn init_settings(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    /// Leaves Claude and Codex, whose homes a test makes up. The others' readers
    /// look into this machine's own folders and run its own CLIs, so a test of
    /// this machine's store must never start them.
    pub(crate) fn switch_local_usage_off(cx: &mut gpui::TestAppContext) {
        use gpui::UpdateGlobal as _;
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let status_bar = content.status_bar.get_or_insert_default();
                    status_bar.copilot_usage_button = Some(false);
                    status_bar.antigravity_usage_button = Some(false);
                    status_bar.opencode_go_usage_button = Some(false);
                    status_bar.gemini_usage_button = Some(false);
                    status_bar.cursor_usage_button = Some(false);
                    status_bar.minimax_usage_button = Some(false);
                    status_bar.zcode_usage_button = Some(false);
                    status_bar.deepseek_usage_button = Some(false);
                    status_bar.grok_usage_button = Some(false);
                    status_bar.kimi_usage_button = Some(false);
                    status_bar.mistral_vibe_usage_button = Some(false);
                    status_bar.muse_usage_button = Some(false);
                });
            });
        });
    }

    pub(super) fn switch_every_usage_off(cx: &mut gpui::TestAppContext) {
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

    /// A read the timer or a focused window made is nobody's to wait for,
    /// so it turns nothing; one a person asked for does. A host with no
    /// connected project is read through nothing, so these reads do no I/O.
    #[gpui::test]
    fn only_the_first_read_and_one_asked_for_spin(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let state = |cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| (store.is_fetching(), store.is_spinning()))
        };

        let poll = |cx: &mut gpui::TestAppContext| {
            store.update(cx, |store, cx| store.run(Trigger::Scheduled, cx));
        };

        store.update(cx, |store, cx| store.run(Trigger::Activation, cx));
        assert_eq!(state(cx), (true, true), "the first load");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false), "its answer was applied");

        poll(cx);
        assert_eq!(state(cx), (true, false), "a background read");
        cx.run_until_parked();

        store.update(cx, |store, cx| store.refresh_now(cx));
        assert_eq!(state(cx), (true, true), "a person asked");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false), "its answer was applied");

        poll(cx);
        store.update(cx, |store, cx| store.refresh_now(cx));
        assert_eq!(state(cx), (true, true), "asked during a background read");
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false), "its answer was applied");

        poll(cx);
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
        use gpui::UpdateGlobal as _;
        init_settings(cx);
        // Claude alone is asked: a read of another agent would go on.
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .status_bar
                        .get_or_insert_default()
                        .codex_usage_button = Some(false);
                });
            });
        });
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        store.update(cx, |store, cx| store.refresh_now(cx));
        assert!(store.read_with(cx, |store, _| store.is_spinning()));

        // With nothing left to read, no new read takes the old one's place.
        switch_every_usage_off(cx);
        store.update(cx, |store, cx| store.read_new_account(Provider::Claude, cx));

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

        store.update(cx, |store, cx| {
            store.follow_test_clock(cx);
            store.set_last_polled_at(Some(store.now(cx)));
            store.arm(cx);
        });
        cx.run_until_parked();
        assert_eq!(redraws.get(), 0, "not before the interval is up");

        for expected in 1..=2 {
            cx.executor().advance_clock(polling::REDRAW_INTERVAL);
            cx.run_until_parked();
            assert_eq!(redraws.get(), expected, "one redraw an interval");
        }

        cx.deactivate_window();
        cx.executor().advance_clock(polling::REDRAW_INTERVAL * 3);
        cx.run_until_parked();
        assert_eq!(redraws.get(), 2, "nothing is redrawn for nobody");
    }

    pub(super) fn claude_part(outcome: Outcome, home: Option<Option<PathBuf>>) -> Part {
        Part::Claude {
            outcome,
            answer: None,
            home,
            sign_in: None,
        }
    }

    pub(super) fn codex_part(outcome: Outcome, home: Option<Option<PathBuf>>) -> Part {
        Part::Codex {
            outcome,
            home,
            sign_in: None,
        }
    }

    pub(super) fn windows(percent: u8) -> Outcome {
        Outcome::Windows(vec![a_window(percent)].into())
    }

    /// A read under way whose answers the test hands over one at a time. The
    /// store is a remote host's, so nothing about it touches this machine.
    pub(super) fn read_under_way(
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

    pub(super) fn answer(
        parts: &mpsc::UnboundedSender<Part>,
        part: Part,
        cx: &mut gpui::TestAppContext,
    ) {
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
            claude: Ask::Read,
            codex: Ask::Off,
            local_shown: Vec::new(),
            local_due: Vec::new(),
            handed: Vec::new(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
            holds: Default::default(),
            resets: Default::default(),
            watch: Default::default(),
            codex_guard: Default::default(),
        };
        let mut parts = std::pin::pin!(read_parts(
            FetchTarget::Host {
                label: "Ubuntu-22.04".into(),
                connection: "Ubuntu-22.04".into(),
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
                claude_part(
                    Outcome::Keep(crate::Failure::from("blink")),
                    Some(work.clone()),
                ),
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
                codex_part(
                    Outcome::Keep(crate::Failure::from("blink")),
                    Some(work.clone()),
                ),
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
            claude_part(
                Outcome::Keep(crate::Failure::from("the request timed out")),
                None,
            ),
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
                store
                    .source_at(0)
                    .failure
                    .as_ref()
                    .map(|failure| failure.message.as_str()),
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
        store.update(cx, |store, cx| store.read_new_account(Provider::Claude, cx));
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

    /// What a window coming back would read: nothing here is run.
    #[gpui::test]
    fn a_local_agent_is_read_once_its_answer_is_five_minutes_old(cx: &mut gpui::TestAppContext) {
        init_settings(cx);
        show_only_antigravity(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let now = Utc::now();
        let antigravity = Agent::Local(LocalAgent::Antigravity);
        let due = |trigger, after: i64, cx: &mut gpui::TestAppContext| {
            store.update(cx, |store, cx| {
                let states = store.states(StatusBarSettings::get_global(cx));
                usage_schedule::plan(&states, trigger, now + seconds(after)).agents
            })
        };

        assert_eq!(due(Trigger::Activation, 0, cx), vec![antigravity]);
        store.update(cx, |store, _| {
            store.apply_local(LocalAgent::Antigravity, windows(12), now)
        });
        assert_eq!(due(Trigger::Activation, 299, cx), Vec::new());
        assert_eq!(due(Trigger::Activation, 300, cx), vec![antigravity]);
        assert_eq!(due(Trigger::Manual, 1, cx), vec![antigravity]);

        switch_every_usage_off(cx);
        assert_eq!(due(Trigger::Activation, 2, cx), Vec::new());
        show_only_antigravity(cx);
        assert_eq!(
            due(Trigger::Activation, 3, cx),
            vec![antigravity],
            "switched off and on again, it is read at once"
        );
    }

    /// Nothing is due here, so nothing of this machine's is read.
    #[gpui::test]
    async fn an_agent_not_due_keeps_its_numbers(cx: &mut gpui::TestAppContext) {
        let now = Utc::now();
        let wanted = Wanted {
            claude: Ask::Off,
            codex: Ask::Off,
            local_shown: vec![LocalAgent::Antigravity],
            local_due: Vec::new(),
            handed: Vec::new(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
            holds: Default::default(),
            resets: Default::default(),
            watch: Default::default(),
            codex_guard: Default::default(),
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
                .find(|source| source.agent.as_ref() == agent.row().id)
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
                    source
                        .failure
                        .as_ref()
                        .map(|failure| failure.message.as_str()),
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
