use crate::agent_attention::AgentAttention;
use crate::agent_tabs;
use crate::subagent_transcript::SubagentTranscripts;
use crate::{RenameAgent, RestartAgentWithoutPrompts, ShowSubagentTranscripts};
use crate::{agent_color, agent_icon, agent_working_color};
use agent_sessions::{AgentCommand, AgentKind, Fork, PermissionModeScan};
use editor::Editor;
use gpui::{
    AnyElement, App, AsyncWindowContext, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use i18n::{Message, mark, t, tr, tr_message, translate};
use project::agent_bypass::BypassCheck;
use project::agent_server_store::AgentServerStore;
use project::agent_session_host::AgentSessionHost;
use project::{AgentBinary, AgentBinaryMissing, AgentId, Project, builtin_agent};

use crate::hibernation::{Facts, IdleWatch};
use crate::hosted::{HostedTab, LeftRunning};
use crate::orchestration::ModelChoice;
use crate::permission_bypass::{BypassHost, PermissionBypassStore};
use crate::subagents::{
    ScanRequest, SubagentPass, SubagentTracker, SuccessorSearch, agent_reports_turns,
};
use crate::turn_tracker::{
    SilenceWatch, TurnEvent, TurnPass, TurnTracker, approval_is_quiet, approval_next,
    screen_asks_for_approval,
};
use agent_sessions::{SessionSummary, SubagentSummary};
use futures::{FutureExt as _, future::Shared};
use project::hosted_terminals::HostedAs;
use task::{HideStrategy, RevealStrategy, SpawnInTerminal, TaskId};
use terminal::Terminal;
use terminal_view::TerminalView;
use ui::{AgentTypingMark, CommonAnimationExt as _, Tooltip, prelude::*};
use workspace::{Pane, Workspace};
use zode_actions::agent::{AgentViewMode, PermissionPrompts};

use std::process::ExitStatus;
use std::sync::Arc;
use util::ResultExt as _;

mod tab_glyph;
mod terminal_tab;
mod usage_limit;
pub(crate) use usage_limit::is_menu;

/// Which launch of a tab's CLI is running and how many turns have ended in the
/// tab: the same as before for as long as nothing began anew.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LaunchAndTurns {
    pub(crate) launch: u64,
    pub(crate) ended: u64,
    /// How many of them the user broke off.
    pub(crate) interrupted: u64,
}

/// Whether that many writes inside [`RESPONDING_WINDOW`] means an answer is
/// being produced. Split out so the threshold can be held against the two
/// rates it has to separate -- see the tests.
///
/// Public because `keep_awake` needs the identical "is it producing output"
/// test this crate applies to agents, and copying the threshold into a second
/// crate would let the two rules drift apart. This is the one place the rule
/// is allowed to live.
pub fn responding_at(writes_in_window: usize) -> bool {
    writes_in_window >= RESPONDING_WRITES
}

/// Whether a session should read as answering.
///
/// A subagent counts. Its output reaches the same pty, but not at the same rate:
/// a CLI waiting on one repaints a spinner once or twice a second, which is
/// under the threshold [`responding_at`] needs, so the mark would go dark for
/// the minutes a subagent takes. The session is working the whole time.
///
/// `working` gates both terms rather than sitting beside them. A running
/// subagent is one that was spawned with no result reported, read from the
/// parent's transcript — so a CLI killed mid-flight leaves a record that never
/// completes. Ungated, that record would read as answering for the rest of the
/// session, and `keep_awake` would hold the display lit for all of it.
///
/// A free function so the rule can be asserted without a process, a pty or a
/// clock: it is the whole difference between a mark that follows one answer and
/// one that follows a live tab.
fn answering_now(working: bool, responding: bool, a_subagent_is_running: bool) -> bool {
    working && (responding || a_subagent_is_running)
}

/// The window the agent's pty writes are counted over.
pub const RESPONDING_WINDOW: std::time::Duration = std::time::Duration::from_millis(1000);

/// How many writes inside [`RESPONDING_WINDOW`] mean the agent is answering.
///
/// The number exists because "wrote something" was not enough: these CLIs
/// repaint while idle -- a cursor, a hint, a token counter -- and any single
/// write made the mark flicker from ready to busy while nothing was being
/// asked or answered.
///
/// A repaint of that kind arrives once or twice a second. An agent producing a
/// response writes far more often than that: the terminal coalesces on a 4ms
/// timer, so even a spinner being animated while the model thinks clears this
/// easily. Eight is comfortably above the idle rate and comfortably below the
/// working one, which is the only property it needs.
pub const RESPONDING_WRITES: usize = 8;

/// How often a live tab re-asks whether its agent is answering.
///
/// Polled rather than driven by an event, for the reason the branch panel's own
/// tick gives: nothing happens when an agent starts or stops answering except
/// the rate at which a pty is written to, and there is no event for a rate.
///
/// Matched to the branch panel's 250ms so the same fact does not appear in two
/// places a quarter of a second apart.
const ACTIVITY_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// How long between subagent scans.
///
/// Slower than the mark's own tick because it costs file reads, and because
/// what it watches moves at human speed: a subagent starting or finishing is
/// not a four-times-a-second event.
const SUBAGENT_SCAN_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// The window the pty is counted over to decide it has gone quiet enough, with
/// a tool call outstanding, for the screen to be read for a permission dialog.
///
/// Three seconds because a dialog is not silent: measured against a real
/// `claude` waiting on a Bash approval and on a file-create approval, it
/// repaints about 1.7 times a second, steady for twenty-five seconds. How many
/// writes in this window count as quiet is [`approval_is_quiet`]'s to say.
const APPROVAL_QUIET: std::time::Duration = std::time::Duration::from_secs(3);

/// How often the screen is read for a dialog at most. Reading it copies the
/// terminal's content, which is worth doing once a second and not four times.
const APPROVAL_READ_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

const APPROVAL_READ_TICKS: u32 =
    (APPROVAL_READ_INTERVAL.as_millis() / ACTIVITY_TICK.as_millis()) as u32;

pub struct AgentView {
    /// Set at launch from the probed OpenCode version: `--standalone` gives the
    /// CLI a server of its own.
    runs_private_server: bool,
    /// Which session this tab belongs to, and what that session was called when
    /// the tab opened onto it. See [`SessionOrigin`].
    origin: SessionOrigin,
    agent: AgentId,
    display_name: SharedString,
    /// What the user called this session, if they named it. Two Claude Code tabs
    /// are otherwise the same word twice, which is no help in telling apart the
    /// two conversations the `+` menu exists to let you run.
    custom_name: Option<SharedString>,
    /// Whether the process this tab is showing was spawned with a permission
    /// bypass flag. Read through [`Self::runs_without_prompts`].
    ///
    /// Recorded at spawn and never recomputed. Reading
    /// `PermissionBypassStore` at render time would report what is true *now*,
    /// so switching the checkout's toggle off would unmark a tab whose agent is
    /// still running unprompted. An argv cannot be edited after the fact and
    /// this field must not either.
    bypassed: bool,
    /// What this tab was *asked* for when it was opened, kept for the life of
    /// the tab so a retry after a missing binary asks for the same thing again.
    ///
    /// A request, where `bypassed` is an outcome: this says what was wanted,
    /// that says what the argv actually carried.
    requested_prompts: PermissionPrompts,
    /// The permission mode this launch is known to run in, written down or not
    /// yet: what the session the CLI moves on to is in. See
    /// [`Self::record_permission_mode`].
    launch_mode: Option<String>,
    /// The session and mode this tab last wrote down, once the write landed,
    /// so the same mode is not written twice and a failed write is retried.
    recorded_mode: Option<(String, persistence::StoredMode)>,
    /// Bumped with every launch, so a mode read for one launch is not written
    /// down for the next.
    launch_generation: u64,
    /// Counted over every launch.
    turns_ended: u64,
    turns_interrupted: u64,
    /// Set while this launch runs in a mode other than the one its session was
    /// left in -- a bypass that could not be restored -- to the transcript
    /// offset that fallback is counted from. While it is, a `default` the CLI
    /// reports is this editor's fallback, not the user's choice, and is not
    /// written down over the mode they chose; another mode picked since is.
    /// Cleared when the CLI moves to another session, which never fell back.
    fell_back_since: Option<u64>,
    /// The session's transcript on this machine, once known.
    transcript: Option<std::path::PathBuf>,
    rename_editor: Option<Entity<Editor>>,
    _rename_subscription: Option<Subscription>,
    mode: AgentViewMode,
    state: State,
    project: Entity<Project>,
    /// Where this tab's sessions are read: this machine's stores for a local
    /// project, the remote server's for a remote one, and nowhere for a
    /// collaboration guest's. Held for the life of the tab, so its pollers ask
    /// one host rather than building one per tick; a project does not move
    /// between hosts.
    session_host: Option<AgentSessionHost>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    self_handle: WeakEntity<Self>,
    _startup: Option<Task<()>>,
    /// The MCP servers the running agent was pointed at, kept alive for as long as that agent may call it.
    _mcp_servers: Option<crate::agent_browser_launch::McpKeepAlive>,
    /// The agent's own word on its permission dialog, for an agent on this
    /// machine. Read before the screen, which is the fallback. For an agent
    /// with no transcript to follow, its hooks also say when turns start and
    /// end.
    agent_hooks: Option<crate::agent_hooks::AgentHooks>,
    /// Watching the agent's CLI for the moment it ends, so the tab can hand back
    /// a shell.
    ///
    /// A field rather than detached: a tab closed while the agent is still
    /// running has to stop watching, or it builds a shell for a view that is
    /// already gone. Reused afterwards for the build itself, which the completed
    /// watch no longer needs.
    _exit_watch: Option<Task<()>>,
    /// The exit code of a CLI that ended in failure, shown above its output
    /// until the tab starts again.
    failed_exit: Option<i32>,
    /// Carries the shell's own `CloseItem` outward. See [`AgentView::hand_back_a_shell`].
    _shell_close: Option<Subscription>,
    /// Whether the agent was answering as of the last [`ACTIVITY_TICK`].
    ///
    /// A sampled field rather than a call at draw time, for two reasons. The
    /// mark it drives animates, and an animation re-renders the *pane* on every
    /// frame — so a render-time [`Self::is_responding`] would walk the
    /// terminal's write history sixty times a second to answer a question that
    /// changes four times a second. And a field is settable, which is the only
    /// way the rules drawn from it can be tested: making `is_responding` true
    /// needs a real pty.
    responding: bool,
    /// Polls [`Self::is_responding`] while this tab's agent is alive. See
    /// [`AgentView::track_responding`].
    _activity_tick: Option<Task<()>>,
    /// Reads the session's subagents while its agent is alive, on its own beat.
    /// See [`AgentView::track_subagents`].
    _subagent_tick: Option<Task<()>>,
    /// This session's subagents, and which of them are still working. Followed
    /// by the same tick, at a slower cadence — see [`SUBAGENT_SCAN_EVERY`].
    subagents: SubagentTracker,
    /// Where this session's turn stands, folded from the transcript and the
    /// screen. Only fed when [`Self::reports_turns`]; untouched by
    /// `is_answering`, which other readers depend on keeping its meaning.
    turns: TurnTracker,
    /// Notices a transcript that never produces a turn mark. See
    /// [`SilenceWatch`].
    turn_silence: SilenceWatch,
    /// Ticks since the screen was last read for a permission dialog.
    ticks_since_screen_read: u32,
    /// Whether a finished turn is waiting for the user to look. Only fed when
    /// [`Self::reports_turns`]: for every other tab the pty write rate cannot
    /// tell an answer from a user typing, and a badge must not light from a
    /// guess.
    attention: AgentAttention,
    /// Whether keyboard focus is inside this tab while its window is active.
    in_view: bool,
    /// Set when the tick finds the CLI no longer running, cleared when the
    /// tab's state is reset for a new one. The transcript pass can still
    /// deliver an `Ended` after that, and an unread flag set then would have
    /// no tick left to retract it.
    cli_gone: bool,
    /// Stands in for a live pty task, which a test has no process to provide.
    #[cfg(any(test, feature = "test-support"))]
    cli_alive_for_tests: bool,
    /// What [`AgentViewEvent::Attention`] last reported, so it fires on a
    /// change and not on every pass that re-derives the same answer.
    attention_shown: bool,
    _attention_watch: Vec<Subscription>,
    idle: IdleWatch,
    /// Typing the prompt this tab was opened to run, until it is sent.
    _first_prompt: Option<Task<()>>,
    /// The usage limit the agent stopped at, while it stands there.
    limit: Option<usage_limit::StoppedAtLimit>,
    limit_memory: usage_limit::LimitMemory,
    /// The window the tab was last started or drawn in.
    window: Option<gpui::AnyWindowHandle>,
    /// The config home this launch was pointed at, when the user's chosen
    /// account is not the CLI's own sign-in.
    /// Set while the agent host runs this tab's agent.
    hosted: Option<HostedTab>,
    /// The tab was closed, rather than dropped with its window.
    pub(crate) closed_by_user: std::cell::Cell<bool>,
    account_home: Option<std::path::PathBuf>,
    /// The background agent this tab ran before, on its way out. The next one
    /// may take up the same session, and waits for it.
    ending: Option<Shared<Task<()>>>,
    /// Why the task the tab was opened for never reached its agent.
    undelivered: Option<Message>,
    /// The CLI asks the user something before it takes that task.
    held_at_start: bool,
    /// The session this tab ran last, as [`crate::hosted::session_key`] names it.
    ran_session: Option<String>,
    /// When its CLI ended by itself: another may have gone on with it since.
    ran_until: Option<std::time::SystemTime>,
    /// When something was last typed as this agent reported to another, and when
    /// Zode itself last typed. Anything else is the user's.
    input_when_reported: Option<std::time::Instant>,
    own_input_at: Option<std::time::Instant>,
    used_before_approval: bool,
    /// The launch nobody watches that this tab is running, when its CLI did not
    /// say which session it writes.
    unattended_launch: Option<UnattendedLaunch>,
    owed_sessions: OwedSessions,
}

/// The sessions a running CLI moved to that must ask when they are opened again
/// and are not known to be on disk as such. Its start can no longer be refused,
/// so they are saved again at every look until that lands.
#[derive(Default)]
struct OwedSessions {
    ids: collections::HashSet<String>,
    looked_at: Option<std::time::Instant>,
}

struct UnattendedLaunch {
    /// What it is on record under. See [`unattended_sessions::Launch`].
    id: String,
    looked_at: Option<std::time::Instant>,
}

/// How long a launch is left alone after a look for its sessions. Its agent
/// stops many times in one answer, and a look reads the CLI's whole store.
const LOOK_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

enum State {
    Starting,
    Terminal(Entity<TerminalView>),
    /// The agent's own CLI is not on this machine. Carries what the install
    /// screen needs, so the view never has to ask which agent it is showing for.
    MissingBinary(AgentBinaryMissing),
    /// What the tab was opened onto is not there to open, and nothing honest
    /// can stand in for it. Two ways in:
    ///
    /// - A tab that owns a session id, whose store no longer holds it, for an
    ///   agent that cannot be told to start one under that id. That is Codex and
    ///   Copilot only: Claude's `--session-id` means `new_session_command` always
    ///   answers, so this branch is unreachable for a Claude tab — deliberately
    ///   left as a real state rather than an assertion, so the day Claude drops
    ///   that flag this simply starts working.
    /// - A fork whose source is gone from the store or cannot be read from it.
    ///   Any agent that can fork gets here, Claude included, because a fork has
    ///   no id of its own to start fresh under.
    ///
    /// Silently opening a blank session instead would be worse: a tab that looks
    /// like a continuation or a branch and has none of the context is the failure
    /// this whole feature exists to prevent.
    SessionGone,
    Failed(Message),
    /// The agent's CLI ended and the tab handed back a shell in its folder.
    ///
    /// Still this agent's tab: the name, the icon and the session origin are all
    /// untouched, so the existing restart runs the same launch again. For a
    /// tracked tab that is the same conversation; for a fork it is a new branch
    /// off the same source, since the branch the CLI minted was never recorded.
    /// The only thing that changed is what the pty holds.
    Shell(Entity<TerminalView>),
    /// The agent sat idle and its CLI was ended to free what it held. Looking
    /// at the tab starts it again on the same session.
    Hibernated,
}

pub enum AgentViewEvent {
    UpdateTab,
    /// The agent started or stopped answering, so the tab has a different mark
    /// to draw.
    ///
    /// Separate from [`Self::UpdateTab`] because the two differ in what they
    /// are worth writing down: a rename belongs in the persisted row, and an
    /// agent drawing breath does not. `should_serialize` is where that split
    /// is spent — see its doc.
    Activity,
    /// The turn started or ended, or a permission dialog appeared or went
    /// away. Only raised for a tab that [reports turns](AgentView::reports_turns).
    ///
    /// Worth nothing in the persisted row and nothing to the pane, so neither
    /// `should_serialize` nor `to_item_events` has anything to do with it.
    Turn(TurnEvent),
    /// [`AgentView::needs_attention`] changed. Raised on the change only.
    ///
    /// Like `Turn`, worth nothing in the persisted row and nothing to the pane.
    Attention,
    /// The shell this tab handed back has exited, so the tab goes with it.
    Close,
}

/// The root of the Git checkout `directory` is in, on this machine.
pub(crate) fn checkout_around(directory: &std::path::Path) -> Option<&std::path::Path> {
    directory
        .ancestors()
        .find(|directory| directory.join(".git").exists())
}

impl AgentView {
    /// Brings this agent's tab forward — the response to accepting a
    /// notification.
    ///
    /// The tab is activated where it stands rather than moved: someone who split
    /// the agent out into its own pane put it there deliberately, and answering a
    /// notification is no reason to undo that.
    ///
    /// `agent` is not optional, and taking "whichever tab comes first" here would
    /// be wrong rather than merely loose. The dock version of this revealed the
    /// whole column, which held every open agent at once, so the question never
    /// arose; a tab is one item and only one can be in front, so a notification
    /// from Codex must not surface a Claude Code tab that happens to be earlier in
    /// pane order.
    pub fn activate_for_agent(
        workspace: Entity<Workspace>,
        agent: &AgentId,
        window: &mut Window,
        cx: &mut App,
    ) {
        workspace.update(cx, |workspace, cx| {
            let Some(view) = workspace
                .items_of_type::<AgentView>(cx)
                .find(|view| view.read(cx).is_agent(agent))
            else {
                return;
            };
            workspace.activate_item(&view, true, true, window, cx);
        });
    }

    /// Public because the rail asks it: a button is lit when a tab for its agent
    /// is open, and the rail lives in another crate.
    /// The session this tab is writing, when it owns one.
    ///
    /// `None` for an untracked tab -- an agent without `--session-id` writes a
    /// transcript this editor cannot name, so nothing can be matched to it.
    pub fn session_id(&self) -> Option<&str> {
        match &self.origin.intent {
            SessionIntent::Untracked | SessionIntent::Fork(_) => None,
            SessionIntent::Tracked(id) => Some(id),
        }
    }

    /// The folder this tab was opened to start in, when it was given one
    /// rather than the project's first.
    pub fn start_in(&self) -> Option<&std::path::Path> {
        self.origin.start_in.as_deref()
    }

    /// This tab's agent, for the vendor mark and colour a list wants to draw.
    pub fn agent_id(&self) -> &AgentId {
        &self.agent
    }

    pub fn is_agent(&self, agent: &AgentId) -> bool {
        &self.agent == agent
    }

    /// The workspace this tab lives in.
    ///
    /// Public for `agent_notify`, which needs it so a clicked notification can
    /// bring the right tab forward through [`Self::activate_for_agent`].
    pub fn workspace(&self) -> WeakEntity<Workspace> {
        self.workspace.clone()
    }
}

impl EventEmitter<AgentViewEvent> for AgentView {}

impl AgentView {
    /// Routes a rail click to a tab of the editor.
    ///
    /// The agent is an item of the centre panes, so it lands wherever the editor's
    /// own items land — beside the file being read, in one tab bar with it.
    pub fn open(
        workspace: &mut Workspace,
        agent: &str,
        mode: Option<AgentViewMode>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        Self::open_inner(
            workspace,
            agent,
            mode,
            false,
            PermissionPrompts::AsConfigured,
            window,
            cx,
        );
    }

    /// Same, but always starts a fresh session even if one is already running.
    ///
    /// The `+` menu in the tab bar is the only caller: opening a second session
    /// is a deliberate act, so nothing that could be a stray click reaches it.
    pub fn open_new(
        workspace: &mut Workspace,
        agent: &str,
        mode: Option<AgentViewMode>,
        prompts: PermissionPrompts,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        Self::open_inner(workspace, agent, mode, true, prompts, window, cx);
    }

    /// Starts a fresh thread in a pane the caller names.
    ///
    /// For panes that are not the editor's -- the floating window is the only
    /// caller today. Always a new thread, and never the one already running: an
    /// item lives in exactly one pane, so reusing an open thread would move it
    /// out of wherever somebody left it.
    pub fn open_in_pane(
        workspace: &mut Workspace,
        pane: Entity<Pane>,
        agent: &str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        Self::open_into(
            workspace,
            agent,
            None,
            true,
            PermissionPrompts::AsConfigured,
            Some(pane),
            window,
            cx,
        );
    }

    fn open_inner(
        workspace: &mut Workspace,
        agent: &str,
        mode: Option<AgentViewMode>,
        always_new: bool,
        prompts: PermissionPrompts,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        Self::open_into(
            workspace, agent, mode, always_new, prompts, None, window, cx,
        );
    }

    /// The one body behind every entry point above.
    ///
    /// `destination` of `None` means the workspace's active pane, which is what
    /// every caller but the floating window wants.
    fn open_into(
        workspace: &mut Workspace,
        agent: &str,
        mode: Option<AgentViewMode>,
        always_new: bool,
        prompts: PermissionPrompts,
        destination: Option<Entity<Pane>>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let agent_id = AgentId::new(agent.to_string());
        let project = workspace.project().clone();
        let db = persistence::AgentViewDb::global(cx);
        let stored_agent = agent_id.to_string();
        // Deferred through `spawn_in` rather than run here, and not only to await
        // the remembered mode: this body is reached from a `register_action`
        // handler, which holds the workspace leased. Reaching back through the
        // handle under that lease aborts the process — a trap this crate has paid
        // for more than once.
        cx.spawn_in(window, async move |workspace, cx| {
            let remembered = cx
                .background_executor()
                .spawn(async move { db.preferences(stored_agent) })
                .await
                .log_err()
                .flatten()
                .unwrap_or_default();

            workspace
                .update_in(cx, |workspace, window, cx| {
                    // A choice is what gets remembered; a plain click never
                    // overwrites the very preference it just read.
                    let chosen = mode;
                    let mode = chosen
                        .or_else(|| remembered.as_deref().map(mode_from_name))
                        .unwrap_or_default();
                    if chosen.is_some() {
                        remember_mode(&agent_id, mode, cx);
                    }

                    // A plain click comes back to the session already running,
                    // wherever its tab ended up — including a pane the user split
                    // it out into. Starting a second process for the same agent is
                    // `open_new`'s job, and only the `+` menu reaches that.
                    if !always_new && let Some(view) = Self::already_open(workspace, &agent_id, cx)
                    {
                        workspace.activate_item(&view, true, true, window, cx);
                        view.update(cx, |view, cx| view.show(window, cx));
                        return;
                    }

                    // Tracked, but with no name to inherit: a fresh tab has no
                    // transcript behind it yet, so it stays called after its agent.
                    let origin = SessionOrigin::for_new_tab(&agent_id);
                    let view = cx.new(|cx| {
                        Self::new(
                            agent_id,
                            mode,
                            project,
                            workspace.weak_handle(),
                            origin,
                            prompts,
                            window,
                            cx,
                        )
                    });
                    // The active pane, so the agent arrives beside whatever is
                    // being read rather than in a place of its own. The other
                    // half of that bargain is that a file opened from here joins
                    // the same tab bar — which is the point, not a leak.
                    //
                    // Unless a caller named somewhere else, which only a pane
                    // outside the editor ever does.
                    match destination {
                        Some(pane) => pane.update(cx, |pane: &mut Pane, cx| {
                            pane.add_item(Box::new(view), true, true, None, window, cx);
                        }),
                        None => workspace.add_item_to_active_pane(
                            Box::new(view),
                            None,
                            true,
                            window,
                            cx,
                        ),
                    }
                })
                .log_err();
        })
        .detach();
    }

    /// The tab already showing this agent, if one is.
    fn already_open(workspace: &Workspace, agent: &AgentId, cx: &App) -> Option<Entity<AgentView>> {
        workspace
            .items_of_type::<AgentView>(cx)
            .find(|view| view.read(cx).is_agent(agent))
    }

    /// Steps back off this agent's tab to whatever was being read before it.
    ///
    /// This is what makes the rail button a toggle now that there is no dock to
    /// close: a lit button that does nothing when pressed was the original
    /// complaint, and it would be the same complaint here. Put away rather than
    /// closed — the tab keeps its place, its scroll and its live process.
    ///
    /// Answers `false` when the press is not a put-away, which is the caller's
    /// signal to open instead. Only the **active** pane's active item counts: an
    /// agent split out into another pane is somewhere the user put it on purpose,
    /// and a press while reading code there means "take me to it".
    pub(crate) fn put_away(
        workspace: &Workspace,
        agent: &AgentId,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let pane = workspace.active_pane().clone();

        // The whole read is taken through one borrow. Reaching for the pane again
        // partway through is how this crate has previously turned a stale read
        // into an abort.
        let previous = {
            let pane = pane.read(cx);
            let showing_this_agent = pane
                .active_item()
                .and_then(|item| item.downcast::<AgentView>())
                .is_some_and(|view| view.read(cx).is_agent(agent));
            if !showing_this_agent {
                return false;
            }

            // The last entry is the agent that was just activated —
            // `Pane::update_history` dedupes then pushes — so the one before it is
            // where the press goes. Entries are walked past rather than trusted:
            // an item closed since leaves its own behind.
            pane.activation_history()
                .iter()
                .rev()
                .skip(1)
                .find_map(|entry| {
                    pane.items()
                        .position(|item| item.item_id() == entry.entity_id)
                })
        };

        // Nothing to step back to — a pane holding only the agent stays exactly as
        // it is. Closing the tab instead would end a live session over the second
        // press of a button whose entire job is to be pressed twice.
        if let Some(index) = previous {
            pane.update(cx, |pane, cx| {
                pane.activate_item(index, true, true, window, cx);
            });
        }
        true
    }

    /// Coming back to a view that gave up on a missing CLI is a retry: it may
    /// well have been installed since.
    pub(crate) fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::MissingBinary(_)) {
            self.restart(window, cx);
        }
    }

    pub(crate) fn new(
        agent: AgentId,
        mode: AgentViewMode,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        mut origin: SessionOrigin,
        prompts: PermissionPrompts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = BypassHost::for_project(project.read(cx), cx);
        origin.go_on_asking(&agent, prompts, host.as_ref(), cx);
        let custom_name = stored_session_name(&origin, cx);
        let mut view = Self {
            origin,
            display_name: display_name(&agent),
            agent,
            custom_name,
            bypassed: false,
            requested_prompts: prompts,
            launch_mode: None,
            recorded_mode: None,
            launch_generation: 0,
            turns_ended: 0,
            turns_interrupted: 0,
            fell_back_since: None,
            transcript: None,
            rename_editor: None,
            _rename_subscription: None,
            mode,
            state: State::Starting,
            runs_private_server: false,
            session_host: project.read(cx).agent_session_host(cx),
            project,
            workspace,
            focus_handle: cx.focus_handle(),
            self_handle: cx.entity().downgrade(),
            _startup: None,
            _mcp_servers: None,
            agent_hooks: None,
            _exit_watch: None,
            failed_exit: None,
            _shell_close: None,
            responding: false,
            _activity_tick: None,
            _subagent_tick: None,
            subagents: SubagentTracker::default(),
            turns: TurnTracker::default(),
            turn_silence: SilenceWatch::default(),
            ticks_since_screen_read: 0,
            attention: AgentAttention::default(),
            in_view: false,
            cli_gone: false,
            #[cfg(any(test, feature = "test-support"))]
            cli_alive_for_tests: false,
            attention_shown: false,
            _attention_watch: Vec::new(),
            idle: IdleWatch::default(),
            _first_prompt: None,
            limit: None,
            limit_memory: Default::default(),
            window: None,
            hosted: None,
            closed_by_user: Default::default(),
            account_home: None,
            ending: None,
            undelivered: None,
            held_at_start: false,
            ran_session: None,
            ran_until: None,
            input_when_reported: None,
            own_input_at: None,
            used_before_approval: false,
            unattended_launch: None,
            owed_sessions: Default::default(),
        };
        agent_tabs::register(cx);
        crate::activity_feed::watch(cx);
        crate::hosted::end_when_closed(cx);
        cx.on_release(|view, cx| view.leave_unattended_launch(cx))
            .detach();
        view.watch_attention(window, cx);
        view.start(false, window, cx);
        view
    }

    /// Opens a session that already exists, in the directory it ran in.
    ///
    /// Always a new tab: resuming is not "show me the agent", it is "run this
    /// conversation again", and the session it continues may have nothing to do
    /// with whatever tab is already open.
    /// Takes the session id alone, not a built command. The flags that resume it
    /// are the agent store's business, and rebuilding them here would be a second
    /// place to update the day a CLI changes one. The cost is one store lookup on
    /// the click path, on a background thread.
    pub fn open_tracked(
        workspace: &mut Workspace,
        agent: &str,
        origin: SessionOrigin,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        Self::open_tracked_with_prompts(
            workspace,
            agent,
            origin,
            PermissionPrompts::AsConfigured,
            window,
            cx,
        );
    }

    /// [`Self::open_tracked`], with the permission prompts the launch asks for.
    pub fn open_tracked_with_prompts(
        workspace: &mut Workspace,
        agent: &str,
        origin: SessionOrigin,
        prompts: PermissionPrompts,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        Self::open_tracked_view(workspace, agent, origin, prompts, true, window, cx).detach();
    }

    /// [`Self::open_tracked_with_prompts`], handing back the tab once it is
    /// open. Only if `in_front` is the tab shown and focused; otherwise it is
    /// added behind the active tab of the active pane. `None` when no tab was
    /// opened: the session was already being opened, or the workspace went
    /// away first.
    pub fn open_tracked_view(
        workspace: &mut Workspace,
        agent: &str,
        origin: SessionOrigin,
        prompts: PermissionPrompts,
        in_front: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<Option<Entity<Self>>> {
        let agent_id = AgentId::new(agent.to_string());
        // Claimed here, before the tab is deferred, and not by the deferred
        // closure: a second request for the same session can land before that
        // closure runs, find no tab, and open another -- two CLIs appending to
        // one transcript. A fork has no id of its own to claim.
        let claim = match &origin.intent {
            SessionIntent::Tracked(id) => Some(id.clone()),
            SessionIntent::Untracked | SessionIntent::Fork(_) => None,
        };
        if let Some(id) = &claim
            && !agent_tabs::begin_opening(&agent_id, id, cx)
        {
            if in_front && agent == project::OPENCODE_AGENT_ID {
                let id = id.clone();
                window.defer(cx, move |window, cx| {
                    if let Some(view) = agent_tabs::open_tab(&agent_id, &id, cx) {
                        agent_tabs::go_to_tab(&view, window, cx);
                    }
                });
            }
            return Task::ready(None);
        }
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        // Held for the claim, whose release must not depend on the window still
        // being there: a window closed before the deferred task runs would
        // otherwise leave the session unopenable for the rest of the process.
        let app = cx.to_async();
        // Deferred for the reason `open_inner` is: this runs under a handler that
        // holds the workspace leased, and reaching back through the handle while
        // it is leased aborts the process.
        cx.spawn_in(window, async move |workspace, cx| {
            let claimed_by = agent_id.clone();
            let view = workspace
                .update_in(cx, |workspace, window, cx| {
                    let view = cx.new(|cx| {
                        Self::new(
                            agent_id,
                            AgentViewMode::Terminal,
                            project,
                            weak_workspace,
                            origin,
                            prompts,
                            window,
                            cx,
                        )
                    });
                    // Kept behind the active tab only when there is one, and
                    // adding cannot close it to stay within `max_tabs`;
                    // otherwise it is made active the usual way.
                    let pane = workspace.active_pane().read(cx);
                    let fills_pane =
                        <workspace::WorkspaceSettings as settings::Settings>::get_global(cx)
                            .max_tabs
                            .is_some_and(|max_tabs| pane.items_len() >= max_tabs.get());
                    let behind = !in_front && pane.items_len() > 0 && !fills_pane;
                    if !behind {
                        workspace.add_item_to_active_pane(
                            Box::new(view.clone()),
                            None,
                            in_front,
                            window,
                            cx,
                        );
                    } else {
                        // Behind the tab the person is in: neither shown nor
                        // focused, so nothing they type goes astray.
                        workspace.active_pane().update(cx, |pane, cx| {
                            pane.add_item_inner(
                                Box::new(view.clone()),
                                false,
                                false,
                                false,
                                None,
                                window,
                                cx,
                            )
                        });
                    }
                    view
                })
                .log_err();
            // Whether or not a tab came of it: the claim is for the gap before
            // the tab exists, and a tab that exists holds the session itself.
            if let Some(id) = claim {
                app.update(|cx| agent_tabs::finish_opening(&claimed_by, &id, cx));
            }
            view
        })
    }

    /// A view that never starts its agent.
    ///
    /// `Self::new` calls `start`, which resolves the agent's CLI against the real
    /// `PATH` and — when it finds one — runs it under a pty. In a test that is a
    /// live child process doing real I/O the deterministic test scheduler cannot
    /// account for, which it reports as a non-determinism failure. It is also
    /// machine-dependent: the same test passes or fails depending on whether the
    /// developer happens to have `claude` installed.
    ///
    /// So tests whose claim is about the *tab* — which one is in front, what its
    /// label says, what gets written down — build the view this way and never
    /// touch a process. Tests whose claim is about the open path itself still go
    /// through `AgentView::open`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_new(
        agent: AgentId,
        mode: AgentViewMode,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        mut origin: SessionOrigin,
        cx: &mut Context<Self>,
    ) -> Self {
        agent_tabs::register(cx);
        crate::activity_feed::watch(cx);
        let host = BypassHost::for_project(project.read(cx), cx);
        origin.go_on_asking(&agent, PermissionPrompts::AsConfigured, host.as_ref(), cx);
        let custom_name = stored_session_name(&origin, cx);
        Self {
            origin,
            display_name: display_name(&agent),
            agent,
            custom_name,
            bypassed: false,
            requested_prompts: PermissionPrompts::AsConfigured,
            launch_mode: None,
            recorded_mode: None,
            launch_generation: 0,
            turns_ended: 0,
            turns_interrupted: 0,
            fell_back_since: None,
            transcript: None,
            rename_editor: None,
            _rename_subscription: None,
            mode,
            state: State::Starting,
            runs_private_server: false,
            session_host: project.read(cx).agent_session_host(cx),
            project,
            workspace,
            focus_handle: cx.focus_handle(),
            self_handle: cx.entity().downgrade(),
            _startup: None,
            _mcp_servers: None,
            agent_hooks: None,
            _exit_watch: None,
            failed_exit: None,
            _shell_close: None,
            responding: false,
            _activity_tick: None,
            _subagent_tick: None,
            subagents: SubagentTracker::default(),
            turns: TurnTracker::default(),
            turn_silence: SilenceWatch::default(),
            ticks_since_screen_read: 0,
            attention: AgentAttention::default(),
            in_view: false,
            cli_gone: false,
            #[cfg(any(test, feature = "test-support"))]
            cli_alive_for_tests: false,
            attention_shown: false,
            _attention_watch: Vec::new(),
            idle: IdleWatch::default(),
            _first_prompt: None,
            limit: None,
            limit_memory: Default::default(),
            window: None,
            hosted: None,
            closed_by_user: Default::default(),
            account_home: None,
            ending: None,
            undelivered: None,
            held_at_start: false,
            ran_session: None,
            ran_until: None,
            input_when_reported: None,
            own_input_at: None,
            used_before_approval: false,
            unattended_launch: None,
            owed_sessions: Default::default(),
        }
    }

    /// The open rename editor, if the tab is being renamed.
    #[cfg(test)]
    pub(crate) fn rename_editor(&self) -> Option<&Entity<Editor>> {
        self.rename_editor.as_ref()
    }

    /// Puts `prompt` at the agent's input without sending it, for the user to
    /// read over and submit. `false` when there is no running CLI to take it.
    ///
    /// A TUI that has not turned bracketed paste on would take every newline
    /// as Enter and send the prompt in pieces, so it gets one line instead.
    pub fn paste_prompt(&mut self, prompt: &str, cx: &mut Context<Self>) -> bool {
        let Some(terminal_view) = self.terminal() else {
            return false;
        };
        if !self.is_working(cx) {
            return false;
        }
        let terminal = terminal_view.read(cx).terminal().clone();
        terminal.update(cx, |terminal, _| {
            let bracketed = terminal.takes_bracketed_paste();
            terminal.paste(&prompt_as_pasted(prompt, bracketed));
        });
        true
    }

    /// Whether the CLI's prompt input would take a paste now: the CLI is
    /// running, has turned bracketed paste on -- which a TUI does once its
    /// input is drawn -- and no permission dialog would take the paste as its
    /// answer.
    pub(crate) fn ready_for_prompt(&self, cx: &App) -> bool {
        self.is_working(cx)
            && !self.turns.awaiting_approval()
            && self.terminal().is_some_and(|terminal_view| {
                terminal_view
                    .read(cx)
                    .terminal()
                    .read(cx)
                    .takes_bracketed_paste()
            })
    }

    /// The terminal this agent's CLI runs in, once it has started.
    ///
    /// Public for `keep_awake`, which needs the terminal's task status: an agent
    /// tab outliving its CLI is deliberate (`agent_task` sets
    /// `HideStrategy::Never`), so the tab being open says nothing about whether
    /// the process is still alive. Only the task status does.
    pub fn terminal(&self) -> Option<&Entity<TerminalView>> {
        match &self.state {
            State::Terminal(view) => Some(view),
            // Deliberately not the shell. This answers "what is the agent
            // running in", and a shell handed back after the agent ended is not
            // that -- `keep_awake` reading its absent task status as "working"
            // would hold the display awake for a bare prompt.
            State::Shell(_)
            | State::Hibernated
            | State::Starting
            | State::MissingBinary(_)
            | State::SessionGone
            | State::Failed(_) => None,
        }
    }

    /// Whether the tab has not got as far as running its CLI, or giving up on it.
    pub(crate) fn is_starting(&self) -> bool {
        matches!(self.state, State::Starting)
    }

    #[cfg(test)]
    pub(crate) fn simulate_startup_failure(&mut self) {
        self.state = State::Failed("Test startup failure".into());
    }

    #[cfg(test)]
    pub(crate) fn simulate_refusal(&mut self) {
        self.state = State::Failed(cannot_be_made_to_ask(&self.agent));
    }

    #[cfg(test)]
    pub(crate) fn simulate_private_server(&mut self) {
        self.runs_private_server = true;
    }

    /// Whether this tab's OpenCode CLI runs its own server, which no other tab
    /// can coordinate with.
    pub(crate) fn runs_private_server(&self) -> bool {
        self.runs_private_server
    }

    /// Whether this agent's CLI is still running.
    ///
    /// Not "is the tab open": `agent_task` sets `HideStrategy::Never`, so a tab
    /// deliberately outlives the process it hosted. Only the terminal's task
    /// status distinguishes an agent that is working from a tab left behind by
    /// one that finished.
    ///
    /// A terminal that vanished without reporting an exit code reads as not
    /// working -- the same call `keep_awake` makes, for the same reason: a
    /// status nobody will ever update must not be treated as activity.
    pub fn is_working(&self, cx: &App) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if self.cli_alive_for_tests {
            return true;
        }
        self.terminal().is_some_and(|terminal_view| {
            terminal_view
                .read(cx)
                .terminal()
                .read(cx)
                .task()
                .is_some_and(|task| task.status == ::terminal::TaskStatus::Running)
        })
    }

    /// Ends this tab's agent CLI so that a delete of its session can wait for
    /// it to be gone, and returns the terminal to read that from; `None` when
    /// no CLI of this tab is running.
    ///
    /// The tab stops watching its CLI first: a kill reads as the person ending
    /// it, which would otherwise hand the tab a shell on its way out. The
    /// caller holds the terminal, so closing the tab does not drop it and the
    /// task's status still says when the process is gone.
    pub(crate) fn stop_cli_for_delete(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Entity<::terminal::Terminal>> {
        let terminal = self.terminal()?.read(cx).terminal().clone();
        if !crate::agent_tabs::task_running(&terminal, cx) {
            return None;
        }
        self._exit_watch = None;
        terminal.update(cx, |terminal, _| terminal.kill_active_task());
        Some(terminal)
    }

    /// Ends the agent, or its start when it is not running yet; the tab stays.
    /// False when no process is left to report its own end.
    pub(crate) fn stop_agent(&mut self, cx: &mut Context<Self>) -> bool {
        self._first_prompt = None;
        self.held_at_start = false;
        if self.stop_cli_for_delete(cx).is_some() {
            return true;
        }
        if matches!(self.state, State::Starting) {
            self._startup = None;
            self.end_hosted(cx).detach();
            self.state = State::Failed(mark("It was stopped before it started").into());
            cx.emit(AgentViewEvent::UpdateTab);
            cx.notify();
        }
        false
    }

    /// Whether the agent is producing a response right now.
    ///
    /// Distinct from [`Self::is_working`], which only says the CLI is alive: an
    /// agent that has answered and is waiting at its prompt is running and not
    /// responding, and those are the two states a reader most wants told apart.
    ///
    /// There is no signal for it beyond the pty: these agents are TUIs, and
    /// this editor does not speak their protocol. So the question is answered
    /// by how *often* the terminal is written to -- see [`RESPONDING_WRITES`]
    /// for why the rate and not the fact of a write. Keystroke echo still
    /// reads as activity if you type fast enough, which is the accepted cost
    /// of the only signal there is.
    pub fn is_responding(&self, cx: &App) -> bool {
        self.is_working(cx)
            && self.terminal().is_some_and(|terminal_view| {
                responding_at(
                    terminal_view
                        .read(cx)
                        .terminal()
                        .read(cx)
                        .pty_writes_within(RESPONDING_WINDOW),
                )
            })
    }

    /// Keeps [`Self::responding`] following the agent for as long as it runs,
    /// and tells the pane when the answer changes.
    ///
    /// Lives only while the CLI does: the loop ends the first time the tab is
    /// no longer showing a running agent, which covers both an agent that exits
    /// and a tab that has swapped its terminal for a shell.
    ///
    /// Emits on the edges only. The pane's reaction to `UpdateTab` reaches the
    /// workspace as well, and a tab that raised it four times a second for the
    /// length of a conversation would be paying that for the three hundred and
    /// ninety-six ticks out of four hundred where nothing changed.
    fn track_responding(&mut self, cx: &mut Context<Self>) {
        let follows_transcript = self.follows_transcript();
        self._activity_tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(ACTIVITY_TICK).await;

                // A failed update means the tab is gone, and so is the task
                // about to be dropped with it.
                let Ok(still_running) = this.update(cx, |this, cx| {
                    let working = this.is_working(cx);
                    let answering = answering_now(
                        working,
                        this.is_responding(cx),
                        this.subagents.any_running(),
                    );
                    if answering != this.responding {
                        this.responding = answering;
                        cx.emit(AgentViewEvent::Activity);
                        if !answering {
                            this.look_after_a_stop(cx);
                        }
                    }
                    if !working {
                        this.on_cli_exited(cx);
                    }
                    if follows_transcript {
                        this.check_for_approval(working, cx);
                        let writing = working && this.is_responding(cx);
                        this.observe_transcript_silence(writing, ACTIVITY_TICK, cx);
                    } else if working {
                        this.follow_hooks(cx);
                    } else if this.hooks_report_turns() {
                        // A CLI quit at its dialog fires no hook saying so.
                        this.set_approval(false, cx);
                    }
                    if working {
                        if let Some(hooks) = this.agent_hooks.as_mut() {
                            crate::agent_hooks::status_line::report(hooks, cx);
                        }
                        this.follow_limit_menu(cx);
                        this.look_for_limit_on_screen(cx);
                        this.hear_news(cx);
                    }
                    working && !this.hibernate_if_idle(cx)
                }) else {
                    return;
                };
                // Asked after the comparison above, never instead of it: an
                // agent that exits mid-answer goes from working-and-responding
                // to neither, and leaving on the spot would leave the mark lit
                // over a process that has ended.
                if !still_running {
                    return;
                }
            }
        }));
    }

    /// Has the agent told of news about its tasks once it is free. Looked at on
    /// every tick: it is not yet when its turn ends, with the screen still being
    /// drawn, nor while the user has something typed.
    fn hear_news(&mut self, cx: &mut Context<Self>) {
        let tab = cx.entity_id();
        if crate::orchestration::has_news(tab, cx) && self.can_be_spoken_to(cx) {
            // Its limit may be on the screen and not have been read yet.
            self.look_for_limit_before_news(cx);
            if self.can_be_spoken_to(cx) {
                crate::orchestration::tell_news(tab, cx);
            }
        }
    }

    /// Whether a permission dialog is on screen, reported on the change.
    ///
    /// A dialog is *noticed* only when the transcript says a tool call is
    /// outstanding and the terminal has gone quiet: it is the one thing that
    /// makes an agent hold a call open and stop writing, so a long build or a
    /// reply being streamed never reaches the read. Once noticed it is *kept*
    /// for as long as it is on screen however the writes wobble, because a
    /// dialog repaints and a rate that straddles the threshold would otherwise
    /// withdraw and re-announce it.
    ///
    /// Only the screen's visible rows are searched, and at most once a second.
    fn check_for_approval(&mut self, working: bool, cx: &mut Context<Self>) {
        self.ticks_since_screen_read = self.ticks_since_screen_read.saturating_add(1);
        let tool_pending = working && self.turns.tool_pending();
        let was_asking = self.turns.awaiting_approval();
        // A hook can only add certainty. Claude fires none for some dialogs, so
        // its "not asking" still leaves the screen to be read.
        if let Some(hooks) = self.agent_hooks.as_mut() {
            if hooks.asking() == Some(true) {
                self.set_approval(tool_pending, cx);
                return;
            }
            if hooks.just_settled() {
                // The dialog the hook raised is gone; read now rather than
                // leave it up until the next scheduled read.
                self.ticks_since_screen_read = APPROVAL_READ_TICKS;
            }
        }
        let asking = match self.terminal() {
            Some(terminal_view) if tool_pending => {
                let terminal = terminal_view.read(cx).terminal().read(cx);
                let quiet = approval_is_quiet(terminal.pty_writes_within(APPROVAL_QUIET));
                if !(was_asking || quiet) {
                    false
                } else if self.ticks_since_screen_read < APPROVAL_READ_TICKS {
                    // Nothing to learn that the last read did not say.
                    return;
                } else {
                    self.ticks_since_screen_read = 0;
                    let rows: Vec<String> = terminal
                        .visible_content()
                        .lines()
                        .map(str::to_owned)
                        .collect();
                    approval_next(was_asking, true, quiet, screen_asks_for_approval(&rows))
                }
            }
            _ => false,
        };
        self.set_approval(asking, cx);
    }

    /// Takes turns and the permission dialog from the hooks of an agent that
    /// has no transcript to follow. Its screen is not read: the dialog shapes
    /// [`screen_asks_for_approval`] knows are Claude's.
    fn follow_hooks(&mut self, cx: &mut Context<Self>) {
        let Some(hooks) = self
            .agent_hooks
            .as_mut()
            .filter(|hooks| hooks.agent().drives_turns())
        else {
            return;
        };
        let asking = hooks.asking();
        let events = hooks.take_turn_events();
        if !events.is_empty() {
            self.publish_turn_events(events, cx);
        }
        if let Some(asking) = asking {
            self.set_approval(asking, cx);
        }
    }

    /// Records whether a permission dialog is on screen and says so on the
    /// change.
    fn set_approval(&mut self, asking: bool, cx: &mut Context<Self>) {
        if let Some(event) = self.turns.set_awaiting_approval(asking) {
            if asking {
                self.idle.draft_before_approval = self.typed_since_turn_began(cx);
                self.idle.unsent_before_approval = self.unsent_input(cx);
                self.used_before_approval = self.typed_by_user_since_report(cx);
            } else if !self.idle.draft_before_approval {
                // What was typed since answered the question.
                self.idle.turn_began = Some(cx.background_executor().now());
            }
            if !asking {
                let before = self.idle.unsent_before_approval.take();
                self.restore_unsent_input(before, cx);
                // An answer is no going on in the tab.
                if !self.used_before_approval {
                    self.own_input_at = self.last_input_at(cx);
                }
            }
            cx.emit(AgentViewEvent::Turn(event));
            self.refresh_attention(cx);
        }
    }

    /// Hands out a pass's turn events and folds them into the attention flag
    /// before judging it once, so an `Ended` and the `Interrupted` that
    /// follows it in the same pass never flash a badge.
    fn publish_turn_events(&mut self, events: Vec<TurnEvent>, cx: &mut Context<Self>) {
        if events.contains(&TurnEvent::Ended) {
            self.sync_permission_mode(cx);
        }
        let ended = events.contains(&TurnEvent::Ended);
        let interrupted = events.contains(&TurnEvent::Interrupted);
        if ended || interrupted {
            self.turns_ended += 1;
            self.turns_interrupted += u64::from(interrupted);
            self.idle.found_running = false;
            crate::orchestration::on_turn_over(cx.entity_id(), interrupted, cx);
        }
        if self.hooks_report_turns() {
            for event in &events {
                match event {
                    TurnEvent::Started => {
                        self.idle.hooked_turn_running = true;
                        // It can be over before the next tick looks.
                        self.idle.saw_turn(true, cx.background_executor().now());
                    }
                    TurnEvent::Ended | TurnEvent::Interrupted => {
                        self.idle.hooked_turn_running = false;
                    }
                    TurnEvent::ApprovalNeeded | TurnEvent::ApprovalCleared => {}
                }
            }
        }
        if events.contains(&TurnEvent::Started) {
            // And with it every turn before, whose end may have been too close
            // to the news it was given to count.
            crate::orchestration::on_turn_over(cx.entity_id(), false, cx);
            self.limit = None;
            if let Some(terminal) = self.terminal() {
                let terminal = terminal.read(cx).terminal().clone();
                terminal.update(cx, |terminal, _| terminal.enter_has_sent());
            }
        }
        for event in events {
            if !self.cli_gone {
                self.attention.on_turn(event, self.in_view);
            }
            cx.emit(AgentViewEvent::Turn(event));
        }
        self.refresh_attention(cx);
        if ended {
            self.look_for_limit(false, cx);
        }
    }

    /// The transcript began again from its start, so the turns folded so far
    /// belong to a conversation that is gone, unread end included.
    fn on_transcript_restarted(&mut self, cx: &mut Context<Self>) {
        self.set_approval(false, cx);
        self.turns = TurnTracker::default();
        self.attention.clear();
        self.refresh_attention(cx);
    }

    /// The tick found the agent's CLI no longer running.
    fn on_cli_exited(&mut self, cx: &mut Context<Self>) {
        self.cli_gone = true;
        crate::activity_feed::record(self, crate::activity_feed::Happening::Ended, cx);
        crate::orchestration::on_agent_gone(cx.entity_id(), cx);
        // A mode switched to after the last turn ended -- then `/exit` -- is
        // in the transcript and nowhere else.
        self.sync_permission_mode(cx);
        // Over before the look, which is then the last there is to be.
        self.end_unattended_launch(cx);
        self.look_for_unattended_session(cx);
        self.on_cli_ended(cx);
    }

    /// The agent's CLI is no longer running: nothing it left unread or
    /// pending can still be acted on.
    fn on_cli_ended(&mut self, cx: &mut Context<Self>) {
        self.attention.clear();
        self.refresh_attention(cx);
        self.idle = IdleWatch::default();
        self.limit = None;
        self.hosted = None;
    }

    /// Whether a permission dialog is on this tab's screen right now.
    ///
    /// Public for the remote-control host, which reports it so that a device
    /// watching from afar can tell a stalled agent from a working one.
    pub fn awaiting_approval(&self) -> bool {
        self.turns.awaiting_approval()
    }

    /// Whether a turn finished while this tab was out of view and nobody has
    /// looked since. Always false for a tab that does not report turns.
    pub fn has_unread_turn(&self) -> bool {
        self.reports_turns() && self.attention.unread()
    }

    /// Whether this tab holds something the user has to come back for: a
    /// permission dialog on screen, or a finished turn not yet looked at.
    ///
    /// Always false for a tab that does not [report turns](Self::reports_turns).
    /// An approval counts for as long as the dialog is up, in view or not,
    /// because looking at it does not answer it.
    pub fn needs_attention(&self) -> bool {
        self.reports_turns() && (self.attention.unread() || self.turns.awaiting_approval())
    }

    /// The glyph that leads this tab. See [`tab_glyph::AgentTabGlyph`].
    fn tab_glyph(&self) -> tab_glyph::AgentTabGlyph {
        let reports_turns = self.reports_turns();
        tab_glyph::AgentTabGlyph::for_state(
            self.responding,
            reports_turns && self.turns.awaiting_approval(),
            reports_turns && self.attention.unread(),
        )
    }

    fn refresh_attention(&mut self, cx: &mut Context<Self>) {
        let needs = self.needs_attention();
        if needs != self.attention_shown {
            self.attention_shown = needs;
            cx.emit(AgentViewEvent::Attention);
            // The tab's leading glyph reads the same state.
            cx.notify();
        }
    }

    /// Keeps `in_view` true exactly while keyboard focus is inside this tab and
    /// its window is the active one, and takes an unread end back whenever that
    /// becomes true.
    pub(crate) fn watch_attention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.focus_handle.clone();
        self._attention_watch = vec![
            cx.on_focus_in(&handle, window, |this, window, cx| {
                this.in_view = window.is_window_active();
                this.look_if_in_view(cx);
                this.wake(window, cx);
            }),
            cx.on_focus_out(&handle, window, |this, _, _, _| {
                this.in_view = false;
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.in_view =
                    window.is_window_active() && this.focus_handle.contains_focused(window, cx);
                this.look_if_in_view(cx);
                if this.in_view {
                    this.wake(window, cx);
                }
            }),
        ];
    }

    /// For a view built with [`Self::test_new`], which has no window to watch
    /// until a test puts it in one.
    #[cfg(feature = "test-support")]
    pub fn watch_attention_for_tests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_attention(window, cx);
    }

    fn look_if_in_view(&mut self, cx: &mut Context<Self>) {
        if self.in_view {
            self.attention.clear();
            self.refresh_attention(cx);
        }
    }

    /// Stands in for the transcript pass: the same fold the tick runs, minus
    /// the files it reads.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_turn_events(&mut self, events: &[TurnEvent], cx: &mut Context<Self>) {
        self.publish_turn_events(events.to_vec(), cx);
    }

    /// Stands in for the screen read finding, or losing, a permission dialog.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_approval(&mut self, asking: bool, cx: &mut Context<Self>) {
        self.set_approval(asking, cx);
    }

    /// Stands in for the agent's CLI being alive, which needs a pty a test does
    /// not have.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_cli_alive(&mut self, alive: bool, cx: &mut Context<Self>) {
        self.cli_alive_for_tests = alive;
        cx.notify();
    }

    /// Stands in for the agent's CLI starting in `terminal`, which needs the
    /// CLI to be installed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_terminal(&mut self, terminal: Entity<TerminalView>, cx: &mut Context<Self>) {
        self.state = State::Terminal(terminal);
        cx.emit(AgentViewEvent::UpdateTab);
        cx.notify();
    }

    /// Stands in for the activity tick settling on a verdict, which reads the
    /// pty's write rate.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_answering(&mut self, answering: bool, cx: &mut Context<Self>) {
        self.responding = answering;
        cx.notify();
    }

    /// Stands in for a subagent scan: the listed subagents, and the ones whose
    /// latest run the transcript has since reported ended.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_subagent_pass(
        &mut self,
        listed: Vec<SubagentSummary>,
        stopped: &[std::sync::Arc<str>],
        cx: &mut Context<Self>,
    ) {
        self.subagents
            .apply(crate::subagents::SubagentPass::simulated(listed, stopped));
        cx.notify();
    }

    /// Stands in for the tick noticing the agent's CLI is gone.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_cli_ended(&mut self, cx: &mut Context<Self>) {
        self.on_cli_exited(cx);
    }

    /// Stands in for a scan finding that the CLI moved to another transcript.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_followed_session(&mut self, session: SessionSummary, cx: &mut Context<Self>) {
        self.fold_subagent_pass(SubagentPass::simulated_follow(session), true, cx);
    }

    /// Stands in for a minute of the CLI writing output to a transcript that
    /// never produced a turn mark.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_transcript_silence(&mut self, cx: &mut Context<Self>) {
        self.observe_transcript_silence(true, std::time::Duration::from_secs(60), cx);
    }

    /// Stands in for the first turn marks arriving from the transcript.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_turn_marks(&mut self, cx: &mut Context<Self>) {
        self.note_turn_marks(cx);
    }

    /// Stands in for a scan that read the transcript up to byte `scanned_to` and
    /// found `marks` in it. A pass with no marks at byte zero is a transcript
    /// that does not exist yet.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_transcript_pass(
        &mut self,
        marks: Vec<agent_sessions::TurnMark>,
        scanned_to: u64,
        cx: &mut Context<Self>,
    ) {
        self.fold_subagent_pass(SubagentPass::simulated_marks(marks, scanned_to), true, cx);
    }

    /// Whether this tab's turns come from the transcript.
    ///
    /// The agent is fixed when the tab opens, but whether it owns a session is
    /// not: "Start a New Session" drops the identity, and the tab then falls
    /// back to the pty heuristic, so callers read this per event. A tab that
    /// does not qualify keeps the heuristic, including before its transcript
    /// exists -- typing the first prompt is exactly the write burst the
    /// heuristic mistakes for an answer.
    ///
    /// Not while the transcript has proven silent: a tab whose transcript never
    /// produced a mark although its CLI wrote for a minute is one whose turns
    /// this editor cannot read -- a config directory it does not look in, a
    /// format that changed -- and treating it as reporting would mean no finished
    /// notification, ever. It takes the pty heuristic's, which is what every tab
    /// had before transcripts were read, and goes back the moment a mark does
    /// arrive.
    pub fn reports_turns(&self) -> bool {
        (self.follows_transcript() && !self.turn_silence.never_marked())
            || self.hooks_report_turns()
    }

    /// Whether this tab's turns come from its agent's hooks: it has no
    /// transcript to follow, and the hooks have spoken -- a CLI that never
    /// fires them leaves the tab as it was without.
    fn hooks_report_turns(&self) -> bool {
        !self.follows_transcript()
            && self
                .agent_hooks
                .as_ref()
                .is_some_and(|hooks| hooks.agent().drives_turns() && hooks.heard())
    }

    /// Whether this tab's turns are *meant* to come from its transcript: tracked,
    /// and an agent whose store reports turns. The loops that feed the transcript
    /// to the turn state run on this, never on [`Self::reports_turns`] -- a tab
    /// that has fallen back still has to look, to notice when marks appear.
    fn follows_transcript(&self) -> bool {
        self.session_host.is_some()
            && matches!(self.origin.intent, SessionIntent::Tracked(_))
            && agent_reports_turns(&self.agent)
    }

    /// Accounts for `elapsed` of the CLI writing or not, and says so, once, when a
    /// transcript that has never produced a mark has been written around for a
    /// minute.
    fn observe_transcript_silence(
        &mut self,
        writing: bool,
        elapsed: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        if !self.turn_silence.observe(writing, elapsed) {
            return;
        }
        log::warn!(
            "a tab that reports turns has seen no turn marks in its transcript while \
             the agent wrote output for a minute; it falls back to judging turns by \
             terminal output. The transcript may be somewhere this editor does not \
             look (CLAUDE_CONFIG_DIR), or its format may have changed"
        );
        // `needs_attention` reads `reports_turns`, which just changed.
        self.refresh_attention(cx);
        cx.notify();
    }

    /// Reads this session's subagents for as long as its agent runs.
    ///
    /// A loop of its own rather than a branch inside [`Self::track_responding`],
    /// which is where it started. That loop decides whether the mark is lit and
    /// notices when the CLI exits, and both of those have to keep to their own
    /// beat: a first pass over a multi-megabyte transcript, or a home directory
    /// on a stalled network mount, would otherwise hold the mark and the exit
    /// check behind however long a disk takes. Two loops, and neither waits on
    /// the other.
    fn track_subagents(&mut self, cx: &mut Context<Self>) {
        // A collaboration guest's sessions are on a machine nothing here can ask.
        let Some(host) = self.session_host.clone() else {
            return;
        };
        // Resolved once, outside the loop: neither can change for the life of
        // a tab, and both are needed on the first pass.
        let Some(agent) = AgentKind::from_builtin_agent_id(self.agent.as_ref()) else {
            return;
        };
        // Nothing to look up. An untracked tab holds no session id, so there is
        // no sidecar to find and no subagent it could name -- stated here by
        // not starting the loop at all, rather than discovered once a second as
        // an empty list.
        if !matches!(self.origin.intent, SessionIntent::Tracked(_)) {
            return;
        }
        let follows_transcript = self.follows_transcript();
        // Nothing written before this belongs to the CLI this loop reads.
        let started_at = std::time::SystemTime::now();
        // Fresh for every start: what a previous process left in the tracker
        // describes a transcript this one has not read.
        self.subagents = self.origin.subagent_tracker();
        if self.idle.found_running {
            // It may be in the middle of a turn, and its past is still going on.
            self.subagents.process_lives();
            self.turns.process_lives();
        }

        self._subagent_tick = Some(cx.spawn(async move |this, cx| {
            loop {
                // Every request to a host that is out of reach waits out its
                // deadline, so the beat is spent waiting for the link instead.
                let Ok(disconnected) =
                    this.update(cx, |this, cx| this.project.read(cx).is_disconnected(cx))
                else {
                    return;
                };
                if disconnected {
                    cx.background_executor().timer(SUBAGENT_SCAN_EVERY).await;
                    continue;
                }
                let Ok(request) = this.update(cx, |this, cx| {
                    this.next_subagent_request(follows_transcript, started_at, cx)
                }) else {
                    return;
                };
                let Some(request) = request else {
                    return;
                };
                // Awaited before the next request is made, so a host that is
                // slow to answer is never asked twice for this tab at once.
                let pass = SubagentTracker::scan(&host, agent, request, cx).await;
                let behind = pass.behind();

                let Ok(still_running) = this.update(cx, |this, cx| {
                    this.fold_subagent_pass(pass, follows_transcript, cx)
                }) else {
                    return;
                };
                if !still_running {
                    return;
                }

                // The rest of a transcript read in slices is read at once: the
                // tab treats it as the past until it reaches the end.
                if !behind {
                    cx.background_executor().timer(SUBAGENT_SCAN_EVERY).await;
                }
            }
        }));
    }

    /// Folds one pass over the store into the tab, and says whether the CLI is
    /// still running.
    fn fold_subagent_pass(
        &mut self,
        pass: SubagentPass,
        follows_transcript: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut pass = pass;
        // Decided here, in the same update that follows it, and not when the
        // search was started: two tabs stalled in the same second can find the
        // same transcript, and a list taken at the start of the search cannot
        // see the other tab take it. Updates of tabs do not interleave, so
        // whichever folds second finds the first one already on it.
        if let Some(id) = pass.followed_id()
            && agent_tabs::followed_session_ids(cx.entity_id(), cx)
                .iter()
                .any(|followed| &**followed == id)
        {
            log::info!(
                "session {id} is already followed by another tab; this one stays where it is"
            );
            pass.forgo_follow();
        }
        let turn_input = self.subagents.apply(pass);
        if follows_transcript {
            // The marks that bring a silent transcript back are everything it
            // holds, which includes every turn the pty heuristic has already
            // announced. They are the past: only what is written after them is
            // news.
            let recovered = !turn_input.marks.is_empty() && self.note_turn_marks(cx);
            if turn_input.restarted {
                self.on_transcript_restarted(cx);
            }
            if let Some(session) = turn_input.followed {
                self.follow_session(session, cx);
            }
            let events = self.turns.apply(TurnPass {
                marks: &turn_input.marks,
                finished: &turn_input.finished,
                live: turn_input.live && !recovered,
                background_quiet_for: turn_input.background_quiet_for,
            });
            self.publish_turn_events(events, cx);
        }
        // Left by an earlier process: nothing outlives a turn that closed with
        // nothing pending.
        if self.idle.found_running
            && !turn_input.live
            && self.turns.is_closed()
            && !self.turns.is_held()
        {
            self.subagents.settle_running();
        }
        // The panel draws a row per subagent off this, and the tab's own mark
        // follows `any_running` on its next tick.
        cx.notify();
        self.is_working(cx)
    }

    /// What the next scan should read, from what only the UI thread knows.
    ///
    /// `None` once the tab no longer owns a session, which ends the loop.
    fn next_subagent_request(
        &mut self,
        follows_transcript: bool,
        started_at: std::time::SystemTime,
        cx: &mut Context<Self>,
    ) -> Option<ScanRequest> {
        let SessionIntent::Tracked(session_id) = &self.origin.intent else {
            return None;
        };
        let session_id = session_id.clone();
        // The transcript went quiet while the CLI kept writing: the cue to look
        // for the one it moved to. Only for a tab whose turns come from the
        // transcript, which is the only one that notices the marks stopping.
        //
        // And only between turns. A conversation is cleared at an idle prompt,
        // so a tab in the middle of a turn that has gone quiet is a long build,
        // not a cleared conversation -- and looking then is how it comes to take
        // a transcript some other session, in another tab or run by hand in the
        // same directory, has just opened on a clear.
        let stalled = follows_transcript
            && self.is_working(cx)
            && self.turns.is_closed()
            && self.turn_silence.marks_stopped();
        let search = self
            .subagents
            .ready_to_search(stalled)
            .then(|| SuccessorSearch {
                since: started_at,
                claimed: agent_tabs::followed_session_ids(cx.entity_id(), cx),
            });
        Some(self.subagents.next_request(
            session_id,
            follows_transcript && self.turns.call_open(),
            follows_transcript && self.turns.is_held(),
            search,
        ))
    }

    /// Turn marks arrived, so the transcript works. Takes back a tab that had
    /// fallen back to the heuristic for want of them, and says whether it did.
    fn note_turn_marks(&mut self, cx: &mut Context<Self>) -> bool {
        let was_silent = self.turn_silence.never_marked();
        self.turn_silence.saw_marks();
        if was_silent {
            self.refresh_attention(cx);
        }
        was_silent
    }

    /// The CLI moved to another transcript while this tab was running -- what
    /// clearing a conversation does -- so the tab follows it, under its id.
    ///
    /// The id is what a restart resumes and what a remote device asks about, and
    /// both mean the conversation on screen, not the one cleared from it. The
    /// reset of what was folded from the old transcript is the restart path's,
    /// which the same pass has already taken.
    fn follow_session(&mut self, session: SessionSummary, cx: &mut Context<Self>) {
        log::info!(
            "the agent moved from session {} to {}; following it",
            self.session_id().unwrap_or_default(),
            session.id
        );
        self.turn_silence = SilenceWatch::default();
        if matches!(self.session_host, Some(AgentSessionHost::Local(_))) {
            self.transcript = session.log_path.clone();
        }
        self.origin.follow(session);
        if self.origin.keeps_prompts {
            self.record_tracked_session(cx);
        } else {
            let host = BypassHost::for_project(self.project.read(cx), cx);
            self.origin.go_on_asking(
                &self.agent,
                PermissionPrompts::AsConfigured,
                host.as_ref(),
                cx,
            );
        }
        self.note_hosted_session(cx);
        // A fallback is its launch's session's: the one moved to was not
        // started in anything this editor fell back to.
        self.fell_back_since = None;
        // The CLI moved to another conversation in the same process, and so in
        // the same mode; a new session is written down in it from the start. A
        // session moved back to with `/resume` keeps the mode it has on record
        // until its transcript says otherwise, which the next turn end reads:
        // nothing here is known to be newer than that record.
        if let Some(mode) = self.launch_mode.clone()
            && keeps_mode_record(&self.agent, self.session_host.as_ref())
            && let Some(id) = self.session_id().map(str::to_string)
        {
            let record = persistence::StoredMode {
                mode,
                transcript_len: 0,
                fell_back: false,
            };
            self.write_permission_mode(id, record, WriteMode::IfAbsent, cx);
        }
        // Lists that mark which sessions have a tab learn of a tab only through
        // the registry, and this tab now holds a different one.
        agent_tabs::announce_change(cx);
        // A tab wearing a name carries it to the session it now shows, or
        // reopening that session would lose it. A tab with none takes whatever
        // that session was already called, rather than writing "no name" over it.
        if self.custom_name.is_some() {
            self.remember_session_name(cx);
        } else {
            self.custom_name = stored_session_name(&self.origin, cx);
        }
        cx.emit(AgentViewEvent::UpdateTab);
    }

    fn record_tracked_session(&mut self, cx: &mut App) {
        if let Some(id) = self.session_id().map(str::to_string) {
            self.owed_sessions.ids.insert(id.clone());
            self.save_owed_session(id, cx);
        }
    }

    fn save_owed_sessions(&self, cx: &mut App) {
        for id in &self.owed_sessions.ids {
            // The user may have made it theirs since.
            if unattended_sessions::must_ask(self.agent.as_ref(), id, cx) {
                self.save_owed_session(id.clone(), cx);
            }
        }
    }

    fn save_owed_session(&self, id: String, cx: &mut App) {
        let saving = unattended_sessions::save(self.agent.to_string(), id.clone(), cx);
        let tab = self.self_handle.clone();
        let tab_is_gone = tab.upgrade().is_none();
        cx.spawn(async move |cx| match saving.await {
            Ok(()) => {
                tab.update(cx, |tab, _| tab.owed_sessions.ids.remove(&id))
                    .ok();
            }
            Err(error) if tab_is_gone => log::error!(
                "conversation {id} may be opened again without asking for permission: that \
                 nobody watched it could not be saved: {error:#}"
            ),
            Err(error) => log::warn!(
                "saving that nobody watches conversation {id}, to be tried again: {error:#}"
            ),
        })
        .detach();
    }

    /// Puts the sessions on disk that a start nobody watches must not go without:
    /// the one its CLI is told to write, and the one whose work it carries on.
    /// As with [`Self::note_unattended_launch`], the CLI waits for the task.
    fn save_unattended_sessions(&self, cx: &mut App) -> Task<anyhow::Result<()>> {
        let own = self
            .session_id()
            .map(|id| (self.agent.to_string(), id.to_string()));
        // The user may have made it theirs since the tab was opened on it.
        let source = self.origin.unattended_source.clone().filter(|source| {
            Some(source) != own.as_ref() && unattended_sessions::must_ask(&source.0, &source.1, cx)
        });
        let saves: Vec<_> = own
            .into_iter()
            .chain(source)
            .map(|(agent, id)| unattended_sessions::save(agent, id, cx))
            .collect();
        cx.background_spawn(async move {
            for save in saves {
                save.await?;
            }
            Ok(())
        })
    }

    /// Puts a launch nobody watches on record whose CLI chooses the session it
    /// writes and does not say which. `folder` is where it runs and `known` the
    /// sessions that were there before it. The CLI must not run until the task
    /// is done, nor at all when that fails: the app may end at any moment after
    /// that, and nothing would then say that nobody watched it.
    fn note_unattended_launch(
        &mut self,
        folder: Option<std::path::PathBuf>,
        known: collections::HashSet<String>,
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        let host = BypassHost::for_project(self.project.read(cx), cx);
        let (Some(folder), Some(host)) = (folder, host) else {
            return Task::ready(Ok(()));
        };
        if AgentKind::from_builtin_agent_id(self.agent.as_ref()).is_none() {
            return Task::ready(Ok(()));
        }
        let id = match &self.hosted {
            // The tab that finds the agent again finds this by it.
            Some(hosted) => hosted.id.clone(),
            None => uuid::Uuid::new_v4().to_string(),
        };
        self.unattended_launch = Some(UnattendedLaunch {
            id: id.clone(),
            looked_at: None,
        });
        unattended_sessions::set_running(&id, true, cx);
        let agent = self.agent.to_string();
        let account_home = self.account_home.clone();
        let hosted = self.hosted.is_some();
        cx.spawn(async move |cx| {
            let launch = cx
                .background_spawn(async move {
                    unattended_sessions::Launch {
                        agent,
                        folder: unattended_sessions::folder_on(&host, &folder),
                        host,
                        account_home,
                        hosted,
                        not_its_own: known,
                    }
                })
                .await;
            cx.update(|cx| unattended_sessions::begin(id, launch, cx))
                .await
        })
    }

    /// The launch or a session of it could not be put on record, so its CLI is
    /// not started.
    fn refuse_off_the_record(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        log::error!(
            "writing down that nobody watches {}: {error:#}",
            self.display_name
        );
        if let Some(launch) = self.unattended_launch.take() {
            unattended_sessions::set_running(&launch.id, false, cx);
            unattended_sessions::settle(&launch.id, cx);
        }
        self.hosted = None;
        self.state = State::Failed(cannot_be_put_on_record(&self.agent));
        cx.emit(AgentViewEvent::UpdateTab);
        cx.notify();
    }

    /// The agent host still runs `hosted`, which this tab shows from now on.
    /// `folder` is where the tab would start one, for want of a better word.
    fn note_found_running(
        &mut self,
        hosted: &HostedTab,
        folder: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.fell_back_since = self.fallback_on_record(cx);
        if !self.origin.keeps_prompts {
            return;
        }
        self.record_tracked_session(cx);
        if unattended_sessions::is_on_record(&hosted.id, cx) {
            unattended_sessions::set_running(&hosted.id, true, cx);
            self.unattended_launch = Some(UnattendedLaunch {
                id: hosted.id.clone(),
                looked_at: None,
            });
        } else if self.session_id().is_none()
            && let (Some(folder), Some(since)) = (folder, hosted.started_at)
        {
            self.note_older_launch(hosted.id.clone(), folder, since, cx);
        }
    }

    /// Puts a launch on record that an earlier Zode, which kept no such record,
    /// left running. The host runs on this machine, so that one clock says which
    /// sessions were there before it.
    fn note_older_launch(
        &mut self,
        hosted: String,
        folder: std::path::PathBuf,
        since: std::time::SystemTime,
        cx: &mut Context<Self>,
    ) {
        let kind = AgentKind::from_builtin_agent_id(self.agent.as_ref());
        let (Some(kind), Some(host)) = (kind, &self.session_host) else {
            return;
        };
        let listing = list_sessions(host, kind, self.account_home.clone(), cx);
        let others = agent_tabs::followed_session_ids(cx.entity_id(), cx);
        cx.spawn(async move |this, cx| {
            let sessions = listing.await.log_err().unwrap_or_default();
            let (folder, known) = cx
                .background_spawn(async move {
                    let folder = hosted_agents()
                        .log_err()
                        .and_then(|agents| {
                            agents
                                .into_iter()
                                .find(|agent| agent.id == hosted)?
                                .working_directory
                        })
                        .unwrap_or(folder);
                    let begun = sessions_begun_in(&sessions, kind, &folder, since, &others);
                    let known = sessions
                        .iter()
                        .filter(|session| !begun.contains(&session.id))
                        .map(|session| session.id.to_string())
                        .collect();
                    (folder, known)
                })
                .await;
            let noted = this.update(cx, |this, cx| {
                this.note_unattended_launch(Some(folder), known, cx)
            });
            // It runs already, so that there is nothing left to refuse.
            if let Ok(noted) = noted {
                noted.await.log_err();
            }
        })
        .detach();
    }

    /// [`Self::look_for_unattended_session`] when the agent stops, which it does
    /// far more often than it begins a session.
    fn look_after_a_stop(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let last_look = match &mut self.unattended_launch {
            Some(launch) => &mut launch.looked_at,
            None if !self.owed_sessions.ids.is_empty() => &mut self.owed_sessions.looked_at,
            None => return,
        };
        let looked_lately = last_look
            .is_some_and(|looked_at| now.saturating_duration_since(looked_at) < LOOK_AGAIN_AFTER);
        if !looked_lately {
            *last_look = Some(now);
            self.look_for_unattended_session(cx);
        }
    }

    /// Puts on record every session begun since this tab's launch, for as long
    /// as that lives, and what the launches wrote that are over by now, which
    /// are then done with. Tries what this tab owes the record again as well.
    fn look_for_unattended_session(&self, cx: &mut App) {
        self.save_owed_sessions(cx);
        let here = BypassHost::for_project(self.project.read(cx), cx);
        let (Some(here), Some(host)) = (here, self.session_host.clone()) else {
            return;
        };
        let own = self
            .unattended_launch
            .as_ref()
            .map(|launch| launch.id.as_str());
        let launches = unattended_sessions::to_look_for(&here, own, cx);
        if launches.is_empty() {
            return;
        }
        cx.spawn(async move |cx| record_sessions_of(launches, host, cx).await)
            .detach();
    }

    /// This tab's launch is over: whoever looks next looks for the last time.
    fn end_unattended_launch(&mut self, cx: &mut App) {
        if let Some(launch) = self.unattended_launch.take() {
            unattended_sessions::set_running(&launch.id, false, cx);
        }
    }

    /// The tab goes, or starts another launch. The CLI may be at its last words
    /// still, so that a later look has to settle what this one finds.
    fn leave_unattended_launch(&mut self, cx: &mut App) {
        self.look_for_unattended_session(cx);
        self.end_unattended_launch(cx);
    }

    /// Has the host know which session its agent is on now: whoever opens or
    /// deletes one has only the host to ask about an agent without a tab.
    fn note_hosted_session(&mut self, cx: &App) {
        let key = self
            .session_id()
            .map(|id| crate::hosted::session_key(&self.agent, id));
        if let Some(hosted) = &mut self.hosted
            && key.is_some()
            && hosted.session != key
        {
            hosted.session = key;
            crate::hosted::note(hosted, cx);
        }
    }

    /// The subagents running right now, newest first.
    ///
    /// Empty unless the CLI is alive: a record left open by a process that died
    /// never completes, and would otherwise be drawn as running for good.
    pub fn running_subagents<'a>(
        &'a self,
        cx: &App,
    ) -> impl Iterator<Item = &'a SubagentSummary> + use<'a> {
        let working = self.is_working(cx);
        self.subagents.running().filter(move |_| working)
    }

    /// Whether any of them is.
    pub fn any_subagent_running(&self) -> bool {
        self.subagents.any_running()
    }

    /// Whether this tab's mark says it is answering.
    ///
    /// The answer as of the last tick, not [`Self::is_responding`]'s, and the
    /// only one anything outside this file should read: it also counts running
    /// subagents, and it is the value the tab emitted `Activity` for, so a panel
    /// reading it never disagrees with the tab.
    pub fn is_answering(&self) -> bool {
        self.responding
    }

    /// What the tab shows: the name the user gave this session, or the agent's.
    pub fn tab_label(&self) -> SharedString {
        self.custom_name
            .clone()
            .unwrap_or_else(|| self.inherited_label())
    }

    /// What this tab would be called if the user had never renamed it.
    ///
    /// The session's own title when it opened onto one, the agent's name
    /// otherwise. Split out because `finish_renaming` has to compare against
    /// exactly this: "the same as what it already says" is what makes a typed
    /// name a no-op, and before a tab could inherit a title that test was
    /// `display_name` by coincidence rather than by meaning.
    fn inherited_label(&self) -> SharedString {
        self.origin
            .title
            .clone()
            .unwrap_or_else(|| self.display_name.clone())
    }

    /// Opens the inline editor over the tab's label.
    ///
    /// Same shape as `TerminalView::rename_terminal`, deliberately: a rename that
    /// behaves differently from the one two tabs over is worse than a duplicated
    /// forty lines. Sharing it would mean a widget owning an editor, a blur
    /// subscription and an `Item` integration — larger than the feature.
    fn start_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.new(|cx| Editor::single_line(window, cx));
        let subscription = cx.subscribe_in(&editor, window, {
            let editor = editor.clone();
            move |_this, _, event, window, cx| {
                if let editor::EditorEvent::Blurred = event {
                    // Deferred so a double-click that lands inside the editor does
                    // not cancel the rename it just opened.
                    let editor = editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let still_open = this
                            .rename_editor
                            .as_ref()
                            .is_some_and(|current| current == &editor);
                        if still_open && !editor.focus_handle(cx).is_focused(window) {
                            this.finish_renaming(false, window, cx);
                        }
                    });
                }
            }
        });

        let current = self.tab_label();
        self.rename_editor = Some(editor.clone());
        self._rename_subscription = Some(subscription);
        editor.update(cx, |editor, cx| {
            editor.set_text(current, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    fn finish_renaming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.rename_editor.take() else {
            return;
        };
        self._rename_subscription = None;
        if save {
            let typed = editor.read(cx).text(cx).trim().to_string();
            // Blank, or unchanged from what the tab would say anyway, means "no
            // name of its own" rather than a name that happens to match -- so
            // clearing the box is how a tab goes back to its session's title, or
            // to the agent's name when it has none.
            self.custom_name = (!typed.is_empty() && typed != self.inherited_label().as_ref())
                .then(|| SharedString::from(typed));
            self.remember_session_name(cx);
            cx.emit(AgentViewEvent::UpdateTab);
        }
        cx.notify();
        self.focus_handle.focus(window, cx);
    }

    /// Writes down `mode` as the one this tab's session was left in, so the
    /// session comes back in it after a restart or when reopened from a list.
    ///
    /// Kept by session, like its name: a tab's own row goes when the tab
    /// closes, and reopening a closed session is exactly when the mode is
    /// wanted. Only for Claude Code, whose modes are the ones read and passed
    /// back; for another agent there is nothing that would keep the record
    /// true after the user changes mode. Only on this machine, too: a remote
    /// session's transcript cannot be read here, so a change made inside its
    /// CLI would never reach the record and a stale one would win for good.
    fn record_permission_mode(&mut self, record: persistence::StoredMode, cx: &mut Context<Self>) {
        if !keeps_mode_record(&self.agent, self.session_host.as_ref()) {
            return;
        }
        if !record.fell_back {
            self.launch_mode = Some(record.mode.clone());
        }
        let Some(id) = self.session_id().map(str::to_string) else {
            return;
        };
        let already = self
            .recorded_mode
            .as_ref()
            .is_some_and(|(recorded_id, recorded)| {
                *recorded_id == id
                    && recorded.mode == record.mode
                    && recorded.fell_back == record.fell_back
            });
        if !already {
            self.write_permission_mode(id, record, WriteMode::Replace, cx);
        }
    }

    /// Where the transcript stood when the launch began that set this session's
    /// mode aside, if the latest one did.
    fn fallback_on_record(&self, cx: &mut App) -> Option<u64> {
        if !keeps_mode_record(&self.agent, self.session_host.as_ref()) {
            return None;
        }
        let id = self.session_id()?.to_string();
        persistence::AgentViewDb::global(cx)
            .session_mode(id)
            .log_err()
            .flatten()
            .filter(|stored| stored.fell_back)
            .map(|stored| stored.transcript_len)
    }

    /// Writes `record` down for session `id`, and only once it has landed
    /// counts it as written -- so a write that failed is tried again.
    fn write_permission_mode(
        &mut self,
        id: String,
        record: persistence::StoredMode,
        write: WriteMode,
        cx: &mut Context<Self>,
    ) {
        let generation = self.launch_generation;
        let db = persistence::AgentViewDb::global(cx);
        cx.spawn(async move |this, cx| {
            let saved = match write {
                WriteMode::Replace => db.save_session_mode(id.clone(), record.clone()).await,
                WriteMode::IfAbsent => {
                    db.save_session_mode_if_absent(id.clone(), record.clone())
                        .await
                }
            };
            match saved {
                Ok(()) if write == WriteMode::Replace => {
                    this.update(cx, |this, _| {
                        if this.launch_generation == generation
                            && this.session_id() == Some(id.as_str())
                        {
                            this.recorded_mode = Some((id, record));
                        }
                    })
                    .ok();
                }
                Ok(()) => {}
                Err(error) => log::error!("writing down session {id}'s permission mode: {error:#}"),
            }
        })
        .detach();
    }

    /// Drops what the previous launch learned about its session's mode, which
    /// is not the next one's: a tab sent to a new session would otherwise carry
    /// the old session's mode across to the id the CLI writes next.
    fn forget_launch_mode(&mut self) {
        self.launch_mode = None;
        self.recorded_mode = None;
        self.launch_generation += 1;
        self.fell_back_since = None;
        self.transcript = None;
    }

    /// Reads the mode the transcript says the session is in now and writes it
    /// down -- how a mode changed inside the CLI, with Shift+Tab, is learned.
    /// Run when a turn ends and when the CLI exits, which is when the CLI has
    /// written it.
    ///
    /// While this launch is a fallback, the transcript's `default` is the one
    /// this editor had to start in, not a choice of the user's, and is skipped.
    /// A mode the user picked since is written down, and ends the fallback.
    fn sync_permission_mode(&mut self, cx: &mut Context<Self>) {
        if !keeps_mode_record(&self.agent, self.session_host.as_ref()) {
            return;
        }
        let generation = self.launch_generation;
        let chosen_since = self.fell_back_since;
        let session_id = self.session_id().map(str::to_string);
        let transcript = self.transcript.clone();
        let lookup = match (&transcript, &self.session_host, self.session_id()) {
            (None, Some(host @ AgentSessionHost::Local(_)), Some(id)) => {
                Some(host.find(AgentKind::Claude, id, cx))
            }
            _ => None,
        };
        cx.spawn(async move |this, cx| {
            let transcript = match (transcript, lookup) {
                (Some(transcript), _) => transcript,
                (None, Some(lookup)) => match lookup.await.log_err().flatten() {
                    Some(found) => match found.log_path {
                        Some(path) => path,
                        None => return,
                    },
                    None => return,
                },
                (None, None) => return,
            };
            let read = transcript.clone();
            let Some(scan) = cx
                .background_spawn(async move {
                    agent_sessions::last_claude_permission_mode(&read, chosen_since)
                })
                .await
                .log_err()
            else {
                return;
            };
            this.update(cx, |this, cx| {
                // A launch that started, or a session the CLI moved to, while the
                // read was out is not what this transcript speaks for.
                if this.launch_generation != generation
                    || this.session_id() != session_id.as_deref()
                {
                    return;
                }
                this.transcript.get_or_insert(transcript);
                if chosen_since.is_some() && scan.chosen_since.is_none() {
                    return;
                }
                if let Some(line) = scan.last {
                    let record = persistence::StoredMode {
                        mode: line.mode,
                        transcript_len: scan.transcript_len,
                        fell_back: false,
                    };
                    this.fell_back_since = None;
                    this.record_permission_mode(record, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Writes this tab's name down against its session, which outlives the tab.
    ///
    /// Nothing for an untracked tab: with no id there is no session to find it
    /// under later.
    fn remember_session_name(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.session_id() else {
            return;
        };
        let id: Arc<str> = Arc::from(id);
        let name = self.custom_name.clone();
        crate::SessionNames::global(cx).update(cx, |names, cx| names.set(id, name, cx));
    }

    /// Re-runs startup from scratch — the way back after the CLI is installed,
    /// and the way to a fresh process for the same tab.
    pub(crate) fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Taken out by name rather than overwritten in place, because what becomes
        // of this value is the whole point. The tab owns one child process, and
        // the chain that kills it is entirely `Drop`: dropping `TerminalView`
        // drops its `Terminal`, whose `Drop` shuts the pty down and terminates
        // the child.
        //
        // That fires only on the *last* strong handle. `Project` keeps terminals
        // as weak handles, but an audit does not survive the next change, which
        // is what the check is for.
        self.end_previous_mode(cx);
        self.start(false, window, cx);
        cx.notify();
    }

    /// [`Self::restart`] from the "not installed" screen: the CLI is looked
    /// for with the shell environment loaded afresh, since installing it may
    /// have put its folder on a `PATH` the cached environment predates.
    pub(crate) fn check_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_previous_mode(cx);
        self.start(true, window, cx);
        cx.notify();
    }

    /// Abandons the session this tab named and starts a fresh, untracked one.
    ///
    /// The whole origin goes, not just the id, so the tab stops reporting turns
    /// from a transcript it no longer owns and falls back to the pty heuristic.
    pub fn start_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Before the origin goes: once it is untracked the notifier stops
        // listening for turns, and the approval it holds would never be cleared.
        self.reset_turn_state(cx);
        self._subagent_tick = None;
        // The old tick would read the new session's empty `Starting` state as
        // an exited CLI and mark it gone before it has started.
        self._activity_tick = None;
        self.origin = SessionOrigin::default();
        // The name the user gave the session goes with it: the tab is a new
        // conversation, and wearing the old one's name is what the button's own
        // comment says it must not do. `SessionOrigin::default` only drops the
        // title the tab inherited, which is a different field.
        self.custom_name = None;
        self.state = State::Starting;
        self.start(false, window, cx);
        cx.emit(AgentViewEvent::UpdateTab);
        cx.notify();
    }

    /// Starts a sleeping agent again, on the session it was put to sleep in.
    pub(crate) fn wake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_hibernated() {
            return;
        }
        let had_focus = self.focus_handle(cx).contains_focused(window, cx);
        self.stay_under_account();
        let attention = (!self.in_view).then(|| std::mem::take(&mut self.attention));
        self.restart(window, cx);
        self.attention = attention.unwrap_or_default();
        self.refresh_attention(cx);
        if had_focus {
            let handle = self.focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    /// Has the next launch use the account of the last, and not the one in use
    /// by now: only a restart by the user moves an agent.
    fn stay_under_account(&mut self) {
        self.origin.account_home = Some(self.account_home.clone());
    }

    /// Has a sleeping agent run again, for a message to be read by it.
    pub(crate) fn wake_for_message(view: &Entity<Self>, cx: &mut App) -> anyhow::Result<()> {
        if !view.read(cx).is_hibernated() {
            return Ok(());
        }
        let window = view
            .read(cx)
            .window
            .ok_or_else(|| anyhow::anyhow!(mark("It is asleep and its tab is in no window")))?;
        window.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.wake(window, cx))
        })
    }

    pub fn is_hibernated(&self) -> bool {
        matches!(self.state, State::Hibernated)
    }

    /// Ends the agent's CLI if it has been idle for as long as the user set.
    /// True once it has.
    fn hibernate_if_idle(&mut self, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let turn_running = if self.follows_transcript() {
            !self.turns.is_closed()
        } else {
            self.idle.hooked_turn_running
        };
        self.idle.saw_turn(turn_running, now);
        let Some(after) = self.sleeps_after(cx) else {
            return false;
        };
        // A hooked agent's subagents are known only by asking its store, which
        // is done once everything else says it may sleep.
        let facts = self.sleep_facts(self.subagents.any_running(), cx);
        if !self.idle.is_due(facts, after, now) {
            return false;
        }
        if self.follows_transcript() {
            self.hibernate(cx);
            return true;
        }
        self.check_then_hibernate(cx);
        false
    }

    fn sleeps_after(&self, cx: &App) -> Option<std::time::Duration> {
        let settings = crate::agents_settings::AgentsSettings::current(cx);
        match AgentKind::from_builtin_agent_id(self.agent.as_ref())? {
            AgentKind::Claude => settings.hibernate_after,
            AgentKind::Codex => settings.hibernate_codex_after,
            AgentKind::OpenCode => settings.hibernate_opencode_after,
            _ => None,
        }
    }

    fn sleep_facts(&mut self, subagent_running: bool, cx: &mut Context<Self>) -> Facts {
        // An agent without a transcript to follow is resumable once its hooks
        // have shown a turn of this launch, which its store is then asked for.
        let (resumable, turn_over) = if self.follows_transcript() {
            (
                self.reports_turns(),
                self.turns.is_closed() && !self.turns.is_held(),
            )
        } else {
            (
                self.hooks_report_turns()
                    && self.session_id().is_some()
                    && self.idle.turn_on_clock.is_some(),
                !self.idle.hooked_turn_running,
            )
        };
        Facts {
            resumable: self.idle.had_turn && resumable,
            turn_over,
            answering: self.responding,
            awaiting_approval: self.turns.awaiting_approval(),
            subagent_running,
            engaged: self.waits_for_reset() || crate::orchestration::is_engaged(cx.entity_id(), cx),
            // What was typed before this tab found it running is not known.
            draft: self._first_prompt.is_some()
                || self.idle.found_running
                || self.has_unsent_input(cx)
                || self.typed_since_turn_began(cx),
            visible: self.in_view || self.on_screen(cx),
        }
    }

    /// For an agent with hooks: asks its store whether the turn is written
    /// there and no subagent is at work, and the machine whether a command was
    /// left running, and puts it to sleep only if both say there is nothing.
    fn check_then_hibernate(&mut self, cx: &mut Context<Self>) {
        if self.idle.check.is_some() {
            return;
        }
        let Some(AgentSessionHost::Local(providers)) = &self.session_host else {
            return;
        };
        let kind = AgentKind::from_builtin_agent_id(self.agent.as_ref());
        let provider = providers
            .iter()
            .find(|provider| Some(provider.agent()) == kind)
            .cloned();
        let (Some(provider), Some(id), Some(first_turn), Some(latest_turn)) = (
            provider,
            self.session_id().map(str::to_string),
            self.idle.first_turn_on_clock,
            self.idle.turn_on_clock,
        ) else {
            return;
        };
        let pid = self.terminal().and_then(|view| {
            let terminal = view.read(cx).terminal().read(cx);
            terminal
                .pid_getter()
                .map(|getter| getter.fallback_pid())
                .or_else(|| terminal.pid())
        });
        // A turn is seen a tick after it begins, and what it starts first may
        // be in that gap.
        let since = first_turn
            .checked_sub(std::time::Duration::from_secs(2))
            .unwrap_or(first_turn);
        #[cfg(test)]
        let processes_for_tests = self.idle.processes_for_tests;
        let quiet = cx.background_spawn(async move {
            if !provider.work_is_settled(&id, first_turn, latest_turn)? {
                return anyhow::Ok(false);
            }
            #[cfg(test)]
            if let Some(left_running) = processes_for_tests {
                return Ok(!left_running);
            }
            Ok(pid.is_some_and(|pid| !crate::sleep_check::runs_something_newer(pid, since)))
        });
        self.idle.check = Some(cx.spawn(async move |this, cx| {
            let quiet = quiet.await.log_err().unwrap_or(false);
            this.update(cx, |this, cx| {
                this.idle.check = None;
                // Looked at again: the user may have come back meanwhile.
                if quiet
                    && this.idle.turn_on_clock == Some(latest_turn)
                    && this.sleeps_after(cx).is_some()
                    && this.sleep_facts(false, cx).may_sleep()
                {
                    this.hibernate(cx);
                } else {
                    this.idle.start_over();
                }
            })
            .log_err();
        }));
    }

    fn hibernate(&mut self, cx: &mut Context<Self>) {
        log::info!("putting an idle {} to sleep", self.display_name);
        self.sync_permission_mode(cx);
        // A result not looked at yet is still there to be.
        let attention = std::mem::take(&mut self.attention);
        self.end_previous_mode(cx);
        self.attention = attention;
        self.refresh_attention(cx);
        self._mcp_servers = None;
        self.agent_hooks = None;
        self.state = State::Hibernated;
        cx.emit(AgentViewEvent::Activity);
        cx.notify();
    }

    pub(crate) fn last_input_at(&self, cx: &App) -> Option<std::time::Instant> {
        self.terminal()?
            .read(cx)
            .terminal()
            .read(cx)
            .last_input_at()
    }

    /// Whether something was typed after the turn last run had begun. Before
    /// that it was the prompt that began it.
    fn typed_since_turn_began(&self, cx: &App) -> bool {
        let Some(typed) = self.last_input_at(cx) else {
            return false;
        };
        self.idle.turn_began.is_none_or(|began| typed > began)
    }

    /// Whether the tab is the one shown in its pane, focused or not.
    fn on_screen(&self, cx: &Context<Self>) -> bool {
        self.workspace.upgrade().is_some_and(|workspace| {
            workspace.read(cx).panes().iter().any(|pane| {
                pane.read(cx)
                    .active_item()
                    .is_some_and(|item| item.item_id() == cx.entity_id())
            })
        })
    }

    /// The folder the agent runs in.
    pub(crate) fn working_directory(&self, cx: &App) -> Option<std::path::PathBuf> {
        self.terminal()?
            .read(cx)
            .terminal()
            .read(cx)
            .working_directory()
    }

    /// Whether a prompt about the checkout at `checkout` can go to its input:
    /// it works in there, and is not waiting for a permission, which the
    /// prompt would be typed over.
    pub fn takes_work_in(&self, checkout: &std::path::Path, cx: &App) -> bool {
        if self.awaiting_approval() {
            return false;
        }
        let project = self.project.read(cx);
        let directory = match project.is_local() {
            true => self.working_directory(cx),
            false => self.started_in(),
        };
        match directory {
            // Worktrees are often kept inside the main checkout.
            Some(directory) => match checkout_around(&directory).filter(|_| project.is_local()) {
                Some(root) => root == checkout,
                None => directory.starts_with(checkout),
            },
            // Not known: the project's folder, which is the checkout when the
            // project has no other.
            None => project.repositories(cx).len() < 2,
        }
    }

    /// The rows on the agent's screen now.
    pub(crate) fn visible_text(&self, cx: &App) -> Option<String> {
        let terminal = self.terminal()?.read(cx).terminal().read(cx);
        Some(terminal.visible_content())
    }

    /// Sends what is at the agent's prompt.
    pub(crate) fn press_enter(&mut self, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let terminal = self
            .terminal()
            .filter(|_| self.is_working(cx))
            .ok_or_else(|| anyhow::anyhow!(mark("The agent is no longer running")))?
            .read(cx)
            .terminal()
            .clone();
        self.own_input_at = terminal.update(cx, |terminal, _| {
            terminal.input("\r".as_bytes());
            // Only ever pressed on what Zode pasted itself, to be sent.
            terminal.forget_unsent_input();
            terminal.last_input_at()
        });
        // What was typed has been sent, whether or not a turn is seen to begin.
        self.idle.turn_began = Some(cx.background_executor().now());
        Ok(())
    }

    /// Whether the agent is at its prompt with nothing going on and nothing
    /// typed, so that a line sent now is a turn of its own.
    ///
    /// Never one that does not say when it asks for permission: the Enter could
    /// give it.
    pub(crate) fn can_be_spoken_to(&self, cx: &App) -> bool {
        self.ready_for_prompt(cx)
            && self.reports_turns()
            && !self.idle.found_running
            && !self.responding
            && self.turns.is_closed()
            && !self.has_unsent_input(cx)
            && self._first_prompt.is_none()
            && !self.may_be_at_limit()
            && !self.shows_menu(cx)
    }

    /// Whether the CLI could not be started, or ended in an error.
    pub(crate) fn has_failed(&self) -> bool {
        self.failed_exit.is_some() || matches!(self.state, State::Failed(_))
    }

    pub(crate) fn launch_and_turns(&self) -> LaunchAndTurns {
        LaunchAndTurns {
            launch: self.launch_generation,
            ended: self.turns_ended,
            interrupted: self.turns_interrupted,
        }
    }

    /// Whether the agent runs under the account whose home is `home`, or may:
    /// one that is starting does not say yet.
    pub(crate) fn runs_under(&self, home: &std::path::Path, cx: &App) -> bool {
        match self.state {
            State::Starting => crate::account_launch::has_accounts(&self.agent),
            _ => self.is_working(cx) && self.account_home.as_deref() == Some(home),
        }
    }

    /// Whether the agent was started by another agent or an automation, and is
    /// running or about to.
    pub(crate) fn runs_unattended(&self, cx: &App) -> bool {
        self.origin.keeps_prompts && (self.is_working(cx) || matches!(self.state, State::Starting))
    }

    /// Whether its agent was not started because it cannot be made to ask, or
    /// cannot be put on record as one that must.
    pub(crate) fn was_refused(&self) -> bool {
        matches!(
            &self.state,
            State::Failed(reason)
                if *reason == cannot_be_made_to_ask(&self.agent)
                    || *reason == cannot_be_put_on_record(&self.agent)
        )
    }

    /// Why the agent will never get to what it was started for.
    pub(crate) fn failed_to_start(&self) -> Option<Message> {
        match &self.state {
            State::Failed(reason) => Some(reason.clone()),
            State::MissingBinary(_) => Some("its command is not installed".into()),
            State::SessionGone => Some("its session is gone".into()),
            _ => self.undelivered.clone(),
        }
    }

    pub(crate) fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// The folder this tab was opened to work in, when it was given one.
    pub(crate) fn started_in(&self) -> Option<std::path::PathBuf> {
        self.origin.start_in.clone()
    }

    /// What was typed was the answer to a question of the CLI's.
    pub(crate) fn forget_unsent_input(&self, cx: &mut App) {
        if let Some(terminal) = self.terminal() {
            let terminal = terminal.read(cx).terminal().clone();
            terminal.update(cx, |terminal, _| terminal.forget_unsent_input());
        }
    }

    pub(crate) fn note_reported(&mut self, cx: &App) {
        self.input_when_reported = self.last_input_at(cx);
    }

    fn typed_by_user_since_report(&self, cx: &App) -> bool {
        let last = self.last_input_at(cx);
        last != self.input_when_reported && last != self.own_input_at
    }

    /// Whether this agent, which has reported, can be ended for the one that
    /// started it: it does nothing, and the user has not gone on in its tab.
    pub(crate) fn is_left_alone(&self, cx: &App) -> bool {
        self.is_hibernated()
            || (!self.responding
                && !self.awaiting_approval()
                && !self.shows_menu(cx)
                && !self.has_unsent_input(cx)
                && !self.idle.found_running
                && (!self.reports_turns() || self.turns.is_closed())
                && !self.typed_by_user_since_report(cx))
    }

    /// Tells the user when this agent does not hear of their answer by itself.
    pub(crate) fn note_answer_not_told(&self, cx: &mut App) {
        // One at work may be waiting for it, and gets it then.
        if self.reports_turns() || self.responding || !self.is_working(cx) {
            return;
        }
        let name = self.tab_label();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_error(
                    &anyhow::anyhow!(tr_message!(
                        "{name} is not told of your answer by itself: ask it to read its messages",
                        name
                    )),
                    cx,
                )
            })
            .log_err();
    }

    pub(crate) fn is_held_at_start(&self) -> bool {
        self.held_at_start
    }

    /// Notes that the CLI asks something before it takes the task the tab was
    /// opened for. Nobody may be looking at the tab, so the user is told.
    pub(crate) fn set_held_at_start(&mut self, held: bool, cx: &mut Context<Self>) {
        self.held_at_start = held;
        cx.notify();
        if held {
            let name = self.tab_label();
            self.workspace
                .update(cx, |workspace, cx| {
                    workspace.show_error(
                        &anyhow::anyhow!(tr_message!(
                            "{name} waits for you in its tab before it can begin its task",
                            name
                        )),
                        cx,
                    )
                })
                .log_err();
        }
    }

    pub(crate) fn set_name(&mut self, name: SharedString, cx: &mut Context<Self>) {
        self.custom_name = Some(name);
        self.remember_session_name(cx);
        cx.emit(AgentViewEvent::UpdateTab);
        cx.notify();
    }

    /// Drops the terminal the view was showing, and with it the process behind it.
    ///
    /// Separate from `restart` so a test can reach the teardown without also
    /// starting an agent — which is the only way to assert the release, since
    /// `start` would spawn a real one.
    fn end_previous_mode(&mut self, cx: &mut Context<Self>) {
        // Dropped with the terminal it was watching. A watch left running would
        // be waiting on a terminal nobody can see any more, and `start` is about
        // to install the one that replaces it.
        self._exit_watch = None;
        self._shell_close = None;
        // Cleared together: the tick is what keeps the flag honest, so a flag
        // left set with no tick behind it would spin a mark over a tab that is
        // starting from scratch.
        self._activity_tick = None;
        self._subagent_tick = None;
        self.responding = false;
        let before = self.ending.take();
        let ended = self.end_hosted(cx);
        let ending = cx
            .background_spawn(async move {
                if let Some(before) = before {
                    before.await;
                }
                ended.await;
            })
            .shared();
        // Goes on if the tab closes meanwhile.
        cx.background_spawn(ending.clone()).detach();
        self.ending = Some(ending);
        self.undelivered = None;
        self._first_prompt = None;
        self.held_at_start = false;
        self.reset_turn_state(cx);
        let previous = std::mem::replace(&mut self.state, State::Starting);
        Self::warn_if_retained(&previous, cx);
        drop(previous);
    }

    /// Forgets everything derived from the session or terminal being replaced,
    /// so a restart or a change of origin starts clean. A wait that was
    /// announced is withdrawn first: nothing is left to clear it.
    fn reset_turn_state(&mut self, cx: &mut Context<Self>) {
        if let Some(event) = self.turns.set_awaiting_approval(false) {
            cx.emit(AgentViewEvent::Turn(event));
        }
        self.turns = TurnTracker::default();
        // The subagents too. Left behind, the tracker keeps `baselined` set from
        // the process being replaced, so the next one's first read is taken for
        // news and never settles a subagent the old process left running -- which
        // then pins `is_answering`, and with it `keep_awake`.
        self.subagents = SubagentTracker::default();
        self.turn_silence = SilenceWatch::default();
        self.ticks_since_screen_read = 0;
        self.cli_gone = false;
        self.on_cli_ended(cx);
    }

    /// Ends an agent that would otherwise outlive its terminal.
    ///
    /// By its id and not only by way of the terminal, which is not there yet
    /// while the agent starts.
    pub(crate) fn end_hosted(&mut self, cx: &mut App) -> Task<()> {
        let Some(hosted) = self.hosted.take() else {
            return Task::ready(());
        };
        if let State::Terminal(terminal) = &self.state {
            let terminal = terminal.read(cx).terminal().clone();
            terminal.update(cx, |terminal, _| terminal.kill_active_task());
        }
        crate::hosted::end(hosted.id, cx)
    }

    /// Ends the agent this tab knew of and could not reach.
    pub(crate) fn end_unreached(&mut self, cx: &mut App) {
        if let Some(hosted) = self.origin.hosted.take() {
            crate::hosted::end(hosted.id, cx).detach();
        }
    }

    /// Reports a terminal that outlived the restart that replaced it.
    ///
    /// A handle held anywhere else costs a whole child process — the CLI or the
    /// shell under a pty — left running with no view attached to it, invisible
    /// precisely because the surface that showed it is gone. Debug builds only:
    /// this is a tripwire for whoever changes the ownership next, not a check the
    /// shipped app spends anything on.
    fn warn_if_retained(previous: &State, cx: &mut Context<Self>) {
        if !cfg!(debug_assertions) {
            return;
        }

        fn watch<T: 'static>(label: &'static str, entity: &Entity<T>, cx: &mut Context<AgentView>) {
            let weak = entity.downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(5))
                    .await;
                if weak.upgrade().is_some() {
                    log::warn!(
                        "agent {label} outlived the restart that replaced it — something \
                         still holds it, and its child process is still running"
                    );
                }
            })
            .detach();
        }

        match previous {
            State::Terminal(view) => watch("terminal", view, cx),
            State::Shell(view) => watch("shell", view, cx),
            State::Starting
            | State::Hibernated
            | State::MissingBinary(_)
            | State::SessionGone
            | State::Failed(_) => {}
        }
    }

    pub(crate) fn open_install_terminal(
        &mut self,
        command: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                crate::missing_binary::open_install_terminal(workspace, command, window, cx);
            })
            .log_err();
    }

    /// The line above a failed CLI's output: how it ended, and the two things
    /// worth doing next.
    fn render_failed_exit(
        &self,
        code: i32,
        terminal: &Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let terminal = terminal.downgrade();
        h_flex()
            .flex_none()
            .w_full()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().status().error_background)
            .child(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(failed_exit_notice(&self.display_name, code))
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .child(
                Button::new("copy-agent-output", t("Copy Output"))
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let Some(terminal) = terminal.upgrade() else {
                            return;
                        };
                        let output = terminal.read(cx).terminal().read(cx).get_content();
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(output));
                    })),
            )
            .child(
                Button::new("restart-failed-agent", t("Restart"))
                    .style(ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, window, cx| this.restart(window, cx))),
            )
    }

    /// Waits for the agent's CLI to end, and hands the tab back to a shell when
    /// the way it ended says the person meant to leave it.
    ///
    /// One task from the wait through to the new terminal, deliberately. Storing
    /// the second half in this same field would mean dropping the handle of the
    /// task that is running at that moment, and a reader should not have to work
    /// out whether that is survivable.
    fn watch_for_exit(
        &mut self,
        completed: Task<Option<ExitStatus>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._exit_watch = Some(cx.spawn_in(window, async move |this, cx| {
            let status = completed.await;
            this.update(cx, |this, _| {
                this.ran_until = Some(std::time::SystemTime::now());
            })
            .ok();
            if !ends_at_a_prompt(status) {
                if let Some(code) = status.and_then(|status| status.code()) {
                    this.update(cx, |this, cx| {
                        this.failed_exit = Some(code);
                        cx.notify();
                    })
                    .ok();
                }
                return;
            }

            let Ok(building) = this.update(cx, |this, cx| this.build_a_shell(cx)) else {
                return;
            };
            let terminal = match building.await {
                Ok(terminal) => terminal,
                Err(error) => {
                    log::error!("could not open a shell after the agent ended: {error}");
                    return;
                }
            };

            this.update_in(cx, |this, window, cx| {
                // Asked before the swap, because after it the handle belongs to
                // the shell and the answer is always no. If the pty that just
                // died held the keyboard, the shell replacing it has to take it:
                // otherwise a prompt appears, the person types at it, and the
                // keystrokes go to a view on its way out.
                let had_focus = this.focus_handle(cx).contains_focused(window, cx);
                let view = cx.new(|cx| {
                    terminal_tab::agent_terminal_view(
                        terminal,
                        this.workspace.clone(),
                        this.project.downgrade(),
                        window,
                        cx,
                    )
                });
                // Typing `exit` here has to close the tab, the way it closes a
                // terminal tab. `TerminalView` raises `CloseItem` for its own
                // shell, but this tab is the item -- so the event has to be
                // carried the rest of the way out.
                this._shell_close = Some(cx.subscribe(
                    &view,
                    |_this, _view, event: &workspace::item::ItemEvent, cx| {
                        if matches!(event, workspace::item::ItemEvent::CloseItem) {
                            cx.emit(AgentViewEvent::Close);
                        }
                    },
                ));
                this.state = State::Shell(view);
                if had_focus {
                    let handle = this.focus_handle(cx);
                    window.focus(&handle, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Starts an ordinary shell in the folder the agent was working in.
    ///
    /// A new pty rather than the agent's: the agent's is dead, and a dead one
    /// cannot be reopened. That is the whole reason a failed agent keeps its
    /// terminal instead -- its output is on a surface this would replace.
    ///
    /// The directory is read off the dying terminal rather than recomputed from
    /// the project: a resumed session runs where it ran before, which is not
    /// necessarily where this window happens to be pointed.
    fn build_a_shell(&mut self, cx: &mut Context<Self>) -> Task<anyhow::Result<Entity<Terminal>>> {
        let working_directory = match &self.state {
            State::Terminal(view) => view.read(cx).terminal().read(cx).working_directory(),
            _ => None,
        };
        self.project.update(cx, |project, cx| {
            project.create_terminal_shell(working_directory, cx)
        })
    }

    fn start(&mut self, recheck_binary: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.failed_exit = None;
        self.window = Some(window.window_handle());
        self.forget_launch_mode();
        self.leave_unattended_launch(cx);
        let agent = self.agent.clone();
        let intent = self.origin.intent.clone();
        let anchor = self.origin.anchor.clone();
        let prompts = self.requested_prompts;
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        let store = project.read(cx).agent_server_store().clone();
        // Read here, on the main thread, because the decision about where a
        // never-run session should start is made on a background thread where the
        // project cannot be read.
        let default_cwd = self.origin.start_in.clone().or_else(|| {
            project
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        });
        // A remote checkout's bypass is recorded against its host; a guest's
        // has none, and so is never on.
        let bypass_host = BypassHost::for_project(project.read(cx), cx);
        let session_host = self.session_host.clone();
        let browser_env = crate::agent_browser_env::agent_browser_env(
            cx.try_global::<workspace::InIdeBrowser>(),
            project.read(cx).is_local(),
            crate::agent_browser_env::bundled_cli().as_deref(),
            window.window_handle().window_id(),
        );
        let browser_tools_host =
            crate::agent_browser_launch::BrowserToolsHost::of(project.read(cx), cx);
        let mut mcp_servers = crate::agent_browser_launch::McpServers::default();
        if browser_tools_host.is_some() {
            mcp_servers.browser = crate::agent_browser_launch::start_browser_tools(
                &agent,
                workspace.clone(),
                window,
                cx,
            );
            mcp_servers.agents = crate::orchestration::start_tools(&agent, window, cx);
        }
        // The devices are this computer's, which an agent in WSL is not on.
        if matches!(
            browser_tools_host,
            Some(crate::agent_browser_launch::BrowserToolsHost::Local)
        ) {
            mcp_servers.devices = crate::agent_browser_launch::start_device_tools(
                &agent,
                workspace.clone(),
                window,
                cx,
            );
        }
        let first_prompt = self.origin.first_prompt.clone();
        let model = self.origin.model.clone();
        let chosen_home = self.origin.account_home.take();
        // Only a session that is carried on under another account names one.
        let carries_on = chosen_home.is_some();
        let is_local = project.read(cx).is_local();
        let environment_is_handed_over = hands_over_environment(
            project.read(cx).remote_connection_options(cx).as_ref(),
            project.read(cx).path_style(cx),
        );
        let left_running = self.origin.hosted.take();
        let host_id = crate::hosted::id_for_launch(is_local, cx);
        let ending = self.ending.clone();
        // Known from here on, so that closing the tab ends it.
        self.hosted = left_running.clone();
        let session_key = match &intent {
            SessionIntent::Tracked(id) => Some(crate::hosted::session_key(&agent, id)),
            SessionIntent::Untracked | SessionIntent::Fork(_) => None,
        };
        let remembered_session = left_running.as_ref().and_then(|tab| tab.session.as_ref());
        let ran_it_last = session_key.is_some()
            && [self.ran_session.as_ref(), remembered_session].contains(&session_key.as_ref());
        let ran_until = self.ran_until.take();
        // Nobody watched this one start, and what it read since may be a
        // stranger's: it goes on asking until the user says otherwise.
        let mut nobody_watches =
            self.origin.keeps_prompts && prompts == PermissionPrompts::AsConfigured;
        let mut keeps_prompts = nobody_watches
            || self.origin.asks_this_time && prompts == PermissionPrompts::AsConfigured;
        let judged_without_a_folder = self
            .origin
            .judged_without_a_folder()
            .filter(|_| keeps_prompts && !nobody_watches);
        // Read here for the same reason as `default_cwd`. A fork starts in the
        // mode of the session it branches off, which is the id it carries.
        let stored_mode = match &intent {
            SessionIntent::Tracked(id) | SessionIntent::Fork(id)
                if keeps_mode_record(&agent, self.session_host.as_ref()) =>
            {
                persistence::AgentViewDb::global(cx)
                    .session_mode(id.to_string())
                    .log_err()
                    .flatten()
            }
            _ => None,
        };

        self._startup = Some(cx.spawn_in(window, async move |this, cx| {
            // `store` and `project` are strong handles owned by this task, so the
            // updates cannot fail — only `this` is weak, and it is checked.
            if let Some(ending) = ending {
                ending.await;
            }
            let left_running = if is_local && (left_running.is_some() || session_key.is_some()) {
                // Another agent may be on it without having said so.
                let session = match (&intent, &session_host) {
                    (SessionIntent::Tracked(id), Some(host))
                        if !ran_it_last || ran_until.is_some() =>
                    {
                        // As it is now: the anchor is as old as this tab.
                        find_session(&agent, id, anchor.clone(), host, cx)
                            .await
                            .log_err()
                            .flatten()
                            .or_else(|| anchor.clone())
                            .filter(|session| {
                                !ran_it_last || was_written_after(session.updated_at, ran_until)
                            })
                    }
                    _ => None,
                };
                let wanted = crate::hosted::Wanted {
                    remembered: left_running,
                    session: session_key.clone(),
                    agent: agent.to_string(),
                    resumes: session.map(|session| (session.cwd, session.updated_at)),
                };
                cx.background_spawn(async move { crate::hosted::left_running(wanted) })
                    .await
            } else {
                Ok(LeftRunning::Nothing)
            };
            let left_running = match left_running {
                Ok(LeftRunning::Nothing) => {
                    this.update(cx, |this, _| this.hosted = None).ok();
                    None
                }
                Ok(LeftRunning::Found(hosted)) => {
                    this.update(cx, |this, _| this.hosted = Some(hosted.clone()))
                        .ok();
                    Some(hosted)
                }
                // Another tab's, which closing this one must not end.
                Ok(LeftRunning::Taken(reason)) => {
                    this.update(cx, |this, cx| {
                        this.hosted = None;
                        this.state = State::Failed(reason.into());
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| this.fail_to_find_agent(error, cx))
                        .ok();
                    return;
                }
            };
            if let Some(hosted) = left_running {
                let task = agent_task(
                    &agent,
                    agent.to_string().into(),
                    None,
                    Vec::new(),
                    default_cwd.clone(),
                    Default::default(),
                );
                let attached = project
                    .update(cx, |project, cx| {
                        project.attach_hosted_terminal(task, hosted.id.clone(), cx)
                    })
                    .await;
                let attached = match attached {
                    Ok(attached) => attached,
                    // It may well be running. A second one would write to the
                    // same session.
                    Err(error) => {
                        this.update(cx, |this, cx| this.fail_to_find_agent(error, cx))
                            .ok();
                        return;
                    }
                };
                if attached.is_none() {
                    this.update(cx, |this, _| this.hosted = None).ok();
                }
                if let Some(terminal) = attached {
                    let folder = default_cwd.clone();
                    let (_, transcript) =
                        resolve_session(&agent, &intent, anchor, default_cwd, session_host, cx)
                            .await;
                    this.update_in(cx, |this, window, cx| {
                        this.bypassed = hosted.bypassed;
                        this.origin.keeps_prompts |= hosted.keeps_prompts;
                        this.account_home = hosted.account_home.clone();
                        this.note_found_running(&hosted, folder, cx);
                        this.ran_session = session_key.or_else(|| hosted.session.clone());
                        this.hosted = Some(hosted);
                        this.note_hosted_session(cx);
                        this.transcript = transcript;
                        this.idle.found_running = true;
                        this.show_agent(terminal, true, false, window, cx);
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
            let mut anchor = anchor;
            let looked_up = match (judged_without_a_folder, &session_host) {
                // One that cannot be looked up may be anywhere, so it asks.
                (Some(id), Some(host)) => find_session(&agent, &id, None, host, cx)
                    .await
                    .log_err()
                    .map(|found| (id, found)),
                _ => None,
            };
            if let Some((id, found)) = looked_up {
                // Pinned, so that the one started is the one judged.
                anchor = found;
                let folder = anchor
                    .as_ref()
                    .map(|session| session.cwd.clone())
                    .or_else(|| default_cwd.clone());
                let judged = this.update(cx, |this, cx| {
                    let asks = unattended_sessions::asks(
                        agent.as_ref(),
                        bypass_host.as_ref(),
                        &id,
                        folder.as_deref(),
                        cx,
                    );
                    this.origin.asks_this_time = false;
                    this.origin.ask_as(asks, agent.as_ref(), &id);
                    if this.origin.keeps_prompts {
                        cx.emit(AgentViewEvent::UpdateTab);
                    }
                    asks
                });
                let Ok(asks) = judged else {
                    return;
                };
                nobody_watches = asks == unattended_sessions::Asks::FromNowOn;
                keeps_prompts = asks != unattended_sessions::Asks::No;
            }
            let ask_first = if keeps_prompts {
                let known = ask_first_on(&agent, environment_is_handed_over);
                if known.is_none() {
                    this.update(cx, |this, cx| {
                        this.state = State::Failed(cannot_be_made_to_ask(&agent));
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                known
            } else {
                None
            };
            let resolve = store.update(cx, |store, cx| {
                if recheck_binary {
                    store.recheck_agent_binary(&agent, cx)
                } else {
                    store.resolve_agent_binary(&agent, cx)
                }
            });

            let binary = match resolve.await {
                Ok(AgentBinary::Found(path)) => path,
                Ok(AgentBinary::Missing(missing)) => {
                    this.update(cx, |this, cx| {
                        // Both a toast and the screen behind it: the screen is the
                        // durable record, the toast is what reaches someone who
                        // clicked and then looked elsewhere.
                        crate::missing_binary::notify(&workspace, &missing, cx);
                        this.state = State::MissingBinary(missing);
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.state = State::Failed(Message::top_of(&error));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            // Reading the agent's own session store is blocking file and sqlite
            // work, so it goes to a background thread — and it happens here, in
            // the task that was already awaiting the binary, rather than at
            // construction, because a tab has to be able to exist before it knows
            // whether its session is still on disk.
            let (start, transcript) = resolve_session(
                &agent,
                &intent,
                anchor,
                default_cwd.clone(),
                session_host.clone(),
                cx,
            )
            .await;
            let session = match start {
                SessionStart::Fresh => None,
                SessionStart::Command(command) => Some(command),
                SessionStart::Gone => {
                    // Its account may be what is gone, and its sessions with it.
                    let removed = match chosen_home.filter(|_| is_local) {
                        Some(home) => {
                            let agent = agent.clone();
                            cx.background_spawn(async move {
                                crate::account_launch::prepare_home(&agent, home)
                            })
                            .await
                            .err()
                        }
                        None => None,
                    };
                    this.update(cx, |this, cx| {
                        this.state = match removed {
                            Some(error) => State::Failed(unusable_account(&error)),
                            None => State::SessionGone,
                        };
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            // The directory the agent will actually run in. A resumed session
            // runs where it ran before, not where this window happens to be
            // pointed: the conversation's context is that directory. Resolved
            // once, here, because the bypass is looked up against it and
            // `agent_task` spawns in it -- deriving it twice is how the lookup
            // and the spawn come to disagree about which checkout this is.
            let cwd = launch_cwd(session.as_ref(), default_cwd);

            // `--resume` alone starts the CLI in its configured default mode,
            // not the one the session was in, so a session left running without
            // prompts would come back asking -- or in whatever mode the user
            // set as their default. A fork reads its source's transcript and so
            // starts in the mode its source was left in. A transcript that
            // cannot be read leaves the CLI's default, as before.
            //
            // The mode this editor wrote down for the session comes first. The
            // transcript records whatever the CLI ran in, and that includes a
            // launch this editor could only start in the default mode -- after
            // which the transcript would bring every later launch back in the
            // default too.
            let stored_mode = session.is_some().then_some(stored_mode).flatten();
            let chosen_since = stored_mode
                .as_ref()
                .filter(|stored| stored.fell_back)
                .map(|stored| stored.transcript_len);
            let scan = match transcript.clone().filter(|_| session.is_some()) {
                Some(transcript) => cx
                    .background_spawn(async move {
                        agent_sessions::last_claude_permission_mode(&transcript, chosen_since)
                    })
                    .await
                    .log_err(),
                None => None,
            };
            let transcript_len = scan.as_ref().map_or(0, |scan| scan.transcript_len);
            let session_was_resumed = transcript_len > 0;
            // One that must ask starts in no mode it was left in.
            let left_in = previous_mode(stored_mode.as_ref(), scan);
            let previous_mode = left_in.clone().filter(|_| ask_first.is_none());
            let restored = prompts_after_previous_mode(prompts, previous_mode.as_deref());

            let resolved = if keeps_prompts {
                Ok(Vec::new())
            } else {
                resolve_bypass(
                    &agent,
                    &binary,
                    bypass_host.as_ref(),
                    cwd.as_deref(),
                    restored,
                    restored != prompts,
                    &store,
                    cx,
                )
                .await
            };
            // Nobody asked for this bypass; it was read off the transcript. If
            // the flag is gone, the session still opens, the way it is
            // configured, rather than failing over a request never made.
            let resolved = match resolved {
                Err(refusal) if restored != prompts => {
                    log::warn!("not restoring a session's bypass: {refusal}");
                    resolve_bypass(
                        &agent,
                        &binary,
                        bypass_host.as_ref(),
                        cwd.as_deref(),
                        prompts,
                        false,
                        &store,
                        cx,
                    )
                    .await
                }
                resolved => resolved,
            };
            let extra_args = match resolved {
                Ok(extra_args) => extra_args,
                Err(refusal) => {
                    this.update(cx, |this, cx| {
                        this.state = State::Failed(refusal);
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            let bypassed = !extra_args.is_empty();
            let mut extra_args = extra_args;
            extra_args.extend(previous_mode_args(previous_mode.as_deref(), bypassed));
            if let Some(ask_first) = ask_first {
                extra_args.extend(ask_first.args.iter().map(|arg| arg.to_string()));
            }
            // The shared OpenCode server ignores the tab's launch environment
            // when it already exists, and keeps running turns after the CLI exits.
            let opencode_standalone = if agent.as_ref() == project::OPENCODE_AGENT_ID {
                let version =
                    store.update(cx, |store, cx| store.opencode_version(&agent, &binary, cx));
                crate::agent_browser_launch::opencode_standalone_from_probe(version.await)
            } else {
                false
            };
            if opencode_standalone {
                extra_args.push("--standalone".to_string());
                this.update(cx, |this, _| this.runs_private_server = true)
                    .log_err();
            }
            match model.launch_args(agent.as_ref(), opencode_standalone) {
                Ok(args) => extra_args.extend(args),
                Err(refusal) => {
                    this.update(cx, |this, cx| {
                        this.state = State::Failed(Message::top_of(&refusal));
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
            let mut browser_env = browser_env;
            let account = if is_local {
                cx.background_spawn({
                    let agent = agent.clone();
                    // Only what the CLI is told to carry on: a tab whose session
                    // was never written starts a new one.
                    let resumes = match &intent {
                        SessionIntent::Tracked(id) | SessionIntent::Fork(id)
                            if session.is_some() =>
                        {
                            Some(id.clone())
                        }
                        _ => None,
                    };
                    async move {
                        crate::account_launch::prepare_launch(
                            &agent,
                            chosen_home,
                            resumes.as_ref().map(|id| id.as_ref()),
                        )
                    }
                })
                .await
            } else {
                Ok(None)
            };
            let account_home = match account {
                Ok(account) => account.map(|account| {
                    browser_env.extend(account.env);
                    account.home
                }),
                // Starting under the CLI's own sign-in instead would spend
                // another account than the one the user chose.
                Err(error) => {
                    log::error!("preparing the account for {agent} failed: {error:#}");
                    this.update(cx, |this, cx| {
                        this.state = State::Failed(unusable_account(&error));
                        cx.emit(AgentViewEvent::UpdateTab);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            if browser_tools_host.is_some()
                && crate::agent_browser_mcp::takes_session_mcp_server(&agent)
            {
                let known: anyhow::Result<Vec<agent_toolkit::mcp_servers::McpServer>> = cx
                    .background_spawn(async {
                        agent_toolkit::store::load(&agent_toolkit::mcp_servers::file())
                    })
                    .await;
                match known {
                    Ok(known) => {
                        mcp_servers.user = known
                            .into_iter()
                            .filter(|server| server.serves(agent.as_ref()))
                            .collect();
                    }
                    // The agent is of use without them, so it starts.
                    Err(error) => {
                        log::error!("the list of MCP servers: {error:#}");
                        workspace
                            .update(cx, |workspace, cx| workspace.show_error(&error, cx))
                            .ok();
                    }
                }
            }
            let mcp_servers = crate::agent_browser_launch::connect_mcp_servers(
                &agent,
                mcp_servers,
                browser_tools_host.as_ref(),
                cx.background_executor().clone(),
                opencode_standalone,
                crate::first_prompt::runs_through_cmd(&binary),
            )
            .await;
            if let Some((launch, _)) = &mcp_servers {
                if !launch.left_out.is_empty() {
                    let names = launch.left_out.join(", ");
                    let error = anyhow::anyhow!(tr_message!(
                        "{agent} was started without these MCP servers, which it cannot be given \
                         safely here: {names}. See Managing Agents in the docs.",
                        agent,
                        names
                    ));
                    workspace
                        .update(cx, |workspace, cx| workspace.show_error(&error, cx))
                        .ok();
                }
                extra_args.extend(launch.args.iter().cloned());
                browser_env.extend(launch.env.iter().cloned());
            }
            // A hook runs where the agent does, and only a local one can write
            // to the file this tab reads.
            let hooked =
                crate::agent_hooks::HookedAgent::for_launch(agent.as_ref(), opencode_standalone)
                    .filter(|_| {
                        matches!(
                            browser_tools_host,
                            Some(crate::agent_browser_launch::BrowserToolsHost::Local)
                        )
                    });
            let agent_hooks = match hooked {
                Some(hooked) => {
                    // What the CLI is already passed may name settings of its own.
                    let arguments: Vec<String> = session
                        .iter()
                        .flat_map(|session| &session.args)
                        .chain(&extra_args)
                        .cloned()
                        .collect();
                    let status_line = crate::agent_hooks::status_line_launch::launch(
                        hooked,
                        &project,
                        cwd.as_deref(),
                        account_home.as_deref(),
                        &arguments,
                        cx,
                    )
                    .await;
                    crate::agent_hooks_launch::prepare(
                        hooked,
                        &binary,
                        status_line,
                        cx.background_executor(),
                    )
                    .await
                }
                None => None,
            }
            .map(|(hooks, launch)| {
                extra_args.extend(launch.args);
                browser_env.extend(launch.env);
                hooks
            });
            // After every other variable, so that none of them undoes it.
            if let Some(ask_first) = ask_first {
                browser_env.extend(
                    ask_first
                        .env
                        .iter()
                        .map(|(name, value)| (name.to_string(), value.to_string())),
                );
            }
            // Last: for some CLIs it is a bare argument.
            let typed_prompt = match &first_prompt {
                Some(prompt) => {
                    let args = is_local
                        .then(|| crate::first_prompt::prompt_args(&agent, &binary, prompt))
                        .flatten();
                    match args {
                        Some(args) => {
                            extra_args.extend(args);
                            None
                        }
                        None => Some(prompt.clone()),
                    }
                }
                None => None,
            };
            let launch_record = if keeps_prompts && !nobody_watches {
                left_in.map(|mode| set_aside(mode, stored_mode.as_ref(), transcript_len))
            } else {
                launch_record(
                    previous_mode.as_deref(),
                    bypassed,
                    stored_mode.as_ref(),
                    transcript_len,
                )
            };
            let fell_back_since = launch_record
                .as_ref()
                .filter(|record| record.fell_back)
                .map(|record| record.transcript_len);
            let hosted = host_id.map(|id| HostedTab {
                id,
                bypassed,
                account_home: account_home.clone(),
                session: session_key.clone(),
                agent: agent.to_string(),
                keeps_prompts: nobody_watches,
                started_at: Some(std::time::SystemTime::now()),
            });
            let names_its_session =
                matches!(intent, SessionIntent::Tracked(_)) && session.is_some();
            let known = match (&session_host, &cwd) {
                (Some(host), Some(folder)) if nobody_watches && !names_its_session => Some(
                    sessions_already_in(folder, &agent, host, account_home.as_ref(), &this, cx)
                        .await,
                ),
                _ => None,
            };
            // Before it starts: a tab closed meanwhile has to know what to end,
            // and one that is quit meanwhile where to find it.
            let told = this.update(cx, |this, cx| {
                this.account_home = account_home;
                this.ran_session = session_key;
                this.ran_until = None;
                this.hosted = hosted.clone();
                if this.hosted.is_some() {
                    cx.emit(AgentViewEvent::UpdateTab);
                }
                let saved = nobody_watches.then(|| this.save_unattended_sessions(cx));
                let noted = known.map(|known| this.note_unattended_launch(cwd.clone(), known, cx));
                [saved, noted]
            });
            let Ok(records) = told else {
                return;
            };
            // All of them, so that none lands after a refusal took it back.
            let landed = futures::future::join_all(records.into_iter().flatten()).await;
            if let Err(error) = landed.into_iter().collect::<anyhow::Result<()>>() {
                this.update(cx, |this, cx| this.refuse_off_the_record(error, cx))
                    .ok();
                return;
            }
            let terminal = project
                .update(cx, |project, cx| {
                    let task = agent_task(
                        &agent,
                        binary,
                        session.as_ref(),
                        extra_args,
                        cwd,
                        browser_env,
                    );
                    match hosted {
                        Some(hosted) => {
                            let hosted_as = HostedAs {
                                note: hosted.to_stored().unwrap_or_default(),
                                id: hosted.id,
                            };
                            project.create_hosted_terminal_task(task, hosted_as, cx)
                        }
                        None => project.create_terminal_task(task, cx),
                    }
                })
                .await;

            this.update_in(cx, |this, window, cx| {
                // Set here, beside the terminal the args went into, so the field
                // and the argv are decided in one place and cannot drift.
                this.bypassed = bypassed;
                this.fell_back_since = fell_back_since;
                this._mcp_servers = mcp_servers.map(|(_, servers)| servers);
                this.agent_hooks = agent_hooks;
                this.transcript = transcript;
                if let Some(record) = launch_record {
                    this.record_permission_mode(record, cx);
                }
                match terminal {
                    Ok(terminal) => {
                        this.show_agent(
                            terminal,
                            session_was_resumed,
                            first_prompt.is_some(),
                            window,
                            cx,
                        );
                        // Sent once: a restart carries the conversation on. One
                        // yet to be typed is kept until it was.
                        if typed_prompt.is_none() {
                            this.origin.first_prompt = None;
                        }
                        if let Some(prompt) = typed_prompt {
                            this.type_first_prompt(prompt, session_was_resumed || carries_on, cx);
                        }
                    }
                    Err(error) => {
                        // It may have started, and only the answer been lost.
                        this.leave_unattended_launch(cx);
                        this.end_hosted(cx).detach();
                        this.state = State::Failed(Message::top_of(&error));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

impl AgentView {
    /// The agent may be running in the background and could not be asked. The
    /// tab goes on knowing about it without holding it, so that a restart looks
    /// for it again rather than ending it.
    fn fail_to_find_agent(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        log::error!(
            "looking for {} in the background: {error:#}",
            self.display_name
        );
        if let Some(hosted) = self.hosted.take() {
            self.origin.hosted = Some(hosted);
        }
        self.state = State::Failed(tr_message!(
            "Its agent could not be reached in the background: {error}",
            error = Message::of(&error)
        ));
        cx.emit(AgentViewEvent::UpdateTab);
        cx.notify();
    }

    fn show_agent(
        &mut self,
        terminal: Entity<::terminal::Terminal>,
        had_turn: bool,
        sends_prompt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Taken before the handle is given away, and from the `Terminal` rather
        // than the view: this is the only place both are in hand.
        let completed = terminal.read(cx).wait_for_completed_task(cx);
        let workspace = self.workspace.clone();
        let project = self.project.downgrade();
        let view = cx
            .new(|cx| terminal_tab::agent_terminal_view(terminal, workspace, project, window, cx));
        self.state = State::Terminal(view);
        self.watch_for_exit(completed, window, cx);
        crate::orchestration::on_agent_started(cx.entity_id(), cx);
        self.track_responding(cx);
        self.track_subagents(cx);
        self.idle.had_turn = had_turn;
        self.limit_memory.begin_launch(sends_prompt);
        // With a prompt on its way it is about to go on.
        if had_turn && !sends_prompt {
            self.look_for_limit(true, cx);
        }
    }

    /// Types the prompt the tab was opened on, for a CLI that takes none on its
    /// command line.
    fn type_first_prompt(&mut self, prompt: SharedString, resumed: bool, cx: &mut Context<Self>) {
        self._first_prompt = Some(cx.spawn(async move |this, cx| {
            let sent = crate::first_prompt::submit_when_ready(&this, &prompt, resumed, cx).await;
            this.update(cx, |this, cx| {
                this._first_prompt = None;
                this.held_at_start = false;
                let Err(error) = sent else {
                    this.origin.first_prompt = None;
                    return;
                };
                log::warn!("starting an agent on its prompt failed: {error:#}");
                this.undelivered = Some(Message::of(&error));
                cx.notify();
                let name = this.display_name.clone();
                this.workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(
                            &error.context(tr_message!("{name} was not given its task", name)),
                            cx,
                        )
                    })
                    .log_err();
            })
            .ok();
        }));
    }
}

/// Whether an agent that ended this way should leave a shell behind.
///
/// The three yes-cases are all "the person ended it": killed by a signal, which
/// is what a bare Ctrl+C is; a clean zero, which is what a CLI that catches the
/// interrupt and tidies up reports; and 130, the conventional 128 + SIGINT for
/// one that reports being interrupted rather than merely exiting.
///
/// Only the first was observed -- a child killed by SIGINT yields raw wait
/// status 2, `WIFSIGNALED`, so `code()` is `None`. Which of the other two a
/// given agent's CLI picks cannot be found out without driving its interface by
/// hand, so both are covered rather than guessed between; the cost of guessing
/// wrong is exactly the fault this exists to fix.
///
/// Anything else is a failure, and its terminal is left alone. A shell built
/// over it would take a stack trace off the screen at the moment it is worth
/// most.
///
/// `None` is no status at all -- the channel closed without one, which happens
/// when the terminal is dropped rather than when it ends. Nothing to hand back.
fn ends_at_a_prompt(status: Option<ExitStatus>) -> bool {
    status.is_some_and(|status| user_ended_it(status.code()))
}

/// The rule itself, on the exit code alone.
///
/// Split out because `ExitStatus` has no portable constructor, and a rule this
/// load-bearing should be provable on every platform it runs on rather than only
/// on the one whose raw wait status a test can forge.
fn user_ended_it(code: Option<i32>) -> bool {
    matches!(code, None | Some(0) | Some(130))
}

fn failed_exit_notice(display_name: &str, code: i32) -> String {
    match code {
        127 => tr!(
            "{agent} exited with code 127: the command was not found.",
            agent = display_name
        ),
        _ => tr!(
            "{agent} exited with code {code}. Its output is below.",
            agent = display_name,
            code
        ),
    }
}

fn display_name(agent: &AgentId) -> SharedString {
    builtin_agent(agent.as_ref())
        .map(|builtin| SharedString::from(builtin.display_name))
        .unwrap_or_else(|| agent.0.clone())
}

pub(crate) fn mode_name(mode: AgentViewMode) -> &'static str {
    match mode {
        AgentViewMode::Terminal => "terminal",
    }
}

pub(crate) fn mode_from_name(name: &str) -> AgentViewMode {
    match name {
        "terminal" => AgentViewMode::Terminal,
        // Anything else, including a `"chat"` or `"ui"` written down by a build
        // that still had a second mode, comes back as terminal -- the only mode
        // there is.
        _ => AgentViewMode::Terminal,
    }
}

/// Writes down which mode this agent should come back in.
///
/// Recorded per agent and not per workspace: it is a habit of the person using
/// the editor, not a property of the project they happen to have open, so the
/// row is keyed by agent rather than shared between them.
fn remember_mode(agent: &AgentId, mode: AgentViewMode, cx: &mut App) {
    let db = persistence::AgentViewDb::global(cx);
    let agent = agent.to_string();
    cx.background_spawn(async move { db.save_mode(agent, mode_name(mode).to_string()).await })
        .detach_and_log_err(cx);
}

/// The agent's CLI is run as a task rather than typed into a shell, so the pty
/// holds the agent itself: closing the tab ends the session, and no stray shell
/// outlives it. The summary, command echo and rerun button are all off — this is
/// an interactive program, not a build step whose exit code the user waits on.
/// What session, if any, this tab is bound to.
///
/// Replaces an `Option<ResumeTarget>` that was about to have to mean three
/// things — no identity, an id this editor chose, and an id from the agent's own
/// store — which is how the next reader gets it wrong.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum SessionIntent {
    /// No identity. The agent's CLI picks its own session, and this tab cannot be
    /// brought back onto a conversation.
    #[default]
    Untracked,
    /// This tab owns this id. Whether spawning *resumes* it or *starts* it is
    /// decided at spawn time by whether the agent's store holds it — an id
    /// assigned to a tab nobody has typed in yet has no session on disk, and that
    /// is a normal state rather than an error.
    Tracked(SharedString),
    /// A new conversation branched off the session with this id, which is the
    /// source and not something this tab owns: the CLI mints an id of its own
    /// for the branch and never says what it is, so the tab is untracked from
    /// the moment it runs. The source is only read to build the launch command.
    Fork(SharedString),
}

/// What a tab knows about the session it is opening onto.
///
/// One struct rather than two arguments because they are one fact -- a tab
/// either owns a session and inherits its name, or owns neither. Keeping them
/// together is also what makes dropping an identity safe: `SessionGone`'s "Start
/// a New Session" assigns `SessionOrigin::default()` and the name cannot be left
/// behind, where two loose fields would make that a two-line invariant somebody
/// eventually half-writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionOrigin {
    intent: SessionIntent,
    /// The session's title as it read the moment this tab opened onto it.
    ///
    /// A snapshot, deliberately. The index re-summarises a transcript as it
    /// grows, and a tab that re-titled itself under the reader would move the
    /// label they were aiming at.
    title: Option<SharedString>,
    /// The session itself, when whoever opened the tab already looked it up and
    /// vetted it: the directory it ran in and the transcript it is in.
    ///
    /// An id is not enough to name a session. The same id can sit in two project
    /// directories -- a transcript copied, a worktree duplicated -- and a lookup
    /// by id answers with whichever the directory listing reaches first, which
    /// is not necessarily the one that was vetted. The tab runs this one and
    /// reads this one's transcript.
    anchor: Option<SessionSummary>,
    /// Where a session that has no directory of its own starts, in place of the
    /// project's first folder. A resumed session still runs where it ran.
    start_in: Option<std::path::PathBuf>,
    /// What the agent is to do as soon as it runs, for a session started by
    /// another agent or an automation rather than by a person.
    first_prompt: Option<SharedString>,
    /// The account the next launch is under, by its config home, in place of
    /// the one in use. The inner `None` is the CLI's own sign-in.
    account_home: Option<Option<std::path::PathBuf>>,
    /// Whether the agent keeps its permission prompts though its checkout is
    /// set to skip them. So for the life of a tab nobody started by hand,
    /// restarts of it and of the app included, until the user has it skip them.
    keeps_prompts: bool,
    /// [`Self::keeps_prompts`] for this tab as long as it is open, and never
    /// written down: nothing says that nobody watched its conversation, only
    /// that it cannot be told. A start that learns the folder of a tab that did
    /// not know it decides again.
    asks_this_time: bool,
    /// The session, by its agent and id, that [`Self::keeps_prompts`] was taken
    /// over from: the one this tab opens, branches off or carries on.
    unattended_source: Option<(String, String)>,
    /// Whether the session's id was minted for this very tab, so that nothing
    /// can be on record about it.
    is_new: bool,
    /// The model and effort every launch of the tab passes to the CLI, for a
    /// tab an agent started on them. Not kept across restarts of the app.
    model: ModelChoice,
    /// The agent this tab was showing when the app was last quit, if that one
    /// was to go on. Looked for once.
    hosted: Option<HostedTab>,
}

impl SessionOrigin {
    /// The only way to build one, so both rules hold everywhere: a tab with no
    /// session identity inherits no name, and a blank title is no title.
    ///
    /// The fields are private to make that a fact the compiler keeps rather than
    /// a sentence in a doc comment -- a struct literal would slip a whitespace
    /// title straight past the filter and onto a tab.
    pub fn new(intent: SessionIntent, title: Option<&str>) -> Self {
        let title = match &intent {
            SessionIntent::Untracked | SessionIntent::Fork(_) => None,
            SessionIntent::Tracked(_) => title
                .map(str::trim)
                .filter(|title| !title.is_empty())
                // `SharedString: From<T: Into<ArcCow<'static, str>>>`, so a
                // borrowed non-'static `&str` will not convert -- the
                // allocation is required rather than careless.
                .map(|title| SharedString::from(title.to_string())),
        };
        Self {
            intent,
            title,
            anchor: None,
            start_in: None,
            first_prompt: None,
            account_home: None,
            keeps_prompts: false,
            asks_this_time: false,
            unattended_source: None,
            is_new: false,
            model: ModelChoice::default(),
            hosted: None,
        }
    }

    /// The origin of a new conversation with `agent`.
    pub(crate) fn for_new_tab(agent: &AgentId) -> Self {
        Self {
            is_new: true,
            ..Self::new(intent_for_new_tab(agent), None)
        }
    }

    /// Has the agent start on `prompt`, sent without anyone reading it over.
    /// Its launch keeps the CLI's permission prompts whatever the checkout is
    /// set to.
    pub(crate) fn starting_on(mut self, prompt: String) -> Self {
        self.first_prompt = Some(prompt.into());
        self.keeps_prompts = true;
        self
    }

    /// Has the CLI launched with the flags for `model`.
    pub(crate) fn running_on(mut self, model: ModelChoice) -> Self {
        self.model = model;
        self
    }

    /// Starts a session that has no directory of its own in `directory`, one
    /// of the project's folders, rather than in the first of them.
    pub fn starting_in(mut self, directory: std::path::PathBuf) -> Self {
        self.start_in = Some(directory);
        self
    }

    /// Has the CLI ask whatever its checkout is set to when `session`, whose
    /// work this tab carries on, has to be asked for.
    pub(crate) fn carrying_on(
        mut self,
        session: &SessionSummary,
        host: Option<&BypassHost>,
        cx: &mut App,
    ) -> Self {
        let agent = session.agent.builtin_agent_id();
        let asks = unattended_sessions::asks(agent, host, &session.id, Some(&session.cwd), cx);
        self.ask_as(asks, agent, &session.id);
        self
    }

    /// Asks as `session_id` of `agent` has to.
    fn ask_as(&mut self, asks: unattended_sessions::Asks, agent: &str, session_id: &str) {
        match asks {
            unattended_sessions::Asks::No => {}
            unattended_sessions::Asks::ThisTime => self.asks_this_time = true,
            unattended_sessions::Asks::FromNowOn => {
                self.keeps_prompts = true;
                self.unattended_source = Some((agent.to_string(), session_id.to_string()));
            }
        }
    }

    /// Opening a session an automation or another agent started, or a branch of
    /// it, has the agent ask again; unless the user opens it without prompts,
    /// which makes that session theirs.
    fn go_on_asking(
        &mut self,
        agent: &AgentId,
        prompts: PermissionPrompts,
        host: Option<&BypassHost>,
        cx: &mut App,
    ) {
        if self.is_new {
            return;
        }
        let (SessionIntent::Tracked(id) | SessionIntent::Fork(id)) = self.intent.clone() else {
            return;
        };
        let folder = self.anchor.as_ref().map(|session| session.cwd.as_path());
        let asks = unattended_sessions::asks(agent.as_ref(), host, &id, folder, cx);
        match (prompts, &self.intent) {
            (PermissionPrompts::AsConfigured, _) => self.ask_as(asks, agent.as_ref(), &id),
            (PermissionPrompts::SkipOnce, SessionIntent::Tracked(_))
                if asks != unattended_sessions::Asks::No =>
            {
                unattended_sessions::end(agent.as_ref(), &id, cx);
            }
            (PermissionPrompts::SkipOnce, _) => {}
        }
    }

    /// The session [`Self::go_on_asking`] could not judge for want of its
    /// folder: a tab the workspace put back knows only the id.
    fn judged_without_a_folder(&self) -> Option<SharedString> {
        match &self.intent {
            SessionIntent::Tracked(id) | SessionIntent::Fork(id)
                if self.asks_this_time && self.anchor.is_none() =>
            {
                Some(id.clone())
            }
            _ => None,
        }
    }

    /// Pins the origin to the very session `session` is, for a tab that
    /// continues it or branches off it. Ignored for a tab that owns no session:
    /// there is nothing for it to be pinned to.
    pub(crate) fn anchored_on(mut self, session: &SessionSummary) -> Self {
        if !matches!(self.intent, SessionIntent::Untracked) {
            self.anchor = Some(session.clone());
        }
        self
    }

    /// Moves to the session the CLI wrote next. The title stays the one the tab
    /// opened with: it is what the user was aiming at.
    fn follow(&mut self, session: SessionSummary) {
        self.intent = SessionIntent::Tracked(session.id.to_string().into());
        self.anchor = Some(session);
        self.is_new = false;
    }

    /// A tracker that reads the anchor's transcript from the start, or one that
    /// looks the session up by id when there is none.
    fn subagent_tracker(&self) -> SubagentTracker {
        self.anchor
            .clone()
            .map_or_else(SubagentTracker::default, SubagentTracker::following)
    }
}

/// The intent a stored `session_id` column stands for.
///
/// The value reaches this from SQLite as free text and ends up as an element of a
/// spawned process's argv. It goes as its own argument rather than through a
/// shell, so there is no injection path — but `--session-id` accepts only a UUID,
/// and a row that is not one would make the CLI fail in a way nobody could read
/// from the tab. So it is parsed, and anything that will not parse is treated as
/// no id at all: the tab still opens, it simply is not tracked.
fn intent_from_stored(session_id: Option<&str>) -> SessionIntent {
    let Some(id) = session_id else {
        return SessionIntent::Untracked;
    };
    match uuid::Uuid::parse_str(id) {
        Ok(_) => SessionIntent::Tracked(id.to_string().into()),
        Err(error) => {
            log::warn!("ignoring a stored agent session id that is not a UUID: {error}");
            SessionIntent::Untracked
        }
    }
}

/// The name a session was given in a tab that may since have closed, so it comes
/// back under that name from whichever list it is reopened from.
///
/// Not for a fork: a branch is a new conversation, and wearing its source's name
/// would say otherwise.
fn stored_session_name(origin: &SessionOrigin, cx: &mut App) -> Option<SharedString> {
    match &origin.intent {
        SessionIntent::Tracked(id) => crate::SessionNames::global(cx).read(cx).name(id).cloned(),
        SessionIntent::Untracked | SessionIntent::Fork(_) => None,
    }
}

/// Whether a host reached this way is handed the environment a launch names.
/// A Windows host reached over SSH is not: `remote::transport::ssh` leaves the
/// variables out there, to keep the command line short enough.
fn hands_over_environment(
    connection: Option<&remote::RemoteConnectionOptions>,
    path_style: util::paths::PathStyle,
) -> bool {
    !(matches!(connection, Some(remote::RemoteConnectionOptions::Ssh(_)))
        && matches!(path_style, util::paths::PathStyle::Windows))
}

/// What `agent` is started with so that it asks. None where it cannot be made
/// to: it has no such arguments, or it is told by a variable that its host is
/// not handed.
fn ask_first_on(
    agent: &AgentId,
    environment_is_handed_over: bool,
) -> Option<project::agent_server_store::AskFirst> {
    builtin_agent(agent.as_ref())
        .and_then(|builtin| builtin.ask_first)
        .filter(|ask_first| environment_is_handed_over || ask_first.env.is_empty())
}

/// Why an agent nobody watches is not started. Said in the tab, and to the
/// automation or the agent that asked for it.
fn cannot_be_made_to_ask(agent: &AgentId) -> Message {
    tr_message!(
        "{agent} was not started: Zode cannot make it ask for permission, and an agent must \
         ask when an automation or another agent started it or its conversation. Start it \
         yourself in a tab instead.",
        agent = display_name(agent)
    )
}

/// Why an agent nobody watches is not started, said where
/// [`cannot_be_made_to_ask`] is.
fn cannot_be_put_on_record(agent: &AgentId) -> Message {
    tr_message!(
        "{agent} was not started: Zode could not write down that nobody watches it, so its \
         conversation could later be opened without asking for permission. Zode's log says why.",
        agent = display_name(agent)
    )
}

/// The sessions of `kind` on `host`; of Codex those of `account_home`, as each
/// account's home has a list of its own. A store that cannot be read is an
/// error, and not an empty one.
fn list_sessions(
    host: &AgentSessionHost,
    kind: AgentKind,
    account_home: Option<std::path::PathBuf>,
    cx: &App,
) -> Task<anyhow::Result<Vec<SessionSummary>>> {
    let provider = match (host, account_home) {
        (AgentSessionHost::Remote(_), _) => {
            let listing = host.list(cx);
            return cx.background_spawn(async move {
                let listing = listing.await?;
                let unread = listing.unavailable.iter().find(|(agent, _)| *agent == kind);
                if let Some((_, reason)) = unread {
                    anyhow::bail!("{reason}");
                }
                Ok(listing.sessions)
            });
        }
        (AgentSessionHost::Local(_), Some(home)) if kind == AgentKind::Codex => {
            Some(Arc::new(agent_sessions::CodexProvider::new(home))
                as Arc<dyn agent_sessions::SessionProvider>)
        }
        (AgentSessionHost::Local(providers), _) => providers
            .iter()
            .find(|provider| provider.agent() == kind)
            .cloned(),
    };
    let Some(provider) = provider else {
        return Task::ready(Ok(Vec::new()));
    };
    cx.background_spawn(async move {
        // First: a provider knows only then whether its store could be read.
        let sessions = provider.list()?;
        if let agent_sessions::Availability::Unavailable(reason) = provider.availability() {
            anyhow::bail!("{reason}");
        }
        Ok(sessions)
    })
}

/// The sessions of `agent` that a launch in `folder` from now on did not begin:
/// those there are, and those the open tabs hold, written yet or not. A store
/// that cannot be read has none, which has too many asked for rather than too
/// few.
async fn sessions_already_in(
    folder: &std::path::Path,
    agent: &AgentId,
    host: &AgentSessionHost,
    account_home: Option<&std::path::PathBuf>,
    tab: &WeakEntity<AgentView>,
    cx: &mut AsyncWindowContext,
) -> collections::HashSet<String> {
    let mut known: collections::HashSet<String> = cx
        .update(|_, cx| agent_tabs::followed_session_ids(tab.entity_id(), cx))
        .log_err()
        .unwrap_or_default()
        .iter()
        .map(|id| id.to_string())
        .collect();
    let Some(kind) = AgentKind::from_builtin_agent_id(agent.as_ref()) else {
        return known;
    };
    let mut homes = vec![None];
    if kind == AgentKind::Codex && account_home.is_some() {
        homes.push(account_home.cloned());
    }
    for home in homes {
        let Ok(listing) = cx.update(|_, cx| list_sessions(host, kind, home, cx)) else {
            continue;
        };
        let sessions = match listing.await {
            Ok(sessions) => sessions,
            Err(error) => {
                log::warn!("which sessions of {agent} there are already: {error:#}");
                continue;
            }
        };
        let is_local = !host.is_remote();
        let folder = folder.to_path_buf();
        let there = cx
            .background_spawn(async move {
                let folder = unattended_sessions::comparable(&folder, is_local);
                unattended_sessions::sessions_in(&sessions, kind, &folder, is_local)
            })
            .await;
        known.extend(there.iter().map(|id| id.to_string()));
    }
    known
}

/// The agents the agent host runs. Blocking.
fn hosted_agents() -> anyhow::Result<Vec<agent_host::Hosted>> {
    agent_host::list(&project::hosted_terminals::agent_host_directory())
}

/// Puts on record what `launches` have written on `host`, and is done with
/// those that are over. One whose sessions could not be listed or saved is left
/// for a later look.
async fn record_sessions_of(
    launches: Vec<unattended_sessions::ToLookFor>,
    host: AgentSessionHost,
    cx: &mut gpui::AsyncApp,
) {
    let may_run_without_a_tab =
        |look: &unattended_sessions::ToLookFor| look.is_over && look.launch.hosted;
    let hosted = if launches.iter().any(may_run_without_a_tab) {
        cx.background_spawn(async { hosted_agents() })
            .await
            .log_err()
    } else {
        None
    };
    let mut listed = collections::HashMap::default();
    for look in launches {
        let Some(kind) = AgentKind::from_builtin_agent_id(&look.launch.agent) else {
            continue;
        };
        let key = (kind.builtin_agent_id(), look.launch.account_home.clone());
        if !listed.contains_key(&key) {
            let listing = cx.update(|cx| list_sessions(&host, kind, key.1.clone(), cx));
            let sessions = listing.await.log_err().map(Arc::new);
            listed.insert(key.clone(), sessions);
        }
        let Some(sessions) = listed.get(&key).cloned().flatten() else {
            continue;
        };
        let launch = look.launch.clone();
        let written = cx
            .background_spawn(async move {
                let is_local = launch.host == BypassHost::Local;
                unattended_sessions::sessions_in(&sessions, kind, &launch.folder, is_local)
            })
            .await;
        let still_runs = look.launch.hosted
            && hosted
                .as_ref()
                .is_none_or(|agents| agents.iter().any(|agent| agent.id == look.id));
        let saved = cx
            .update(|cx| unattended_sessions::save_written(&look.id, &written, cx))
            .await
            .log_err();
        if saved.is_some() && look.is_over && !still_runs {
            cx.update(|cx| unattended_sessions::settle(&look.id, cx));
        }
    }
}

/// The sessions of `kind` in `folder`, on this machine, that a launch at `since`
/// may have begun, without those other tabs hold. More than one when several agents began there
/// at once. All are taken: one too many asks its user a question, and one too
/// few would act on a stranger's text without asking.
fn sessions_begun_in(
    sessions: &[SessionSummary],
    kind: AgentKind,
    folder: &std::path::Path,
    since: std::time::SystemTime,
    others: &[Arc<str>],
) -> Vec<Arc<str>> {
    let folder = unattended_sessions::comparable(folder, true);
    sessions
        .iter()
        .filter(|session| {
            session.agent == kind
                && session.updated_at >= since
                && unattended_sessions::comparable(&session.cwd, true) == folder
                && begun_at(&session.id).is_none_or(|begun| begun >= since)
                && !others.contains(&session.id)
        })
        .map(|session| session.id.clone())
        .collect()
}

/// When a session was begun, for an id that says so, as Codex's do.
fn begun_at(session_id: &str) -> Option<std::time::SystemTime> {
    let (seconds, nanoseconds) = uuid::Uuid::parse_str(session_id)
        .ok()?
        .get_timestamp()?
        .to_unix();
    Some(std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanoseconds))
}

/// The identity a freshly opened tab starts life with.
///
/// An id is only assigned where the agent's CLI can be told to use it — Claude's
/// `--session-id`. For Codex and Copilot the CLI picks its own id and never tells
/// anyone, so assigning one here would write down an id that is not going to be
/// there to resume: a tab that looks tracked and comes back on nothing.
///
/// Generated at construction rather than at spawn because the tab has to be able
/// to write its id down before it has spawned anything — serialization can happen
/// first.
fn intent_for_new_tab(agent: &AgentId) -> SessionIntent {
    let Some(kind) = AgentKind::from_builtin_agent_id(agent.as_ref()) else {
        return SessionIntent::Untracked;
    };
    let id = uuid::Uuid::new_v4().to_string();
    // Only *whether* the agent accepts an id is read here; the directory is
    // irrelevant to that answer and this tab has none yet. Asking the provider
    // rather than keeping a list of capable agents is what makes the day Codex
    // gains such a flag a one-line change in one crate.
    if agent_sessions::provider_for(kind)
        .new_session_command(&id, std::path::Path::new(""))
        .is_some()
    {
        SessionIntent::Tracked(id.into())
    } else {
        SessionIntent::Untracked
    }
}

/// The command that puts a tab back on its session, or `None` to let the CLI
/// choose for itself.
///
/// An [`SessionIntent::Untracked`] tab has nothing to look up. A `Tracked` one
/// asks the store on the project's host: a session that is there is resumed,
/// and one that is not is started fresh **under the same id**, which is what
/// keeps a tab that was opened and never typed in from coming back broken --
/// Claude writes its transcript only after the first message. A `Fork` one asks
/// the host for its source and branches off it.
///
/// The host decides, never the id the tab remembers: for a remote project that
/// id may be one the remote CLI never received, and only the remote store can
/// say. A host that cannot be asked lands a `Tracked` tab on `Fresh`, which
/// spawns the agent with no session arguments: the same thing every tab did
/// before this feature existed, so the worst case is the old behaviour rather
/// than a dead tab. A `Fork` has nothing to fall back to, so it lands on `Gone`.
async fn resolve_session(
    agent: &AgentId,
    intent: &SessionIntent,
    anchor: Option<SessionSummary>,
    default_cwd: Option<std::path::PathBuf>,
    session_host: Option<AgentSessionHost>,
    cx: &mut gpui::AsyncApp,
) -> (SessionStart, Option<std::path::PathBuf>) {
    let Some(host) = session_host else {
        return (hostless_session_start(intent), None);
    };
    let id = match intent {
        SessionIntent::Untracked => return (SessionStart::Fresh, None),
        SessionIntent::Tracked(id) | SessionIntent::Fork(id) => id.to_string(),
    };
    let Some(kind) = AgentKind::from_builtin_agent_id(agent.as_ref()) else {
        // A user-configured agent: this editor reads four stores and has no
        // business guessing at a fifth's.
        return (SessionStart::Fresh, None);
    };
    let lookup = find_session(agent, &id, anchor, &host, cx).await;
    // Only a transcript on this machine can be read here: a remote host's
    // `log_path` names a file on that host.
    let transcript = match (&host, &lookup) {
        (AgentSessionHost::Local(_), Ok(Some(found))) if kind == AgentKind::Claude => {
            found.log_path.clone()
        }
        _ => None,
    };
    // Asked only to spell the command line, which it builds from the summary
    // without reading anything.
    let commands = agent_sessions::provider_for(kind);
    let start = start_after_lookup(commands.as_ref(), intent, default_cwd, &id, lookup);
    (start, transcript)
}

fn unusable_account(error: &anyhow::Error) -> Message {
    tr_message!(
        "The chosen account could not be used: {error}",
        error = Message::of(error)
    )
}

/// Whether a session was written by another than the CLI that ended at `ended`,
/// whose own last words can be a moment late.
fn was_written_after(written: std::time::SystemTime, ended: Option<std::time::SystemTime>) -> bool {
    ended.is_some_and(|ended| written > ended + std::time::Duration::from_secs(5))
}

/// The session `id` of `agent`, where its host keeps it. For Codex the home of
/// every account is looked in as well.
async fn find_session(
    agent: &AgentId,
    id: &str,
    anchor: Option<SessionSummary>,
    host: &AgentSessionHost,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<Option<SessionSummary>> {
    let Some(kind) = AgentKind::from_builtin_agent_id(agent.as_ref()) else {
        return Ok(None);
    };
    let found = cx.update(|cx| host.find_pinned(kind, id, anchor, cx)).await;
    match (host, found) {
        (AgentSessionHost::Local(_), Ok(None)) if kind == AgentKind::Codex => {
            let id = id.to_string();
            cx.background_spawn(async move { crate::account_launch::find_codex_session(&id) })
                .await
        }
        (_, found) => found,
    }
}

/// What a tab with no host to ask starts as: a collaboration guest's, whose
/// sessions are on a collaborator's machine. A tracked tab starts fresh rather
/// than relaunching under `--session-id <its id>`, which collides once that CLI
/// has written the session; a fork, which has no source it can read, is gone.
fn hostless_session_start(intent: &SessionIntent) -> SessionStart {
    match intent {
        SessionIntent::Untracked | SessionIntent::Tracked(_) => SessionStart::Fresh,
        SessionIntent::Fork(_) => SessionStart::Gone,
    }
}

/// What `intent` comes to once the store has been asked for the session it names
/// -- including when the store could not answer.
fn start_after_lookup(
    provider: &dyn agent_sessions::SessionProvider,
    intent: &SessionIntent,
    default_cwd: Option<std::path::PathBuf>,
    id: &str,
    lookup: anyhow::Result<Option<agent_sessions::SessionSummary>>,
) -> SessionStart {
    match lookup {
        Ok(found) => start_for_intent(provider, intent, default_cwd, found),
        Err(error) => {
            log::warn!("looking up session {id}: {error}");
            match intent {
                // An unreadable store is not the same as a deleted session, and
                // refusing to start on a transient failure would strand a tab
                // that owns its id. Fall back to the behaviour every tab had
                // before this feature existed.
                SessionIntent::Untracked | SessionIntent::Tracked(_) => SessionStart::Fresh,
                // A fork has no id of its own to keep, only a source to branch
                // off. Without the source a blank session would sit under a
                // label that says it is a branch of something, and "Start a New
                // Session" is the honest way to ask for one.
                SessionIntent::Fork(_) => SessionStart::Gone,
            }
        }
    }
}

/// What `intent` comes to once the store has answered for the session it names.
fn start_for_intent(
    provider: &dyn agent_sessions::SessionProvider,
    intent: &SessionIntent,
    default_cwd: Option<std::path::PathBuf>,
    found: Option<agent_sessions::SessionSummary>,
) -> SessionStart {
    match intent {
        SessionIntent::Untracked => SessionStart::Fresh,
        SessionIntent::Tracked(id) => session_start(provider, id, default_cwd, found),
        SessionIntent::Fork(_) => fork_start(provider, found),
    }
}

/// The command that branches a new session off `found`.
///
/// A source the store no longer holds is not replaced by a blank session: a tab
/// that presents itself as a branch and has none of the conversation is the
/// failure [`State::SessionGone`] exists to name.
fn fork_start(
    provider: &dyn agent_sessions::SessionProvider,
    found: Option<agent_sessions::SessionSummary>,
) -> SessionStart {
    let Some(session) = found else {
        return SessionStart::Gone;
    };
    provider
        .resume_command(&session, Fork::New)
        .map(SessionStart::Command)
        // An agent with no fork cannot be asked for one. The callers that offer
        // a fork check that first, so this is not a state a person reaches;
        // starting fresh beats refusing to start.
        .unwrap_or(SessionStart::Fresh)
}

/// The decision, once the store has answered.
///
/// Split from [`resolve_session`] because that function's other half is blocking
/// file and sqlite work behind an `AsyncApp`, and this half is the part with the
/// reasoning in it. Both `resume_command` and `new_session_command` are pure, so
/// this is directly testable without a window, a store on disk, or a fake.
fn session_start(
    provider: &dyn agent_sessions::SessionProvider,
    id: &str,
    default_cwd: Option<std::path::PathBuf>,
    found: Option<agent_sessions::SessionSummary>,
) -> SessionStart {
    if let Some(session) = found {
        return provider
            .resume_command(&session, Fork::Continue)
            .map(SessionStart::Command)
            // An agent that cannot resume a session it *does* hold is not a state
            // this editor has ever seen, but `resume_command` is allowed to say
            // no. Starting fresh beats refusing to start.
            .unwrap_or(SessionStart::Fresh);
    }

    // The tab owns this id but the store has no session under it. Almost always
    // because nobody has typed in the tab yet — Claude writes its transcript only
    // after the first message — so the right move is to start fresh *under the
    // same id*: that keeps the tab's identity and means the next restart finds a
    // real session.
    //
    // The directory is this window's, not the session's: the session never ran,
    // so it has no directory of its own to prefer. `default_cwd` is that window's
    // first worktree, read before this ran — `agent_task`'s own fallback cannot be
    // relied on here, because a command it is handed carries a `cwd` and that is
    // the one it uses.
    //
    // An agent with no flag for this cannot do it at all, and opening an
    // *unrelated* fresh session in a tab that presents itself as a continuation
    // would be the silent lie. It says so instead.
    let Some(cwd) = default_cwd else {
        // No worktree to start in. Rather than invent one, fall back to the
        // behaviour of every tab before this feature: let the CLI choose.
        return SessionStart::Fresh;
    };
    match provider.new_session_command(id, &cwd) {
        Some(command) => SessionStart::Command(command),
        None => SessionStart::Gone,
    }
}

/// What `start` should do about this tab's session.
enum SessionStart {
    /// Spawn with no session arguments and let the CLI decide — either the tab is
    /// untracked, or looking its session up failed in a way that should not cost
    /// the tab.
    Fresh,
    Command(AgentCommand),
    /// Tracked, gone, and unrecoverable for this agent; or a fork whose source
    /// is gone or cannot be read. See [`State::SessionGone`].
    Gone,
}

/// Turns a resolved binary and an already-decided session command into the task
/// the terminal runs.
///
/// `session` carries the arguments and the directory but **not** the program:
/// that comes from `binary`, which `AgentServerStore` resolved against the real
/// `PATH`. An `AgentCommand`'s own `program` is the bare name the agent's store
/// records (`"claude"`), which is not what should be executed.
///
/// Which command it is — resume this session, start one under a chosen id, or
/// nothing at all — is decided in `start`, where the store can be read on a
/// background thread. This function does not choose.
/// Where the agent will run.
///
/// A resumed session runs where it ran before, not where this window happens to
/// be pointed: the conversation's context is that directory. The precedence used
/// to live inside `agent_task`; it is a free function now because the bypass is
/// looked up against this value and the spawn uses it, and one of the two moving
/// without the other is the defect worth a test of its own.
fn launch_cwd(
    session: Option<&AgentCommand>,
    default_cwd: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    session.map(|session| session.cwd.clone()).or(default_cwd)
}

impl AgentView {
    /// Whether this tab's agent was started without permission prompts.
    ///
    /// Reads the field recorded at spawn and deliberately not
    /// `PermissionBypassStore`: the store says what is true *now*, and a reader
    /// who switches the checkout's toggle off would watch the mark vanish from a
    /// tab whose agent is still running unprompted. The mark draws through this
    /// accessor so it and any test cannot end up looking at different things.
    pub(crate) fn runs_without_prompts(&self) -> bool {
        self.bypassed
    }

    /// Whether this tab can be switched to running without prompts.
    ///
    /// Only a tracked session: a restart resumes the session by its id, and a
    /// tab without one -- untracked, or a fork that has not been given its own
    /// -- would come back as a different conversation.
    /// Whether this tab's session is one whose subagents can be read back: a
    /// session on this machine, of an agent that keeps what its subagents did.
    fn offers_subagent_transcripts(&self) -> bool {
        matches!(self.session_host, Some(AgentSessionHost::Local(_)))
            && self.session_id().is_some()
            && matches!(
                AgentKind::from_builtin_agent_id(self.agent.as_ref()),
                Some(AgentKind::Claude | AgentKind::Codex | AgentKind::OpenCode)
            )
    }

    fn show_subagent_transcripts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.offers_subagent_transcripts() {
            return;
        }
        let Some(AgentSessionHost::Local(providers)) = &self.session_host else {
            return;
        };
        let kind = AgentKind::from_builtin_agent_id(self.agent.as_ref());
        let Some(provider) = providers
            .iter()
            .find(|provider| Some(provider.agent()) == kind)
            .cloned()
        else {
            return;
        };
        let Some(session_id) = self.session_id().map(Arc::<str>::from) else {
            return;
        };
        let known = self
            .origin
            .anchor
            .clone()
            .filter(|session| session.id == session_id);
        let workspace = self.workspace.clone();
        // The workspace reads its items when it opens a modal, this one among
        // them, so it cannot be asked while this tab is being updated.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| {
                        SubagentTranscripts::new(provider, session_id, known, cx)
                    });
                })
                .log_err();
        });
    }

    pub fn offers_restart_without_prompts(&self) -> bool {
        !self.bypassed && self.session_id().is_some() && agent_can_skip_prompts(self.agent.as_ref())
    }

    /// Asks the next start of this tab to skip the prompts, the way the rail's
    /// one-off launch does: for this tab only, and never written down, so a tab
    /// restored after a restart asks whatever its checkout asks. Whether the
    /// flag is actually passed is still `resolve_bypass`'s call.
    fn request_skipping_prompts(&mut self, cx: &mut App) -> bool {
        if !self.offers_restart_without_prompts() {
            return false;
        }
        self.requested_prompts = PermissionPrompts::SkipOnce;
        self.origin.keeps_prompts = false;
        self.origin.asks_this_time = false;
        if let Some(id) = self.session_id() {
            unattended_sessions::end(self.agent.as_ref(), id, cx);
        }
        true
    }

    /// Restarts the agent on the same session, without permission prompts.
    ///
    /// A CLI's permission mode is fixed for the life of its process, so the
    /// running one is replaced by one resuming the same conversation.
    pub fn restart_without_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.request_skipping_prompts(cx) {
            return;
        }
        self.restart(window, cx);
        cx.emit(AgentViewEvent::UpdateTab);
    }
}

/// The Claude modes a resumed session is started back in with
/// `--permission-mode`. `bypassPermissions` is not one: running without prompts
/// goes through [`resolve_bypass`], which confirms the flag first. A mode this
/// list does not know is left to the CLI's default rather than passed to a
/// CLI that might refuse it and not start.
const RESTORABLE_PERMISSION_MODES: &[&str] = &["acceptEdits", "auto", "plan", "dontAsk", "manual"];

/// A session that was last running without prompts asks for that again, the
/// way the one-off launch does -- so the flag is still verified and the tab
/// still marked. Anything the reader asked for by name is left as asked.
fn prompts_after_previous_mode(
    prompts: PermissionPrompts,
    previous_mode: Option<&str>,
) -> PermissionPrompts {
    match (prompts, previous_mode) {
        (PermissionPrompts::AsConfigured, Some("bypassPermissions")) => PermissionPrompts::SkipOnce,
        _ => prompts,
    }
}

/// The arguments that start a resumed session back in its previous mode, when
/// that mode is not running without prompts. A launch that is bypassing already
/// carries its flag, and a second mode beside it would contradict it.
fn previous_mode_args(previous_mode: Option<&str>, bypassed: bool) -> Vec<String> {
    match previous_mode {
        Some(mode) if !bypassed && RESTORABLE_PERMISSION_MODES.contains(&mode) => {
            vec!["--permission-mode".to_string(), mode.to_string()]
        }
        _ => Vec::new(),
    }
}

fn is_claude(agent: &AgentId) -> bool {
    AgentKind::from_builtin_agent_id(agent.as_ref()) == Some(AgentKind::Claude)
}

/// Whether this editor keeps its own record of `agent`'s session modes: Claude
/// Code on this machine. See [`AgentView::record_permission_mode`].
fn keeps_mode_record(agent: &AgentId, host: Option<&AgentSessionHost>) -> bool {
    is_claude(agent) && matches!(host, Some(AgentSessionHost::Local(_)))
}

/// The mode a resumed session goes back to: whichever of the one this editor
/// wrote down for it and the one its transcript last records is newer.
///
/// The record is only rewritten when a turn ends or the CLI exits, so a mode
/// switched to after that -- before quitting mid-turn, say -- is only in the
/// transcript, and a line that starts past where the record was written wins.
/// A transcript shorter than that offset was rewritten, and its offset proves
/// nothing, so its last line wins too.
///
/// Except after a launch that fell back: its `default` lines are the default
/// this editor had to start in, and the bypass the user chose stays. A mode
/// the user picked since is theirs, and from then on so is the last line,
/// `default` included.
fn previous_mode(
    stored: Option<&persistence::StoredMode>,
    scan: Option<PermissionModeScan>,
) -> Option<String> {
    let Some(stored) = stored else {
        return scan.and_then(|scan| scan.last).map(|line| line.mode);
    };
    let Some(scan) = scan else {
        return Some(stored.mode.clone());
    };
    let rewritten = scan.transcript_len < stored.transcript_len;
    let Some(last) = scan.last else {
        return Some(stored.mode.clone());
    };
    let transcript_wins = if !stored.fell_back {
        rewritten || last.line_start >= stored.transcript_len
    } else if rewritten {
        last.mode != "default"
    } else {
        scan.chosen_since.is_some()
    };
    Some(if transcript_wins {
        last.mode
    } else {
        stored.mode.clone()
    })
}

/// What a launch writes down for its session, read at `transcript_len`.
///
/// A launch running in the mode it set out to is written down as that mode. A
/// bypass that could not be restored is written down as the bypass, marked as
/// fallen back: what the transcript gains from then on is the default this
/// editor had to start in, not a choice of the user's. A launch that falls back
/// again keeps the offset of the first, whose default lines are no more the
/// user's than its own.
fn launch_record(
    previous_mode: Option<&str>,
    bypassed: bool,
    stored: Option<&persistence::StoredMode>,
    transcript_len: u64,
) -> Option<persistence::StoredMode> {
    if fell_back(previous_mode, bypassed) {
        let since = stored
            .filter(|stored| stored.fell_back)
            .map_or(transcript_len, |stored| stored.transcript_len);
        return Some(persistence::StoredMode {
            mode: "bypassPermissions".to_string(),
            transcript_len: since,
            fell_back: true,
        });
    }
    launched_mode(previous_mode, bypassed).map(|mode| persistence::StoredMode {
        mode,
        transcript_len,
        fell_back: false,
    })
}

/// What a launch that asks only this time writes down: the mode its session was
/// left in, for the next launch to go back to. The default it runs in is not the
/// user's choice, as with a bypass that could not be restored.
fn set_aside(
    left_in: String,
    stored: Option<&persistence::StoredMode>,
    transcript_len: u64,
) -> persistence::StoredMode {
    persistence::StoredMode {
        mode: left_in,
        // None was read, which says nothing of where it ends.
        transcript_len: match (transcript_len, stored) {
            (0, Some(stored)) => stored.transcript_len,
            _ => transcript_len,
        },
        fell_back: true,
    }
}

/// How [`AgentView::write_permission_mode`] treats a row already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteMode {
    Replace,
    IfAbsent,
}

/// The mode a launch runs in, to be written down for its session.
///
/// Without prompts when the argv carries the bypass flag -- asked for or
/// restored alike. Otherwise the mode the session was left in, which the argv
/// either restores or, for `default` and any mode the CLI takes no flag for,
/// leaves to the CLI as it was; the next turn end reads what it really is. The
/// exception is a bypass that could not be restored: that launch runs in the
/// default, and writing that down would lose the mode the user chose.
fn launched_mode(previous_mode: Option<&str>, bypassed: bool) -> Option<String> {
    if bypassed {
        return Some("bypassPermissions".to_string());
    }
    previous_mode
        .filter(|mode| *mode != "bypassPermissions")
        .map(str::to_string)
}

/// Whether a launch is running in the default only because the bypass its
/// session was left in could not be restored. While it is, what the CLI reports
/// is this editor's fallback rather than the user's choice. A launch the user
/// asked to run differently -- without prompts, say -- is not one.
fn fell_back(previous_mode: Option<&str>, bypassed: bool) -> bool {
    previous_mode == Some("bypassPermissions") && !bypassed
}

const RESTART_WITHOUT_PROMPTS_LABEL: &str = mark("Restart Without Permission Prompts");

/// Whether this editor knows the flag that runs `agent` without permission
/// prompts. Anything offering to skip them checks this first, since for an
/// agent without one the only outcome would be a refusal.
pub fn agent_can_skip_prompts(agent: &str) -> bool {
    builtin_agent(agent).is_some_and(|builtin| builtin.bypass_flag.is_some())
}

/// The extra arguments this launch should carry, or the reason it must not
/// happen at all.
///
/// Fails closed on every uncertain answer. A checkout whose bypass is on and
/// whose flag cannot be confirmed present does **not** fall through to a plain
/// launch: the reader turned the prompts off deliberately, and an agent that
/// silently keeps asking is a quieter failure than a refusal but a worse one --
/// they would discover it only by watching the agent stop and wait.
///
/// `restoring` is a bypass read off a session that was already running with
/// it. See [`restored_bypass_outcome`] for the one answer that changes.
async fn resolve_bypass(
    agent: &AgentId,
    binary: &std::path::Path,
    host: Option<&BypassHost>,
    cwd: Option<&std::path::Path>,
    prompts: PermissionPrompts,
    restoring: bool,
    store: &Entity<AgentServerStore>,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<String>, Message> {
    // Only `AsConfigured` has to go and ask the checkout; a launch the reader
    // picked by name has already said what it wants. Which is also why the
    // missing-cwd guard lives in that arm alone -- a one-off must not quietly
    // fall back to prompting because this window happens to have no folder
    // open, since the reader would then watch it stop and wait with no reason
    // given.
    let wanted = match prompts {
        PermissionPrompts::SkipOnce => true,
        PermissionPrompts::AsConfigured => {
            let (Some(cwd), Some(host)) = (cwd, host) else {
                return Ok(Vec::new());
            };
            let bypass = cx.update(|_, cx| PermissionBypassStore::global(cx));
            let Ok(bypass) = bypass else {
                return Ok(Vec::new());
            };
            bypass.update(cx, |bypass, cx| bypass.load(cx)).await;
            bypass.read_with(cx, |bypass, _| bypass.is_enabled(host, cwd))
        }
    };
    if !wanted {
        return Ok(Vec::new());
    }

    let name = builtin_agent(agent.as_ref())
        .map(|builtin| builtin.display_name)
        .unwrap_or_else(|| agent.as_ref());

    let Some(flag) = builtin_agent(agent.as_ref()).and_then(|builtin| builtin.bypass_flag) else {
        return Err(no_mapping_refusal(name, prompts));
    };

    let check = store
        .update(cx, |store, cx| {
            store.verify_bypass_flag(agent, binary.to_path_buf(), cx)
        })
        .await;

    if restoring {
        restored_bypass_outcome(name, flag, check)
    } else {
        bypass_outcome(name, flag, check)
    }
}

/// [`bypass_outcome`] for a session coming back in the mode it was left in.
///
/// A probe that could not answer keeps the flag here. The probe runs while the
/// app is starting, with every restored tab and shell competing for the
/// machine, and `--help` missing its deadline then is common. Treating that as
/// a refusal opened the session in the CLI's default mode, which the CLI then
/// recorded as the session's mode -- so one slow start lost the bypass for
/// every restart after it. The session already ran with this flag; if the CLI
/// no longer takes it, it says so on start instead of running quietly. A flag
/// the help shows is gone is still refused.
fn restored_bypass_outcome(
    name: &str,
    flag: &str,
    check: BypassCheck,
) -> Result<Vec<String>, Message> {
    match check {
        BypassCheck::Unprobed { reason } => {
            log::warn!("restoring {name}'s bypass without confirming `{flag}`: {reason}");
            Ok(vec![flag.to_string()])
        }
        check => bypass_outcome(name, flag, check),
    }
}

/// An agent this editor knows no auto-approve flag for, in a checkout set to run
/// without prompts.
///
/// A refusal and not a plain launch. Launching looks like the forgiving choice
/// and is the dangerous one: the reader turned the prompts off on purpose, and
/// an agent that goes on asking anyway is a failure they find out about by
/// watching it stall.
fn no_mapping_refusal(name: &str, prompts: PermissionPrompts) -> Message {
    match prompts {
        // Named the checkout, because that is what the reader has to change.
        PermissionPrompts::AsConfigured => tr_message!(
            "{name} has no flag for running without permission prompts, and this \
             checkout is set to run agents without them. Turn that off for this \
             checkout to start {name} here.",
            name
        ),
        // Nothing to turn off -- the request was this launch and no more, so
        // the only move left is to start it the ordinary way.
        PermissionPrompts::SkipOnce => tr_message!(
            "{name} has no flag for running without permission prompts, so it \
             cannot be started without them. Start it normally instead.",
            name
        ),
    }
}

/// What a verified, absent or unprobeable flag means for the launch.
///
/// Split from the I/O that feeds it so the decision can be tested without a
/// window, a store, or the agent's CLI installed -- the same reason the flag
/// parser is a free function. Every arm that is not `Present` refuses, and each
/// says which of the two it was, because "the flag is gone" and "nobody could
/// tell" call for different next moves from the reader.
fn bypass_outcome(name: &str, flag: &str, check: BypassCheck) -> Result<Vec<String>, Message> {
    match check {
        BypassCheck::Present => Ok(vec![flag.to_string()]),
        BypassCheck::Absent { flag, binary } => Err(tr_message!(
            "{name} was asked to run without permission prompts, but `{flag}` is \
             not in `{binary} --help`. The installed CLI no longer takes that flag.",
            name,
            flag,
            binary = binary.display()
        )),
        BypassCheck::Unprobed { reason } => Err(tr_message!(
            "{name} was asked to run without permission prompts, but whether \
             `{flag}` is still supported could not be checked: {reason}.",
            name,
            flag,
            reason
        )),
    }
}

/// `cwd` is resolved by the caller rather than here, because the permission
/// bypass is looked up against the directory the agent will run in and the two
/// must be the same value. Deriving it twice is how they come to disagree.
///
/// `extra_args` is appended after the session's own. A session's args carry an
/// id or a resume flag and are positionally meaningful to some CLIs; a bypass
/// flag is not, so it goes last.
fn agent_task(
    agent: &AgentId,
    binary: std::path::PathBuf,
    session: Option<&AgentCommand>,
    extra_args: Vec<String>,
    cwd: Option<std::path::PathBuf>,
    env: collections::HashMap<String, String>,
) -> SpawnInTerminal {
    let label = builtin_agent(agent.as_ref())
        .map(|builtin| builtin.display_name.to_string())
        .unwrap_or_else(|| agent.to_string());

    SpawnInTerminal {
        id: TaskId(format!("agent:{agent}")),
        full_label: label.clone(),
        label,
        command_label: binary.to_string_lossy().into_owned(),
        command: Some(binary.to_string_lossy().into_owned()),
        args: {
            // A resume command is whole as the store built it; only a fresh
            // start needs the subcommand that opens the chat.
            let mut args = match session {
                Some(session) => session.args.clone(),
                None => builtin_agent(agent.as_ref())
                    .map(|builtin| {
                        builtin
                            .launch_args
                            .iter()
                            .map(|arg| arg.to_string())
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            args.extend(extra_args);
            args
        },
        cwd,
        env,
        reveal: RevealStrategy::Never,
        hide: HideStrategy::Never,
        show_summary: false,
        show_command: false,
        show_rerun: false,
        ..SpawnInTerminal::default()
    }
}

impl Focusable for AgentView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.state {
            State::Terminal(terminal) | State::Shell(terminal) => terminal.focus_handle(cx),
            _ => self.focus_handle.clone(),
        }
    }
}

/// One size for the agent's glyph and the typing mark that takes its place.
const AGENT_TAB_MARK_SIZE: IconSize = IconSize::Small;

impl workspace::item::Item for AgentView {
    type Event = AgentViewEvent;

    // A tab dragged to another pane is removed from one and added to the other.
    fn on_removed(&self, _cx: &mut Context<Self>) {
        self.closed_by_user.set(true);
    }

    fn added_to_workspace(
        &mut self,
        _workspace: &mut Workspace,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.closed_by_user.set(false);
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(workspace::item::ItemEvent)) {
        match event {
            // The same outward event: `UpdateTab` is how an item asks its pane
            // to redraw the tab, and that is all either of these wants.
            AgentViewEvent::UpdateTab | AgentViewEvent::Activity => {
                f(workspace::item::ItemEvent::UpdateTab)
            }
            AgentViewEvent::Close => f(workspace::item::ItemEvent::CloseItem),
            AgentViewEvent::Turn(_) | AgentViewEvent::Attention => {}
        }
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.tab_label()
    }

    /// The label, with the rename editor laid over it while one is open.
    ///
    /// Over rather than instead of: swapping the two resizes the tab as the
    /// editor appears, which moves the tab the user just clicked out from under
    /// the pointer. The label stays, drawn transparent, and holds the width.
    ///
    /// No agent glyph here. The pane draws that from `tab_icon` below, and
    /// sizes and mutes it to match every other tab; drawing one here as well put
    /// two agent glyphs on the tab. `TerminalView`, which this is modelled on,
    /// gets away with its own icon because it implements no `tab_icon` at all.
    ///
    /// The typing mark is the one icon drawn here, and only because `tab_icon` hands
    /// its slot over for exactly as long as it is: an `Icon` cannot be animated,
    /// so the mark has to be built where elements are. It is not a second glyph
    /// beside the first — it is the first one's place, borrowed. Anything else
    /// added here is the duplicate this paragraph is warning about.
    fn tab_content(
        &self,
        params: workspace::item::TabContentParams,
        _window: &Window,
        cx: &App,
    ) -> AnyElement {
        let handle = self.self_handle.clone();
        // What `ui::Tab` paints behind this content. The mark floors its dots
        // against it, and the panel's background is not what a tab sits on.
        let tab_background = if params.filled {
            ui::brand_solid(cx)
        } else if params.selected {
            cx.theme().colors().tab_active_background
        } else {
            cx.theme().colors().tab_inactive_background
        };
        h_flex()
            .gap_1()
            .when(!params.selected, |this| {
                this.track_focus(&self.focus_handle)
            })
            .on_action({
                let handle = handle.clone();
                move |_: &RenameAgent, window, cx| {
                    handle
                        .update(cx, |this, cx| this.start_renaming(window, cx))
                        .ok();
                }
            })
            .on_action({
                let handle = handle.clone();
                move |_: &ShowSubagentTranscripts, window, cx| {
                    handle
                        .update(cx, |this, cx| this.show_subagent_transcripts(window, cx))
                        .ok();
                }
            })
            .on_action({
                let handle = handle.clone();
                move |_: &RestartAgentWithoutPrompts, window, cx| {
                    handle
                        .update(cx, |this, cx| this.restart_without_prompts(window, cx))
                        .ok();
                }
            })
            // First, in the place `tab_icon` has given up while this is drawn:
            // the glyph that says which agent and the mark that says it is
            // working occupy one slot, so the label never shifts.
            //
            // The same typing mark, in the same colour, the worktree panel gives
            // the same fact. A second vocabulary for one meaning is how a mark
            // stops carrying information.
            .children(
                (self.tab_glyph() == tab_glyph::AgentTabGlyph::Working).then(|| {
                    AgentTypingMark::new(
                        // Keyed by the tab: every agent tab shares this call site,
                        // and one id for all of them is one animation state for all
                        // of them.
                        ("agent-tab-typing", self.self_handle.entity_id()),
                        agent_icon(self.agent.as_ref()),
                        agent_working_color(self.agent.as_ref()),
                    )
                    .size(AGENT_TAB_MARK_SIZE)
                    .background(tab_background)
                }),
            )
            .children(self.runs_without_prompts().then(|| {
                // The same glyph and colour the checkout card uses for the same
                // fact. A second vocabulary for one meaning is how a mark stops
                // carrying information.
                div()
                    .id("agent-ran-without-prompts")
                    .child(ui::permission_bypass_icon())
                    .tooltip(Tooltip::text(t(
                        "This agent runs without permission prompts",
                    )))
            }))
            .child(
                // `min_w_0` and `truncate`: a long session title shrinks to the width
                // the pane gives a tab label rather than pushing the tab wider.
                div()
                    .relative()
                    .min_w_0()
                    .child(
                        Label::new(self.tab_label())
                            .color(params.text_color())
                            .truncate()
                            .when(self.rename_editor.is_some(), |this| this.alpha(0.)),
                    )
                    .when_some(self.rename_editor.clone(), |this, editor| {
                        let confirm = handle.clone();
                        let cancel = handle.clone();
                        this.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .child(editor)
                                .on_action(move |_: &menu::Confirm, window, cx| {
                                    confirm
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(true, window, cx)
                                        })
                                        .ok();
                                })
                                .on_action(move |_: &menu::Cancel, window, cx| {
                                    cancel
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(false, window, cx)
                                        })
                                        .ok();
                                }),
                        )
                    }),
            )
            .into_any()
    }

    fn tab_extra_context_menu_actions(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<(SharedString, Box<dyn gpui::Action>)> {
        let mut actions: Vec<(SharedString, Box<dyn gpui::Action>)> =
            vec![(t("Rename").into(), Box::new(RenameAgent))];
        if self.offers_subagent_transcripts() {
            actions.push((
                t("Read Subagents").into(),
                Box::new(ShowSubagentTranscripts),
            ));
        }
        if self.offers_restart_without_prompts() {
            actions.push((
                translate(RESTART_WITHOUT_PROMPTS_LABEL).into(),
                Box::new(RestartAgentWithoutPrompts),
            ));
        }
        actions
    }

    fn handle_drop(
        &self,
        _active_pane: &Pane,
        dropped: &dyn std::any::Any,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.take_dropped_paths(dropped, window, cx)
    }

    /// The vendor's glyph — except while the agent is answering, when
    /// `tab_content` draws the typing mark in this slot's place.
    ///
    /// Given up rather than drawn alongside, because the two say the same thing
    /// about the same tab and a strip carrying both reads as two agents. The
    /// swap has to happen there and not here because an [`Icon`] cannot be
    /// animated: only an element can, and this returns an icon.
    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        let glyph = self.tab_glyph();
        match glyph.status_icon() {
            Some((icon, _)) => Some(Icon::new(icon)),
            None => (glyph != tab_glyph::AgentTabGlyph::Working)
                .then(|| Icon::new(agent_icon(self.agent.as_ref()))),
        }
    }

    /// The vendor's own colour, as the rail draws the same mark, unless the tab
    /// shows a status glyph, which takes the status colour.
    fn tab_icon_color(&self, _cx: &App) -> Option<Color> {
        Some(match self.tab_glyph().status_icon() {
            Some((_, color)) => color,
            None => Color::Custom(agent_color(self.agent.as_ref())),
        })
    }

    /// The size the typing mark is drawn at in this same slot, so the tab
    /// keeps its size when the agent starts answering. Claude's twelve rays
    /// also need it: at the shared twelve pixels they read as a fuzzy dot.
    fn tab_icon_size(&self, _cx: &App) -> Option<IconSize> {
        Some(AGENT_TAB_MARK_SIZE)
    }

    fn is_busy(&self, _cx: &App) -> bool {
        self.responding
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        None
    }
}

impl workspace::item::SerializableItem for AgentView {
    fn serialized_item_kind() -> &'static str {
        "AgentView"
    }

    fn cleanup(
        workspace_id: workspace::WorkspaceId,
        alive_items: Vec<workspace::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        let db = persistence::AgentViewDb::global(cx);
        cx.background_spawn(async move { db.delete_unloaded(workspace_id, alive_items).await })
    }

    /// Restores the tab *and* points it back at its conversation.
    ///
    /// The conversation itself is never reconstructed here — it is the agent's own
    /// state, and an editor that rebuilt a transcript would be inventing one. What
    /// is restored is the tab's **identity**: the session id it owns, handed back
    /// to the agent's own CLI so that `--resume` does the continuing. That is why
    /// this can be faithful rather than a plausible-looking lie.
    ///
    /// Whether the id resumes or starts fresh is not decided here. `start` asks
    /// the agent's store at spawn time, because a tab that was opened and never
    /// typed in has an id and no session on disk yet.
    ///
    /// Starting the agent is the point rather than a side effect — a restored tab
    /// that will not answer until it is clicked is a picture of an agent, not an
    /// agent. `Self::new` runs `start`, which is what does it.
    fn deserialize(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: workspace::WorkspaceId,
        item_id: workspace::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        let db = persistence::AgentViewDb::global(cx);
        window.spawn(cx, async move |cx| {
            let row = db.get_agent(item_id, workspace_id)?;
            let mode = mode_from_name(&row.mode);
            let mut origin = SessionOrigin::new(
                intent_from_stored(row.session_id.as_deref()),
                row.session_title.as_deref(),
            );
            origin.hosted = row.hosted.as_deref().and_then(HostedTab::from_stored);
            origin.keeps_prompts = row.keeps_prompts;

            cx.update(|window, cx| {
                Ok(cx.new(|cx| {
                    // No width to restore: a workspace comes back with its own
                    // serialized pane flexes, and forcing a remembered width on
                    // top of them would fight the layout the user actually left.
                    let mut view = Self::new(
                        AgentId::new(row.agent),
                        mode,
                        project,
                        workspace,
                        origin,
                        // A one-off is deliberately not written down, so a tab
                        // that comes back after a restart comes back asking
                        // whatever its checkout asks. Restoring "skip once" from
                        // a row would make a choice for one launch outlive it.
                        PermissionPrompts::AsConfigured,
                        window,
                        cx,
                    );
                    // Set directly rather than through `restore_custom_name`,
                    // which notifies: nothing is watching a view that is still
                    // being constructed.
                    // The row speaks for this tab. A name it holds that the
                    // session record lacks was given before that record
                    // existed, and is copied across so it survives the tab.
                    if let Some(name) = row.name {
                        view.custom_name = Some(SharedString::from(name));
                        view.remember_session_name(cx);
                    }
                    view
                }))
            })?
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: workspace::ItemId,
        _closing: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<anyhow::Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let row = persistence::AgentViewRow {
            agent: self.agent.to_string(),
            mode: mode_name(self.mode).to_string(),
            name: self.custom_name.as_ref().map(|name| name.to_string()),
            session_id: match &self.origin.intent {
                SessionIntent::Untracked | SessionIntent::Fork(_) => None,
                SessionIntent::Tracked(id) => Some(id.to_string()),
            },
            session_title: self.origin.title.as_ref().map(|title| title.to_string()),
            // Not looked for yet, it is still what the tab is about.
            hosted: self
                .hosted
                .as_ref()
                .or(self.origin.hosted.as_ref())
                .and_then(HostedTab::to_stored),
            keeps_prompts: self.origin.keeps_prompts,
        };

        let db = persistence::AgentViewDb::global(cx);
        Some(cx.background_spawn(async move { db.save_agent(item_id, workspace_id, row).await }))
    }

    /// `UpdateTab` is the one event worth a write, and it is worth one.
    ///
    /// The previous life of this impl answered `false` here, which is exactly why
    /// a session's name never survived a restart: nothing but the workspace-wide
    /// pass ever wrote the row, and a rename does not trigger that pass. A rename
    /// arrives as `UpdateTab`, and it belongs in the row.
    ///
    /// `Activity` and `Turn` do not. Nothing either reports appears in the row, and an agent
    /// pauses to read a file or wait on a model several times inside one answer
    /// — so answering `true` here would put a database write behind every one of
    /// those, for a row that comes back byte for byte the same.
    fn should_serialize(&self, event: &Self::Event) -> bool {
        matches!(event, AgentViewEvent::UpdateTab | AgentViewEvent::Close)
    }
}

impl Render for AgentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window = Some(window.window_handle());
        // Built before the theme is borrowed: this needs `cx` mutably, and that
        // borrow lives to the end of the element tree below.
        let body = match &self.state {
            State::Terminal(terminal) => {
                let bars: Vec<AnyElement> = self
                    .failed_exit
                    .map(|code| {
                        self.render_failed_exit(code, terminal, cx)
                            .into_any_element()
                    })
                    .into_iter()
                    .chain(
                        self.limit
                            .as_ref()
                            .map(|limit| self.render_limit(limit, cx).into_any_element()),
                    )
                    .chain(
                        crate::orchestration::question_bar(cx.entity_id(), cx)
                            .map(IntoElement::into_any_element),
                    )
                    .collect();
                if bars.is_empty() {
                    terminal.clone().into_any_element()
                } else {
                    v_flex()
                        .size_full()
                        .children(bars)
                        .child(div().flex_1().min_h_0().child(terminal.clone()))
                        .into_any_element()
                }
            }
            State::Shell(terminal) => terminal.clone().into_any_element(),
            State::Starting => pane_state(
                Icon::new(IconName::LoadCircle)
                    .size(IconSize::Medium)
                    .color(Color::Muted)
                    // Keyed by the tab: two agent tabs can be starting side by
                    // side, and one id for both is one animation state for both.
                    .with_keyed_rotate_animation(("agent-starting-spinner", cx.entity_id()), 2),
                tr!("Starting {agent}…", agent = self.display_name),
                Color::Muted,
            )
            .into_any_element(),
            State::Hibernated => pane_state(
                Icon::new(IconName::Clock)
                    .size(IconSize::Medium)
                    .color(Color::Muted),
                tr!("{agent} is asleep", agent = self.display_name),
                Color::Muted,
            )
            .child(
                Label::new(t(
                    "It was idle, so its process was ended. The conversation is kept.",
                ))
                .color(Color::Muted),
            )
            .child(
                Button::new("wake-agent", t("Wake"))
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, window, cx| this.wake(window, cx))),
            )
            .into_any_element(),
            State::MissingBinary(missing) => {
                // "Check Again" looks for the CLI in the background; the screen
                // stays until that answers.
                let checking = self
                    ._startup
                    .as_ref()
                    .is_some_and(|startup| !startup.is_ready());
                crate::missing_binary::render(
                    &cx.entity(),
                    &self.display_name,
                    missing,
                    checking,
                    cx,
                )
            }
            State::SessionGone => pane_state(
                Icon::new(IconName::HistoryRerun)
                    .size(IconSize::Medium)
                    .color(Color::Muted),
                tr!(
                    "This {agent} session is not available on this machine.",
                    agent = self.display_name
                ),
                Color::Muted,
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("start-a-new-session", t("Start a New Session"))
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                // Drops the id rather than keeping it: the
                                // session it named is gone and this agent
                                // cannot recreate it, so holding the id would
                                // only put the tab back here on the next
                                // restart.
                                // The whole origin, not just the id: the name
                                // belonged to the session that is gone, and a
                                // fresh conversation must not wear it.
                                this.start_new_session(window, cx);
                            })),
                    )
                    .child(
                        Button::new("close-this-tab", t("Close Tab"))
                            .style(ButtonStyle::Subtle)
                            // Dispatched rather than reaching for the pane:
                            // which pane holds this tab is the workspace's
                            // business, and this action already resolves it
                            // through the focused item.
                            .on_click(cx.listener(|_, _, window, cx| {
                                window.dispatch_action(
                                    Box::new(workspace::CloseActiveItem {
                                        save_intent: None,
                                        close_pinned: true,
                                    }),
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element(),
            State::Failed(error) => pane_state(
                Icon::new(IconName::Warning)
                    .size(IconSize::Medium)
                    .color(Color::Muted),
                tr!("Could not start {agent}", agent = self.display_name),
                Color::Muted,
            )
            .child(Label::new(error.shown().to_string()).color(Color::Muted))
            .child(
                Button::new("try-again", t("Try Again"))
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, window, cx| this.restart(window, cx))),
            )
            .into_any_element(),
        };
        let colors = cx.theme().colors();

        // No border and no gutter here: the dock draws its own edge against the
        // editor and its own resize handle, which is exactly the seam this view
        // spent two attempts failing to build for itself from the inside.
        v_flex()
            .id("agent-view")
            .debug_selector(|| "agent-view".into())
            .size_full()
            .bg(colors.editor_background)
            .track_focus(&self.focus_handle)
            // Here, not only on the tab: both the context-menu entry and the
            // double-click dispatch through the *item's* focus handle, which
            // resolves against this element. The copy on `tab_content` is in
            // that path only while the tab is unselected — never the tab someone
            // clicks to rename it — so rename silently did nothing.
            .on_action(cx.listener(|this: &mut Self, _: &RenameAgent, window, cx| {
                this.start_renaming(window, cx);
            }))
            .on_action(
                cx.listener(|this: &mut Self, _: &ShowSubagentTranscripts, window, cx| {
                    this.show_subagent_transcripts(window, cx);
                }),
            )
            .on_action(cx.listener(
                |this: &mut Self, _: &RestartAgentWithoutPrompts, window, cx| {
                    this.restart_without_prompts(window, cx);
                },
            ))
            // `flex_1` with a floor of zero, in a column so it grows along the axis
            // meant: the body's children size themselves against a definite height,
            // and `size_full` here would run them straight through the view.
            .child(v_flex().flex_1().min_h_0().child(body))
    }
}

/// The frame every full-pane state of an agent tab shares: centred, an icon, and
/// a title. What goes under the title — a sentence, the buttons that answer it —
/// is the caller's, so the states differ in content and in nothing else.
///
/// `title_color` is the caller's: a missing binary is the one state with
/// something to act on, so its title is full strength while the others stay
/// muted, and the layout is not the place to decide that.
pub(crate) fn pane_state(
    icon: impl IntoElement,
    title: impl Into<SharedString>,
    title_color: Color,
) -> Div {
    v_flex()
        .debug_selector(|| "agent-pane-state".into())
        .size_full()
        .items_center()
        .justify_center()
        .p_8()
        .gap_3()
        .child(icon)
        .child(
            Headline::new(title)
                .size(HeadlineSize::Small)
                .color(title_color),
        )
}

/// `prompt` as it goes into an agent's terminal: one line when the TUI has
/// not turned bracketed paste on, since it would take every newline as Enter.
///
/// Control characters go either way. The prompt can carry text from outside
/// the user's hands (a session's history), and an escape sequence, Ctrl-C or
/// Ctrl-D in it would drive the CLI instead of being read by it; an escape
/// could also close the bracketed paste early.
fn prompt_as_pasted(prompt: &str, bracketed: bool) -> String {
    if bracketed {
        prompt
            .chars()
            .filter(|character| *character == '\n' || *character == '\t' || !character.is_control())
            .collect()
    } else {
        prompt
            .split_whitespace()
            .map(|word| {
                word.chars()
                    .filter(|character| !character.is_control())
                    .collect::<String>()
            })
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[cfg(test)]
mod status_line_tests;

#[cfg(test)]
mod sleep_tests;

#[cfg(test)]
mod tests {

    use agent_sessions::AgentCommand;
    use project::agent_bypass::BypassCheck;
    use std::path::PathBuf;

    /// What counts as answering.
    ///
    /// The rule decides two things at once: whether a tab's mark spins, and —
    /// through `is_answering` — whether `keep_awake` holds the display lit. Both
    /// of the ways to get it wrong are states a test cannot stage with a real
    /// process, which is why the rule is a free function.
    mod answering {
        use super::super::answering_now;

        #[test]
        fn output_arriving_counts() {
            assert!(answering_now(true, true, false));
        }

        /// A CLI waiting on a subagent repaints a spinner once or twice a
        /// second, under the threshold `is_responding` needs. Without this term
        /// the mark goes dark, and the display sleeps, for the minutes a
        /// subagent takes.
        #[test]
        fn a_quiet_parent_with_a_running_subagent_counts() {
            assert!(
                answering_now(true, false, true),
                "work delegated to a subagent is still the session working"
            );
        }

        /// Both at once: the parent is replying while a subagent it spawned is
        /// still going. Harmless today because `responding` alone would carry
        /// it, which is exactly why it is worth pinning — the day the terms are
        /// reordered, this is the row that says so.
        #[test]
        fn a_parent_answering_alongside_its_subagent_counts() {
            assert!(answering_now(true, true, true));
        }

        #[test]
        fn a_quiet_parent_with_nothing_delegated_does_not() {
            assert!(
                !answering_now(true, false, false),
                "a CLI waiting at its prompt must let the mark settle and the display sleep"
            );
        }

        /// The trap the `working` gate exists for. A running subagent is one
        /// spawned with no result reported; kill the CLI mid-flight and that
        /// record never completes. Ungated it would read as answering forever.
        #[test]
        fn a_subagent_stranded_by_a_dead_cli_does_not() {
            assert!(
                !answering_now(false, false, true),
                "a subagent record left behind by a killed CLI must not keep the session lit"
            );
        }

        #[test]
        fn a_dead_cli_never_counts() {
            assert!(!answering_now(false, true, false));
            assert!(!answering_now(false, false, false));
        }
    }

    fn session(args: &[&str], cwd: &str) -> AgentCommand {
        AgentCommand {
            program: "claude".into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: PathBuf::from(cwd),
        }
    }

    /// A tab built without touching a process, per `test_new`'s own doc: a view
    /// that resolves a real binary passes or fails depending on whether the
    /// developer happens to have `claude` installed.
    async fn bypass_view(
        cx: &mut TestAppContext,
    ) -> (Entity<AgentView>, &mut gpui::VisualTestContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = workspace.update_in(cx, |workspace, _window, cx| {
            let handle = workspace.weak_handle();
            cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    SessionOrigin::default(),
                    cx,
                )
            })
        });
        (view, cx)
    }

    /// Every full-pane state of a tab is drawn in the one shared frame, so the
    /// states differ in what they say and in nothing else.
    ///
    /// Drawn for real, in a pane: three of the four build their icon or their
    /// buttons from the view's own handle, and only a frame can show that a
    /// state still renders after that is rearranged.
    #[gpui::test]
    async fn every_full_pane_state_draws_in_the_shared_frame(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let agent = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let handle = workspace.weak_handle();
            let view = cx.new(|cx| {
                AgentView::test_new(
                    agent.clone(),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    SessionOrigin::default(),
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });

        let states = [
            ("starting", State::Starting),
            ("session gone", State::SessionGone),
            (
                "failed",
                State::Failed("the process could not be started".into()),
            ),
            (
                "missing binary",
                State::MissingBinary(AgentBinaryMissing {
                    agent: agent.clone(),
                    binary: "claude",
                    install_command: "curl -fsSL https://claude.ai/install.sh | bash",
                    docs_url: "https://docs.claude.com",
                }),
            ),
        ];
        for (name, state) in states {
            view.update(cx, |view, cx| {
                view.state = state;
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();

            assert!(
                cx.debug_bounds("agent-pane-state").is_some(),
                "the {name} state must be drawn in the shared pane frame"
            );
        }
    }

    /// The safe default, and the half a constant cannot satisfy.
    ///
    /// The positive half is driven by the field rather than by a real spawn:
    /// reaching the spawn needs the agent's CLI on `PATH`, which is what
    /// `test_new` exists to avoid (see its doc). What the spawn side is held by
    /// instead is `a_checkout_with_bypass_launches_with_the_mapped_flag` plus
    /// the single assignment site in `start`.
    #[gpui::test]
    async fn a_tab_is_unmarked_until_its_agent_was_actually_started_that_way(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = bypass_view(cx).await;
        view.read_with(cx, |view, _| {
            assert!(
                !view.runs_without_prompts(),
                "a tab nobody bypassed must not claim it was"
            );
        });
        view.update(cx, |view, _| view.bypassed = true);
        view.read_with(cx, |view, _| assert!(view.runs_without_prompts()));
    }

    async fn tab_with_origin(
        origin: SessionOrigin,
        cx: &mut TestAppContext,
    ) -> (Entity<AgentView>, &mut gpui::VisualTestContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = workspace.update_in(cx, |workspace, _window, cx| {
            let handle = workspace.weak_handle();
            cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    origin,
                    cx,
                )
            })
        });
        (view, cx)
    }

    fn offers_restart_without_prompts_in_menu(
        view: &Entity<AgentView>,
        cx: &mut gpui::VisualTestContext,
    ) -> bool {
        use workspace::item::Item as _;
        view.update_in(cx, |view, window, cx| {
            view.tab_extra_context_menu_actions(window, cx)
                .iter()
                .any(|(label, _)| label.as_ref() == translate(RESTART_WITHOUT_PROMPTS_LABEL))
        })
    }

    /// A running session can be switched to no prompts, and the switch resumes
    /// the same conversation: the request is recorded on the tab, so the start
    /// that follows passes the bypass flag alongside the session it resumes.
    #[gpui::test]
    async fn a_tracked_session_can_be_restarted_without_prompts(cx: &mut TestAppContext) {
        let origin = SessionOrigin::new(SessionIntent::Tracked("0b1c".into()), None);
        let (view, cx) = tab_with_origin(origin, cx).await;

        assert!(offers_restart_without_prompts_in_menu(&view, cx));
        let requested = view.update(cx, |view, cx| view.request_skipping_prompts(cx));
        assert!(requested);
        view.read_with(cx, |view, _| {
            assert_eq!(view.requested_prompts, PermissionPrompts::SkipOnce);
            assert_eq!(view.session_id(), Some("0b1c"), "the same session resumes");
        });
    }

    /// An untracked tab has no id to resume, so a restart would throw away the
    /// conversation on screen. Not offered, and refused if asked anyway.
    #[gpui::test]
    async fn an_untracked_session_is_not_restarted_without_prompts(cx: &mut TestAppContext) {
        let (view, cx) = tab_with_origin(SessionOrigin::default(), cx).await;

        assert!(!offers_restart_without_prompts_in_menu(&view, cx));
        let requested = view.update(cx, |view, cx| view.request_skipping_prompts(cx));
        assert!(!requested);
        view.read_with(cx, |view, _| {
            assert_eq!(view.requested_prompts, PermissionPrompts::AsConfigured);
        });
    }

    /// A tab already running without prompts has nothing to switch to.
    #[gpui::test]
    async fn a_session_already_without_prompts_is_not_offered_the_switch(cx: &mut TestAppContext) {
        let origin = SessionOrigin::new(SessionIntent::Tracked("0b1c".into()), None);
        let (view, cx) = tab_with_origin(origin, cx).await;
        view.update(cx, |view, _| view.bypassed = true);

        assert!(!offers_restart_without_prompts_in_menu(&view, cx));
    }

    /// Only agents this editor knows a bypass flag for are offered the switch;
    /// for any other the one outcome would be `resolve_bypass`'s refusal.
    #[test]
    fn a_worktree_inside_the_main_checkout_is_a_checkout_of_its_own() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let inner = root.path().join("worktrees").join("fix");
        std::fs::create_dir_all(inner.join("src")).expect("a directory");
        std::fs::create_dir(root.path().join(".git")).expect("a directory");
        std::fs::write(inner.join(".git"), "gitdir: elsewhere").expect("a file");
        assert_eq!(checkout_around(&inner.join("src")), Some(inner.as_path()));
        assert_eq!(
            checkout_around(&root.path().join("worktrees")),
            Some(root.path())
        );
    }

    #[test]
    fn only_an_agent_with_a_bypass_flag_can_skip_prompts() {
        assert!(agent_can_skip_prompts(project::CLAUDE_CODE_AGENT_ID));
        assert!(!agent_can_skip_prompts("some-agent-nobody-mapped"));
    }

    /// **Holds the condition, not the render site.** `tab_content` is never
    /// built here, so deleting the `.children(..)` block that draws the mark
    /// leaves this green. What it does hold is the rule the mark draws from,
    /// which is where the interesting mistake is.
    ///
    /// The reason this is a field and not a lookup.
    ///
    /// Switching the checkout's toggle off does not reach into a process that is
    /// already running, so it must not reach into the mark either. An argv
    /// cannot be edited after the fact.
    #[gpui::test]
    async fn turning_the_toggle_off_does_not_unmark_a_running_session(cx: &mut TestAppContext) {
        let (view, cx) = bypass_view(cx).await;
        view.update(cx, |view, _| view.bypassed = true);

        let checkout = std::path::Path::new("/repos/zode/wt");
        let anchor = std::path::Path::new("/repos/zode");
        let store = cx.update(|_, cx| crate::PermissionBypassStore::global(cx));
        // Enabled first. Without this the `set(.., false)` below removes nothing
        // and the store never reaches the state this test is named for -- it
        // would still go red against a render-time lookup, but by accident.
        let host = crate::BypassHost::Local;
        store.update(cx, |store, cx| store.set(&host, checkout, anchor, true, cx));
        store.update(cx, |store, cx| {
            store.set(&host, checkout, anchor, false, cx)
        });

        view.read_with(cx, |view, _| {
            assert!(
                view.runs_without_prompts(),
                "the mark describes the argv this session was spawned with, not \
                 what the checkout's setting says a minute later"
            );
        });
    }

    /// Greyed out at tab size, Claude's spark reads as a blurred asterisk; in
    /// its own orange it is the mark the rail draws.
    #[gpui::test]
    async fn the_tab_draws_the_agent_mark_in_the_vendors_colour(cx: &mut TestAppContext) {
        use workspace::item::Item as _;

        let (view, cx) = bypass_view(cx).await;

        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).tab_icon_color(cx),
                Some(Color::Custom(agent_color(project::CLAUDE_CODE_AGENT_ID))),
            );
            assert!(
                view.read(cx).tab_icon_size(cx) == Some(AGENT_TAB_MARK_SIZE),
                "the glyph and the typing mark share one slot, so one size"
            );
            assert!(
                AGENT_TAB_MARK_SIZE != IconSize::XSmall,
                "at the twelve pixels other tab icons get, Claude's rays blur together"
            );
        });
    }

    /// One slot, not two: the glyph that says which agent steps aside for the
    /// mark that says it is working, rather than sitting next to it.
    ///
    /// Both marks are drawn from this one flag, so both are held here. The
    /// flag rather than [`AgentView::is_responding`] for the reason its own doc
    /// gives — making that true needs a real pty, which `test_new` exists to
    /// avoid.
    #[gpui::test]
    async fn an_answering_tab_swaps_its_glyph_rather_than_adding_one(cx: &mut TestAppContext) {
        use workspace::item::Item as _;

        let (view, cx) = bypass_view(cx).await;

        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(
                view.tab_icon(window, cx).is_some(),
                "a tab whose agent is waiting shows the agent it is waiting for"
            );
            assert!(!view.is_busy(cx));
        });

        view.update(cx, |view, _| view.responding = true);

        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(
                view.tab_icon(window, cx).is_none(),
                "the typing mark takes this slot, and two agent marks on one tab reads as two agents"
            );
            assert!(view.is_busy(cx));
        });
    }

    /// A responding tab draws its agent's typing mark in the slot the glyph
    /// gave up, one animation per tab, the same square the glyph occupies.
    #[gpui::test]
    async fn an_answering_tab_types_in_its_glyph_slot(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let agent = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
        let views = workspace.update_in(cx, |workspace, window, cx| {
            let handle = workspace.weak_handle();
            [0, 1].map(|_| {
                let view = cx.new(|cx| {
                    AgentView::test_new(
                        agent.clone(),
                        AgentViewMode::Terminal,
                        project.clone(),
                        handle.clone(),
                        SessionOrigin::default(),
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
                view
            })
        });

        // `debug_bounds` wants `'static`; a leaked string per call is fine in a test.
        let selector = |view: &Entity<AgentView>| -> &'static str {
            Box::leak(
                format!(
                    "agent-typing-mark:{}",
                    ElementId::from(("agent-tab-typing", view.entity_id()))
                )
                .into_boxed_str(),
            )
        };
        let redraw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };

        for view in &views {
            view.update(cx, |view, cx| {
                view.responding = true;
                cx.notify();
            });
        }
        redraw(cx);
        assert_ne!(selector(&views[0]), selector(&views[1]));
        let side = cx.update(|window, _| IconSize::Small.rems().to_pixels(window.rem_size()));
        for view in &views {
            let bounds = cx
                .debug_bounds(selector(view))
                .expect("a responding tab draws its typing mark");
            // Layout snaps to device pixels, so the box can land a fraction off.
            let snap = gpui::px(0.5);
            assert!(
                (bounds.size.width - side).abs() <= snap
                    && (bounds.size.height - side).abs() <= snap,
                "{:?} is not the glyph's {side:?} square",
                bounds.size
            );
        }

        views[0].update(cx, |view, cx| {
            view.responding = false;
            cx.notify();
        });
        redraw(cx);
        assert!(cx.debug_bounds(selector(&views[0])).is_none());
        assert!(cx.debug_bounds(selector(&views[1])).is_some());
    }

    /// An agent pausing to read a file is not news the workspace has to write
    /// to disk, and it happens several times inside a single answer.
    ///
    /// Both halves, because the risk lives in the pair: this impl answered
    /// `true` unconditionally before the activity event existed, and leaving it
    /// that way is the cheap way to add one.
    #[gpui::test]
    async fn an_agent_drawing_breath_is_not_worth_writing_down(cx: &mut TestAppContext) {
        use workspace::item::SerializableItem as _;

        let (view, cx) = bypass_view(cx).await;

        view.read_with(cx, |view, _| {
            assert!(
                !view.should_serialize(&AgentViewEvent::Activity),
                "nothing an activity tick reports appears in the persisted row"
            );
            assert!(
                view.should_serialize(&AgentViewEvent::UpdateTab),
                "and the rename it shares a pane event with still does"
            );
        });
    }

    /// Positive, not "everything but `Activity`": a turn ends once per answer,
    /// and a variant added later must not silently become a database write.
    /// `Close` is pinned too, since the rewrite had to keep what it answered.
    #[gpui::test]
    async fn only_a_rename_or_a_close_is_worth_writing_down(cx: &mut TestAppContext) {
        use workspace::item::SerializableItem as _;

        let (view, cx) = bypass_view(cx).await;

        view.read_with(cx, |view, _| {
            for event in [
                TurnEvent::Started,
                TurnEvent::Ended,
                TurnEvent::Interrupted,
                TurnEvent::ApprovalNeeded,
                TurnEvent::ApprovalCleared,
            ] {
                assert!(!view.should_serialize(&AgentViewEvent::Turn(event)));
            }
            assert!(view.should_serialize(&AgentViewEvent::UpdateTab));
            assert!(view.should_serialize(&AgentViewEvent::Close));
            assert!(!view.should_serialize(&AgentViewEvent::Activity));
        });
    }

    /// Transcript turns need both a store that records them and a session id
    /// the tab owns; either missing leaves the tab on the pty heuristic.
    #[gpui::test]
    async fn only_a_tracked_claude_tab_reports_turns(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let build = |agent: &str, intent: SessionIntent, cx: &mut gpui::VisualTestContext| {
            let agent = AgentId::new(agent.to_string());
            let project = project.clone();
            workspace.update_in(cx, |workspace, _window, cx| {
                let handle = workspace.weak_handle();
                cx.new(|cx| {
                    AgentView::test_new(
                        agent,
                        AgentViewMode::Terminal,
                        project,
                        handle,
                        SessionOrigin::new(intent, None),
                        cx,
                    )
                })
            })
        };
        let tracked = || SessionIntent::Tracked("session-one".into());

        let claude_untracked = build(project::CLAUDE_CODE_AGENT_ID, SessionIntent::Untracked, cx);
        let codex_tracked = build(project::CODEX_AGENT_ID, tracked(), cx);
        let claude_tracked = build(project::CLAUDE_CODE_AGENT_ID, tracked(), cx);

        claude_untracked.read_with(cx, |view, _| assert!(!view.reports_turns()));
        codex_tracked.read_with(cx, |view, _| assert!(!view.reports_turns()));
        claude_tracked.read_with(cx, |view, _| assert!(view.reports_turns()));
    }

    /// A restart or a change of origin starts from a clean slate: an announced
    /// wait is withdrawn, since nothing is left to clear it, and the turn the
    /// old terminal was in does not carry over to the new one.
    #[gpui::test]
    async fn replacing_the_terminal_withdraws_a_wait_and_forgets_the_turn(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = workspace.update_in(cx, |workspace, _window, cx| {
            let handle = workspace.weak_handle();
            cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    SessionOrigin::new(SessionIntent::Tracked("session-one".into()), None),
                    cx,
                )
            })
        });
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _subscription = cx.update(|_, cx| {
            let seen = seen.clone();
            cx.subscribe(&view, move |_, event: &AgentViewEvent, _| {
                if let AgentViewEvent::Turn(turn) = event {
                    seen.borrow_mut().push(*turn);
                }
            })
        });
        view.update(cx, |view, _| {
            view.turns.apply(TurnPass {
                marks: &[
                    agent_sessions::TurnMark::Prompt,
                    agent_sessions::TurnMark::ToolCall("toolu_one".into()),
                ],
                finished: &[],
                live: true,
                background_quiet_for: None,
            });
            view.turns.set_awaiting_approval(true);
            view.ticks_since_screen_read = 3;
        });

        view.update(cx, |view, cx| view.end_previous_mode(cx));

        assert_eq!(*seen.borrow(), [TurnEvent::ApprovalCleared]);
        view.read_with(cx, |view, _| {
            assert!(!view.turns.awaiting_approval());
            assert!(!view.turns.tool_pending());
            assert_eq!(view.ticks_since_screen_read, 0);
        });
    }

    /// "Check Again" has to look with a shell environment loaded afresh, or a
    /// CLI whose folder a fresh profile puts on `PATH` stays "not installed"
    /// until a restart. A plain restart keeps the environment other consumers
    /// share.
    #[gpui::test]
    async fn check_again_reloads_the_shell_environment_and_a_restart_does_not(
        cx: &mut TestAppContext,
    ) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = workspace.update_in(cx, |workspace, _window, cx| {
            let handle = workspace.weak_handle();
            cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    SessionOrigin::default(),
                    cx,
                )
            })
        });
        let environment = project.read_with(cx, |project, _| project.environment().clone());
        let cached = |cx: &mut gpui::VisualTestContext| {
            environment.read_with(cx, |environment, cx| {
                environment.default_environment_is_cached_for_test(cx)
            })
        };
        environment.update(cx, |environment, cx| {
            environment.cache_default_environment_for_test(cx)
        });

        view.update_in(cx, |view, window, cx| view.restart(window, cx));
        cx.run_until_parked();
        assert!(cached(cx), "a restart keeps the shared environment");

        view.update_in(cx, |view, window, cx| view.check_again(window, cx));
        cx.run_until_parked();
        assert!(!cached(cx), "Check Again loads it afresh");
    }

    /// A restart re-runs the launch, so a fork tab branches off its source
    /// again rather than coming back as a blank untracked tab. The branch the CLI
    /// minted the first time was never recorded, so the source is the only
    /// thing there is to start from -- this pins that as the choice it is.
    #[gpui::test]
    async fn restarting_a_fork_tab_forks_from_its_source_again(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let source = "ffffffff-ffff-ffff-ffff-ffffffffffff";
        let view = workspace.update_in(cx, |workspace, _window, cx| {
            let handle = workspace.weak_handle();
            cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    SessionOrigin::new(SessionIntent::Fork(source.into()), Some("a name")),
                    cx,
                )
            })
        });

        view.update_in(cx, |view, window, cx| view.restart(window, cx));

        view.read_with(cx, |view, _| {
            assert_eq!(view.origin.intent, SessionIntent::Fork(source.into()));
            assert_eq!(view.session_id(), None, "a fork still owns no session");
            let provider = agent_sessions::provider_for(AgentKind::Claude);
            let SessionStart::Command(command) = start_for_intent(
                provider.as_ref(),
                &view.origin.intent,
                None,
                Some(summary(AgentKind::Claude, source)),
            ) else {
                panic!("the intent a restart starts from must still be a fork");
            };
            assert_eq!(command.args, ["--resume", source, "--fork-session"]);
        });
    }

    /// The precedence the cwd hoist could have inverted: a resumed session's own
    /// directory wins over the window's worktree, and a fresh session falls back
    /// to it. Held here because the rule moved out of `agent_task` and would
    /// otherwise be tested by nothing.
    #[test]
    fn a_resumed_session_runs_where_it_ran_before() {
        let resumed = session(&[], "/elsewhere");
        assert_eq!(
            launch_cwd(Some(&resumed), Some(PathBuf::from("/here"))),
            Some(PathBuf::from("/elsewhere"))
        );
        assert_eq!(
            launch_cwd(None, Some(PathBuf::from("/here"))),
            Some(PathBuf::from("/here")),
            "a fresh session falls back to the window's own worktree"
        );
    }

    /// A session last running without prompts comes back without them, through
    /// the verified one-off path; a request made by name is never overridden.
    #[test]
    fn a_session_left_bypassing_resumes_bypassing() {
        assert_eq!(
            prompts_after_previous_mode(PermissionPrompts::AsConfigured, Some("bypassPermissions")),
            PermissionPrompts::SkipOnce
        );
        assert_eq!(
            prompts_after_previous_mode(PermissionPrompts::AsConfigured, Some("auto")),
            PermissionPrompts::AsConfigured
        );
        assert_eq!(
            prompts_after_previous_mode(PermissionPrompts::AsConfigured, None),
            PermissionPrompts::AsConfigured
        );
        assert_eq!(
            prompts_after_previous_mode(PermissionPrompts::SkipOnce, Some("plan")),
            PermissionPrompts::SkipOnce
        );
    }

    fn stored(mode: &str, transcript_len: u64, fell_back: bool) -> persistence::StoredMode {
        persistence::StoredMode {
            mode: mode.to_string(),
            transcript_len,
            fell_back,
        }
    }

    fn mode_line(mode: &str, line_start: u64) -> agent_sessions::PermissionModeLine {
        agent_sessions::PermissionModeLine {
            mode: mode.to_string(),
            line_start,
        }
    }

    /// A transcript whose last mode line starts at `line_start`, with nothing
    /// picked since a fallback, and longer than any offset on record.
    fn line_at(mode: &str, line_start: u64) -> PermissionModeScan {
        PermissionModeScan {
            last: Some(mode_line(mode, line_start)),
            chosen_since: None,
            transcript_len: 10_000,
        }
    }

    /// The record this editor keeps beats what the transcript held when it was
    /// written, and a fallback launch's default after it.
    #[test]
    fn the_mode_written_down_comes_before_older_or_fallen_back_transcript_lines() {
        assert_eq!(
            previous_mode(
                Some(&stored("bypassPermissions", 500, false)),
                Some(line_at("auto", 100))
            )
            .as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            previous_mode(
                Some(&stored("bypassPermissions", 500, true)),
                Some(line_at("default", 900))
            )
            .as_deref(),
            Some("bypassPermissions"),
            "the default a fallback launch ran in is not the user's"
        );
        assert_eq!(
            previous_mode(Some(&stored("plan", 500, false)), None).as_deref(),
            Some("plan")
        );
        assert_eq!(
            previous_mode(None, Some(line_at("plan", 0))).as_deref(),
            Some("plan")
        );
        assert_eq!(previous_mode(None, None), None);
    }

    /// A mode the user switched to after the record was last written -- and
    /// then quit mid-turn, or exited before it was synced -- is the newer one,
    /// and the session must not come back in the bypass it left.
    #[test]
    fn a_transcript_mode_written_after_the_record_wins() {
        for mode in ["plan", "default"] {
            assert_eq!(
                previous_mode(
                    Some(&stored("bypassPermissions", 500, false)),
                    Some(line_at(mode, 500))
                )
                .as_deref(),
                Some(mode)
            );
        }
    }

    /// In a launch that fell back, a mode the user picked afterwards is theirs
    /// and wins over the bypass on record -- and so does a `default` they went
    /// back to after it. Only a `default` with no pick before it is the
    /// fallback's own.
    #[test]
    fn a_mode_picked_after_a_fallback_wins_over_the_bypass() {
        let fallen_back = stored("bypassPermissions", 500, true);
        for mode in ["plan", "acceptEdits", "auto", "manual"] {
            let scan = PermissionModeScan {
                last: Some(mode_line(mode, 900)),
                chosen_since: Some(mode_line(mode, 900)),
                transcript_len: 1000,
            };
            assert_eq!(
                previous_mode(Some(&fallen_back), Some(scan)).as_deref(),
                Some(mode),
                "{mode} picked during the fallback"
            );
        }
        let back_to_default = PermissionModeScan {
            last: Some(mode_line("default", 950)),
            chosen_since: Some(mode_line("plan", 900)),
            transcript_len: 1000,
        };
        assert_eq!(
            previous_mode(Some(&fallen_back), Some(back_to_default)).as_deref(),
            Some("default"),
            "the default the user went back to is the last mode they chose"
        );
        let only_default = PermissionModeScan {
            last: Some(mode_line("default", 900)),
            chosen_since: None,
            transcript_len: 1000,
        };
        assert_eq!(
            previous_mode(Some(&fallen_back), Some(only_default)).as_deref(),
            Some("bypassPermissions")
        );
    }

    /// A transcript shorter than the offset on record was rewritten, so the
    /// offset says nothing about which is newer and the transcript wins -- but
    /// a `default` after a fallback still does not.
    #[test]
    fn a_shrunken_transcript_outranks_the_offset_on_record() {
        let shrunk = |mode: &str| PermissionModeScan {
            last: Some(mode_line(mode, 100)),
            chosen_since: None,
            transcript_len: 300,
        };
        assert_eq!(
            previous_mode(
                Some(&stored("bypassPermissions", 500, false)),
                Some(shrunk("plan"))
            )
            .as_deref(),
            Some("plan")
        );
        assert_eq!(
            previous_mode(
                Some(&stored("bypassPermissions", 500, true)),
                Some(shrunk("plan"))
            )
            .as_deref(),
            Some("plan")
        );
        assert_eq!(
            previous_mode(
                Some(&stored("bypassPermissions", 500, true)),
                Some(shrunk("default"))
            )
            .as_deref(),
            Some("bypassPermissions")
        );
        let no_mode = PermissionModeScan {
            last: None,
            chosen_since: None,
            transcript_len: 300,
        };
        assert_eq!(
            previous_mode(Some(&stored("plan", 500, false)), Some(no_mode)).as_deref(),
            Some("plan")
        );
    }

    /// A launch that falls back writes the bypass down as fallen back, from the
    /// first fallback's offset; one that runs as it set out clears the mark.
    #[test]
    fn a_fallen_back_launch_keeps_the_bypass_on_record() {
        assert_eq!(
            launch_record(Some("bypassPermissions"), false, None, 300),
            Some(stored("bypassPermissions", 300, true))
        );
        assert_eq!(
            launch_record(
                Some("bypassPermissions"),
                false,
                Some(&stored("bypassPermissions", 120, true)),
                300
            ),
            Some(stored("bypassPermissions", 120, true)),
            "the first fallback's default lines are no more the user's"
        );
        assert_eq!(
            launch_record(
                Some("bypassPermissions"),
                false,
                Some(&stored("bypassPermissions", 120, false)),
                300
            ),
            Some(stored("bypassPermissions", 300, true))
        );
        assert_eq!(
            launch_record(
                Some("bypassPermissions"),
                true,
                Some(&stored("bypassPermissions", 120, true)),
                300
            ),
            Some(stored("bypassPermissions", 300, false))
        );
        assert_eq!(
            launch_record(Some("plan"), false, None, 300),
            Some(stored("plan", 300, false))
        );
        assert_eq!(launch_record(None, false, None, 0), None);
    }

    /// Only what the argv carries is written down: a bypass that could not be
    /// restored ran in the default, which is not the mode the session was in.
    #[test]
    fn a_launch_is_written_down_in_the_mode_its_argv_carries() {
        assert_eq!(
            launched_mode(Some("auto"), true).as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            launched_mode(None, true).as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(launched_mode(Some("plan"), false).as_deref(), Some("plan"));
        assert_eq!(launched_mode(Some("bypassPermissions"), false), None);
        // Modes with no flag to restore them run as they were left.
        assert_eq!(
            launched_mode(Some("default"), false).as_deref(),
            Some("default")
        );
        assert_eq!(
            launched_mode(Some("someFutureMode"), false).as_deref(),
            Some("someFutureMode")
        );
        assert_eq!(launched_mode(None, false), None);
    }

    /// Only a bypass that could not be restored is a fallback. A session left in
    /// `default` that comes back in it is not, nor is one the user asked to run
    /// without prompts -- in both, a later change inside the CLI must still be
    /// learned.
    #[test]
    fn only_a_lost_bypass_is_a_fallback() {
        assert!(fell_back(Some("bypassPermissions"), false));
        assert!(!fell_back(Some("bypassPermissions"), true));
        assert!(!fell_back(Some("default"), false));
        assert!(!fell_back(Some("plan"), true), "asked to skip prompts");
        assert!(!fell_back(Some("someFutureMode"), false));
        assert!(!fell_back(None, false));
    }

    #[test]
    fn a_resumed_session_is_started_back_in_its_previous_mode() {
        assert_eq!(
            previous_mode_args(Some("plan"), false),
            ["--permission-mode", "plan"]
        );
        assert!(
            previous_mode_args(Some("plan"), true).is_empty(),
            "a launch carrying the bypass flag must not also name a mode"
        );
        assert!(
            previous_mode_args(Some("bypassPermissions"), false).is_empty(),
            "bypass is only ever passed through the verified flag"
        );
        assert!(
            previous_mode_args(Some("someFutureMode"), false).is_empty(),
            "an unknown mode is left to the CLI's default"
        );
        assert!(previous_mode_args(None, false).is_empty());
    }

    /// A counterweight, and it says so: this is green whether or not the bypass
    /// exists. It earns its place only next to the test below -- together they
    /// are what shows the flag is conditional rather than always added.
    #[test]
    fn a_checkout_without_bypass_launches_with_no_extra_args() {
        let session = session(&["--resume", "abc"], "/repos/a/wt");
        let task = agent_task(
            &AgentId::new("claude-acp"),
            PathBuf::from("/usr/local/bin/claude"),
            Some(&session),
            Vec::new(),
            Some(PathBuf::from("/repos/a/wt")),
            collections::HashMap::default(),
        );
        assert_eq!(task.args, vec!["--resume".to_string(), "abc".to_string()]);
    }

    #[test]
    fn a_checkout_with_bypass_launches_with_the_mapped_flag() {
        let task = agent_task(
            &AgentId::new("claude-acp"),
            PathBuf::from("/usr/local/bin/claude"),
            None,
            vec!["--dangerously-skip-permissions".to_string()],
            Some(PathBuf::from("/repos/a/wt")),
            collections::HashMap::default(),
        );
        assert_eq!(
            task.args,
            vec!["--dangerously-skip-permissions".to_string()]
        );
    }

    /// `goose` alone opens its configuration wizard; the chat is `goose session`,
    /// and a flag comes after the subcommand that takes it.
    #[test]
    fn a_fresh_goose_starts_its_session_subcommand_first() {
        let task = agent_task(
            &AgentId::new(project::GOOSE_AGENT_ID),
            PathBuf::from("/usr/local/bin/goose"),
            None,
            vec!["--debug".to_string()],
            Some(PathBuf::from("/repos/a/wt")),
            collections::HashMap::default(),
        );
        assert_eq!(task.args, ["session", "--debug"]);
    }

    /// The flag is appended, never substituted. A session's own args carry an id
    /// or a resume flag and are positionally meaningful to some CLIs; assigning
    /// instead of extending drops them and resumes nothing.
    #[test]
    fn a_resumed_session_keeps_its_own_args_and_gains_the_flag() {
        let session = session(&["--resume", "abc"], "/repos/a/wt");
        let task = agent_task(
            &AgentId::new("claude-acp"),
            PathBuf::from("/usr/local/bin/claude"),
            Some(&session),
            vec!["--dangerously-skip-permissions".to_string()],
            Some(session.cwd.clone()),
            collections::HashMap::default(),
        );
        assert_eq!(
            task.args,
            vec![
                "--resume".to_string(),
                "abc".to_string(),
                "--dangerously-skip-permissions".to_string(),
            ],
            "session args first, the bypass flag last"
        );
        assert_eq!(
            task.cwd,
            Some(PathBuf::from("/repos/a/wt")),
            "a resumed session runs where it ran before"
        );
    }

    /// The refusal the whole design exists for: a flag the installed CLI no
    /// longer takes must stop the launch, not fall through to one that quietly
    /// goes on asking for permission.
    #[test]
    fn an_absent_flag_refuses_the_launch_and_says_why() {
        let refusal = bypass_outcome(
            "Claude Code",
            "--dangerously-skip-permissions",
            BypassCheck::Absent {
                flag: "--dangerously-skip-permissions",
                binary: PathBuf::from("/usr/local/bin/claude"),
            },
        )
        .expect_err("an absent flag must refuse");

        for expected in [
            "Claude Code",
            "--dangerously-skip-permissions",
            "/usr/local/bin/claude",
        ] {
            assert!(
                refusal.contains(expected),
                "the refusal must name {expected}; got {refusal}"
            );
        }
    }

    /// A probe that could not answer is not permission to launch either, and it
    /// must not read as the flag having been removed -- the two call for
    /// different next moves.
    #[test]
    fn an_unprobeable_flag_refuses_and_reads_differently_from_an_absent_one() {
        let unprobed = bypass_outcome(
            "Codex",
            "--approve-for-me",
            BypassCheck::Unprobed {
                reason: "did not answer within 5s".into(),
            },
        )
        .expect_err("no answer is not a yes");
        assert!(unprobed.contains("did not answer within 5s"));
        assert!(
            !unprobed.contains("no longer takes that flag"),
            "an unanswered probe must not be reported as a removed flag"
        );
    }

    /// The safe value is the one you get by forgetting.
    ///
    /// `PermissionPrompts` is an enum rather than a `bool` for exactly this, and
    /// the property is invisible in the type: flipping which arm carries
    /// `#[default]` compiles, passes every other test here, and turns every
    /// launch that never named a preference into one that skips the prompts.
    #[test]
    fn leaving_the_request_unsaid_keeps_the_prompts() {
        assert_eq!(
            PermissionPrompts::default(),
            PermissionPrompts::AsConfigured,
            "a launch that says nothing must follow the checkout, never skip"
        );
    }

    /// The CLI, the orchestrating agent and stored automation runs read the same
    /// reason as the pane.
    #[test]
    fn a_failed_start_is_told_in_english_outside_the_window() {
        let english = no_mapping_refusal("Some Agent", PermissionPrompts::AsConfigured);
        let _language = i18n::set_language_for_test("vi");
        let refusal = no_mapping_refusal("Some Agent", PermissionPrompts::AsConfigured);
        assert_eq!(refusal.to_string(), english.to_string());
        assert_ne!(refusal.shown(), english.shown());
    }

    /// The one an implementer is most likely to get wrong, because launching
    /// plain looks like the forgiving choice and is the dangerous one.
    #[test]
    fn an_agent_with_no_mapped_flag_refuses_rather_than_launching_plain() {
        let refusal = no_mapping_refusal("Some Agent", PermissionPrompts::AsConfigured);
        assert!(refusal.contains("Some Agent"));
        assert!(
            refusal.contains("Turn that off"),
            "the refusal must say what to do instead; got {refusal}"
        );

        // The one-off has no checkout setting behind it, so telling the reader
        // to turn one off would send them looking for a control that is not the
        // reason they were refused.
        let once = no_mapping_refusal("Some Agent", PermissionPrompts::SkipOnce);
        assert!(
            !once.contains("Turn that off") && once.contains("Start it normally"),
            "a one-off refusal must not point at the checkout setting; got {once}"
        );
    }

    /// A restart must not lose a session's bypass to a probe that only ran
    /// late; a flag the help shows is gone still stops it.
    #[test]
    fn a_restored_bypass_survives_an_unanswered_probe_but_not_a_removed_flag() {
        assert_eq!(
            restored_bypass_outcome(
                "Claude Code",
                "--dangerously-skip-permissions",
                BypassCheck::Unprobed {
                    reason: "did not answer within 5s".into(),
                },
            ),
            Ok(vec!["--dangerously-skip-permissions".to_string()])
        );
        assert_eq!(
            restored_bypass_outcome("Claude Code", "--x", BypassCheck::Present),
            Ok(vec!["--x".to_string()])
        );
        restored_bypass_outcome(
            "Claude Code",
            "--dangerously-skip-permissions",
            BypassCheck::Absent {
                flag: "--dangerously-skip-permissions",
                binary: PathBuf::from("/usr/local/bin/claude"),
            },
        )
        .expect_err("a removed flag must not be passed");
    }

    #[test]
    fn a_verified_flag_is_the_only_thing_that_adds_an_argument() {
        assert_eq!(
            bypass_outcome("Claude Code", "--x", BypassCheck::Present),
            Ok(vec!["--x".to_string()])
        );
    }
    use super::*;

    /// The threshold that separates an agent answering from one sitting idle.
    ///
    /// The defect these close: any single write counted as activity, so the
    /// mark flickered from ready to working while nothing was being asked.
    /// These CLIs repaint their prompt on their own -- a cursor, a hint, a
    /// token count -- at a rate of roughly one or two a second. An agent
    /// producing a response writes far more often; the terminal coalesces on a
    /// 4ms timer, so even a spinner animated while the model thinks clears the
    /// bar. The constant only has to sit between those two rates, and these
    /// name both so that lowering it back toward the idle one fails here.
    mod responding_rate {
        use super::super::{RESPONDING_WRITES, responding_at};

        /// A TUI redrawing its own prompt while waiting for you.
        const IDLE_REPAINTS_PER_SECOND: usize = 2;

        #[test]
        fn an_idle_repaint_is_not_an_answer() {
            assert!(
                !responding_at(IDLE_REPAINTS_PER_SECOND),
                "a prompt redrawing itself must not read as work"
            );
        }

        #[test]
        fn silence_is_not_an_answer() {
            assert!(!responding_at(0));
        }

        /// The terminal's history saturates at sixteen, so a streaming agent
        /// always reports at least that.
        #[test]
        fn a_streaming_answer_reads_as_one() {
            assert!(responding_at(16));
        }

        #[test]
        fn the_threshold_sits_above_the_idle_rate() {
            assert!(
                RESPONDING_WRITES > IDLE_REPAINTS_PER_SECOND,
                "a threshold at or below the idle rate is the original defect"
            );
        }
    }
    use gpui::TestAppContext;
    use project::FakeFs;
    use serde_json::json;
    use settings::SettingsStore;
    use terminal::terminal_settings::{AlternateScroll, CursorShape};
    use util::{path, paths::PathStyle, rel_path::rel_path};
    use workspace::MultiWorkspace;

    /// goose is told to ask by a variable, and a Windows host reached over SSH
    /// is handed none: started there unwatched, it would not ask.
    #[test]
    fn an_agent_told_to_ask_by_a_variable_is_not_started_unwatched_where_none_arrives() {
        use remote::{RemoteConnectionOptions, SshConnectionOptions, WslConnectionOptions};

        let ssh = RemoteConnectionOptions::Ssh(SshConnectionOptions::default());
        let wsl = RemoteConnectionOptions::Wsl(WslConnectionOptions {
            distro_name: "Ubuntu".into(),
            user: None,
        });
        assert!(!hands_over_environment(Some(&ssh), PathStyle::Windows));
        assert!(hands_over_environment(Some(&ssh), PathStyle::Posix));
        assert!(hands_over_environment(Some(&wsl), PathStyle::Posix));
        assert!(hands_over_environment(None, PathStyle::Windows));
        assert!(hands_over_environment(None, PathStyle::Posix));

        let agent = |id: &str| AgentId::new(id.to_string());
        let goose = agent(project::GOOSE_AGENT_ID);
        assert_eq!(ask_first_on(&goose, false), None);
        assert_eq!(
            ask_first_on(&goose, true).map(|ask_first| ask_first.env),
            Some(&[("GOOSE_MODE", "approve")][..])
        );
        // Arguments reach every host.
        for id in [
            project::CLAUDE_CODE_AGENT_ID,
            project::CODEX_AGENT_ID,
            project::GEMINI_AGENT_ID,
            project::QWEN_CODE_AGENT_ID,
        ] {
            assert!(ask_first_on(&agent(id), false).is_some(), "{id}");
        }
        assert_eq!(ask_first_on(&agent(project::COPILOT_AGENT_ID), true), None);
    }

    /// The rule that decides whether a tab gets a prompt back.
    ///
    /// Pinned exhaustively because every branch is a different reported defect:
    /// lose the signal case and Ctrl+C leaves a dead window again; lose the
    /// failure case and a stack trace is wiped by a shell the moment it appears.
    #[test]
    fn only_an_ending_the_person_chose_leaves_a_prompt() {
        // A bare Ctrl+C. Measured: a child killed by SIGINT yields raw wait
        // status 2, `WIFSIGNALED`, so no code survives to `code()`.
        assert!(user_ended_it(None), "a signal is the plain Ctrl+C case");
        assert!(user_ended_it(Some(0)), "a CLI that caught the interrupt");
        assert!(user_ended_it(Some(130)), "128 + SIGINT, reported as a code");

        assert!(!user_ended_it(Some(1)), "a failure keeps its terminal");
        assert!(!user_ended_it(Some(2)));
        assert!(!user_ended_it(Some(127)), "command not found");
        assert!(
            !user_ended_it(Some(129)),
            "128 + SIGHUP is not an interrupt, and 130 must not be read as a range"
        );
    }

    /// No status at all is not an ending, and must not build a shell.
    ///
    /// This is what a dropped terminal produces -- the channel closes without a
    /// value. Treating it as an exit would put a shell in a tab that is on its
    /// way out.
    #[test]
    fn a_terminal_that_never_reported_leaves_nothing_behind() {
        assert!(!ends_at_a_prompt(None));
    }

    /// An agent that failed keeps its terminal, so its error stays readable.
    ///
    /// The whole reason the tab does not simply always hand back a shell: the
    /// new pty cannot inherit the dead one's screen, so building one over a
    /// stack trace destroys it at the moment it is worth most.
    #[gpui::test]
    #[cfg(unix)]
    async fn a_failed_agent_keeps_its_terminal(cx: &mut TestAppContext) {
        use std::os::unix::process::ExitStatusExt as _;

        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;

        agent_view.update_in(cx, |view, window, cx| {
            // Exit code 1: the raw wait status puts the code in the high byte.
            view.watch_for_exit(Task::ready(Some(ExitStatus::from_raw(1 << 8))), window, cx);
        });
        cx.run_until_parked();

        agent_view.read_with(cx, |view, _| {
            assert!(
                matches!(view.state, State::Terminal(_)),
                "a failed agent must keep the terminal holding its error"
            );
            assert_eq!(view.failed_exit, Some(1), "the tab says how it ended");
        });

        agent_view.update_in(cx, |view, window, cx| view.restart(window, cx));
        agent_view.read_with(cx, |view, _| {
            assert_eq!(view.failed_exit, None, "a restart starts over");
        });
    }

    #[test]
    fn the_failure_notice_names_the_agent_and_its_code() {
        assert_eq!(
            failed_exit_notice("Claude Code", 1),
            "Claude Code exited with code 1. Its output is below."
        );
        assert_eq!(
            failed_exit_notice("Codex", 127),
            "Codex exited with code 127: the command was not found."
        );
    }

    /// A Ctrl+C leaves a working prompt where the agent was.
    ///
    /// The defect this closes: the tab used to stop at a dead terminal with no
    /// prompt and no way to keep working in that folder.
    ///
    /// Let the pty's reader thread wake the scheduler without failing the test.
    ///
    /// The two tests below start a real shell, because a hand-off to a prompt
    /// nobody can type at is not a hand-off -- proving it needs a real process.
    /// A real process brings a reader thread, and that thread wakes the
    /// foreground scheduler from outside the test's own thread, which the
    /// determinism assertion reports as a non-deterministic test.
    ///
    /// It is right about the non-determinism and wrong to fail here: the
    /// cross-thread wakeup is the thing under test, not an accident. This is
    /// the sanctioned way to say so -- the same call the cli tests in
    /// `open_listener` make, for the same reason.
    ///
    /// Only these two tests need it. `a_failed_agent_keeps_its_terminal` exits
    /// non-zero, never reaches a shell, and stays fully deterministic.
    /// `cfg(unix)` to match its only two callers: on Windows the helper would
    /// be dead code, which the lint gate rejects as an error.
    #[cfg(unix)]
    fn tolerate_the_pty_reader(cx: &TestAppContext) {
        cx.executor().allow_parking();
    }

    /// This one builds a real shell, which is the only way to prove the hand-off
    /// produces something usable rather than merely changing a field. The pty it
    /// starts dies with the view, by the ownership chain
    /// `leaving_a_mode_releases_it` asserts.
    #[gpui::test]
    #[cfg(unix)]
    async fn an_interrupted_agent_hands_back_a_shell(cx: &mut TestAppContext) {
        use std::os::unix::process::ExitStatusExt as _;

        tolerate_the_pty_reader(cx);
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;

        agent_view.update_in(cx, |view, window, cx| {
            // Raw wait status 2: killed by SIGINT, which is what Ctrl+C sends.
            view.watch_for_exit(Task::ready(Some(ExitStatus::from_raw(2))), window, cx);
        });
        cx.run_until_parked();

        agent_view.read_with(cx, |view, _| {
            assert!(
                matches!(view.state, State::Shell(_)),
                "Ctrl+C must leave a prompt behind, not a dead terminal"
            );
        });
    }

    /// The shell takes the keyboard the dying terminal was holding.
    ///
    /// Without this the feature looks like it works and is not usable: the
    /// prompt appears, and every keystroke goes to the view being dropped. The
    /// focus has to be handed over with the pty.
    #[gpui::test]
    #[cfg(unix)]
    async fn the_shell_inherits_the_keyboard(cx: &mut TestAppContext) {
        use std::os::unix::process::ExitStatusExt as _;

        tolerate_the_pty_reader(cx);
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;

        agent_view.update_in(cx, |view, window, cx| {
            let handle = view.focus_handle(cx);
            window.focus(&handle, cx);
        });
        cx.run_until_parked();

        agent_view.update_in(cx, |view, window, cx| {
            view.watch_for_exit(Task::ready(Some(ExitStatus::from_raw(2))), window, cx);
        });
        cx.run_until_parked();

        agent_view.update_in(cx, |view, window, cx| {
            assert!(
                matches!(view.state, State::Shell(_)),
                "the shell must have replaced the terminal for this to mean anything"
            );
            assert!(
                view.focus_handle(cx).contains_focused(window, cx),
                "the prompt is unusable if the keyboard stayed with the dead terminal"
            );
        });
    }

    /// In production the tab's focus handle is its terminal's, not the root
    /// one, so the attention watch has to see focus land there.
    #[cfg(unix)]
    #[gpui::test]
    async fn focus_inside_the_terminal_counts_as_looking_at_the_tab(cx: &mut TestAppContext) {
        tolerate_the_pty_reader(cx);
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;
        agent_view.update_in(cx, |view, window, cx| {
            view.origin = SessionOrigin::new(SessionIntent::Tracked("session-one".into()), None);
            view.watch_attention(window, cx);
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        agent_view.update_in(cx, |view, window, cx| {
            let terminal_handle = view.focus_handle(cx);
            assert_ne!(
                terminal_handle, view.focus_handle,
                "this only means something when the tab hands out the terminal's handle"
            );
            window.focus(&terminal_handle, cx);
        });
        cx.run_until_parked();
        assert!(agent_view.read_with(cx, |view, _| view.in_view));

        agent_view.update(cx, |view, cx| {
            view.simulate_turn_events(&[TurnEvent::Ended], cx)
        });
        assert!(
            !agent_view.read_with(cx, |view, _| view.needs_attention()),
            "a turn ending under the terminal the user is typing in is not unread"
        );

        cx.update(|window, _| window.blur());
        cx.run_until_parked();
        assert!(!agent_view.read_with(cx, |view, _| view.in_view));

        agent_view.update(cx, |view, cx| {
            view.simulate_turn_events(&[TurnEvent::Started, TurnEvent::Ended], cx)
        });
        assert!(
            agent_view.read_with(cx, |view, _| view.needs_attention()),
            "a turn ending with focus elsewhere is unread"
        );
    }

    /// A pasted prompt arrives as text: the CLI must not see an escape
    /// sequence, Ctrl-C or Ctrl-D from it, whichever way it takes pastes.
    #[test]
    fn a_pasted_prompt_carries_no_control_characters() {
        let prompt = "fix\x1b[201~ it\x03\r\nnow\x04\tplease\x7f\u{9b}2J";
        assert_eq!(
            super::prompt_as_pasted(prompt, true),
            "fix[201~ it\nnow\tplease2J"
        );
        assert_eq!(
            super::prompt_as_pasted(prompt, false),
            "fix[201~ it now please2J"
        );
        assert_eq!(super::prompt_as_pasted("a\rb", false), "a b");
    }

    /// A hook can only add certainty: when it says Claude is not asking but a
    /// dialog is on screen -- one it fires no hook for -- the screen still
    /// raises it.
    #[gpui::test]
    #[cfg(unix)]
    async fn a_dialog_on_screen_is_seen_though_the_hook_says_nobody_asked(cx: &mut TestAppContext) {
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;
        let (hooks, _) =
            crate::agent_hooks::AgentHooks::create(crate::agent_hooks::HookedAgent::Claude)
                .unwrap();
        std::fs::write(hooks.events_path(), "PostToolUse\n").unwrap();
        let terminal = agent_view.read_with(cx, |view, cx| {
            view.terminal().unwrap().read(cx).terminal().clone()
        });
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(
                b"Do you want to proceed?\n\xe2\x9d\xaf 1. Yes\n  2. No\n",
                cx,
            );
        });
        cx.run_until_parked();
        agent_view.update(cx, |view, cx| {
            view.agent_hooks = Some(hooks);
            view.turns.apply(TurnPass {
                marks: &[
                    agent_sessions::TurnMark::Prompt,
                    agent_sessions::TurnMark::ToolCall("toolu_one".into()),
                ],
                finished: &[],
                live: true,
                background_quiet_for: None,
            });
            for _ in 0..=APPROVAL_READ_TICKS {
                view.check_for_approval(true, cx);
            }
        });
        assert!(agent_view.read_with(cx, |view, _| view.turns.awaiting_approval()));
    }

    /// A prompt goes only to a CLI that is running: a tab whose agent has
    /// exited would hand it to nobody, and the caller keeps what it sends.
    #[gpui::test]
    #[cfg(unix)]
    async fn a_prompt_is_pasted_only_into_a_running_cli(cx: &mut TestAppContext) {
        tolerate_the_pty_reader(cx);
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;

        assert!(!agent_view.update(cx, |view, cx| view.paste_prompt("review", cx)));
        agent_view.update(cx, |view, cx| view.simulate_cli_alive(true, cx));
        assert!(agent_view.update(cx, |view, cx| view.paste_prompt("review", cx)));
    }

    /// An agent tab showing a terminal, with no agent process behind it.
    ///
    /// Display-only: what these tests drive is the exit path, and a real CLI
    /// would be a process the test then has to be trusted to clean up.
    ///
    /// The tab is the window's root rather than an entity beside it. A view that
    /// is never rendered is not in the dispatch tree, so focus placed on it does
    /// not survive the next frame -- which is the whole subject of one of these
    /// tests.
    pub(super) async fn an_agent_showing_a_terminal(
        cx: &mut TestAppContext,
    ) -> (Entity<AgentView>, &mut gpui::VisualTestContext) {
        init_test(cx);
        cx.update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/test"), json!({})).await;
        let project = Project::test(fs, [path!("/test").as_ref()], cx).await;

        let (multi_workspace, host_cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(host_cx, |multi, _| multi.workspace().clone());

        // Built empty and filled below: the terminal needs a window, and this is
        // the call that makes one.
        let (agent_view, cx) = cx.add_window_view(|_window, cx| AgentView {
            origin: SessionOrigin::default(),
            agent: AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
            display_name: "Claude Code".into(),
            custom_name: None,
            bypassed: false,
            requested_prompts: PermissionPrompts::AsConfigured,
            launch_mode: None,
            recorded_mode: None,
            launch_generation: 0,
            turns_ended: 0,
            turns_interrupted: 0,
            fell_back_since: None,
            transcript: None,
            rename_editor: None,
            _rename_subscription: None,
            mode: AgentViewMode::Terminal,
            state: State::Starting,
            runs_private_server: false,
            project: project.clone(),
            session_host: Some(AgentSessionHost::Local(Vec::new())),
            workspace: workspace.downgrade(),
            focus_handle: cx.focus_handle(),
            self_handle: cx.entity().downgrade(),
            _startup: None,
            _mcp_servers: None,
            agent_hooks: None,
            _exit_watch: None,
            failed_exit: None,
            _shell_close: None,
            responding: false,
            _activity_tick: None,
            _subagent_tick: None,
            subagents: SubagentTracker::default(),
            turns: TurnTracker::default(),
            turn_silence: SilenceWatch::default(),
            ticks_since_screen_read: 0,
            attention: AgentAttention::default(),
            in_view: false,
            cli_gone: false,
            #[cfg(any(test, feature = "test-support"))]
            cli_alive_for_tests: false,
            attention_shown: false,
            _attention_watch: Vec::new(),
            idle: IdleWatch::default(),
            _first_prompt: None,
            limit: None,
            limit_memory: Default::default(),
            window: None,
            hosted: None,
            closed_by_user: Default::default(),
            account_home: None,
            ending: None,
            undelivered: None,
            held_at_start: false,
            ran_session: None,
            ran_until: None,
            input_when_reported: None,
            own_input_at: None,
            used_before_approval: false,
            unattended_launch: None,
            owed_sessions: Default::default(),
        });

        let terminal_view = cx.new_window_entity(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .expect("a display-only terminal needs nothing from the system")
                .subscribe(cx)
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        agent_view.update(cx, |view, cx| {
            view.state = State::Terminal(terminal_view);
            cx.notify();
        });
        cx.run_until_parked();
        (agent_view, cx)
    }

    /// The resume command reaches the pty, and an ordinary open still does not.
    ///
    /// This is the seam between the history panel and the agent: the panel hands
    /// over args and a directory, and `agent_task` is the single place that turns
    /// them into a process. Asserted on the task rather than on the panel because
    /// this is where a wrong `cwd` would send the CLI at the wrong tree.
    ///
    /// No project and no filesystem any more: `agent_task` stopped reading the
    /// project once the cwd was hoisted out of it, so a `FakeFs` here would say
    /// this needs one when it does not.
    #[test]
    fn a_resumed_session_runs_its_own_arguments_in_its_own_directory() {
        let agent = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
        let binary = std::path::PathBuf::from("/bin/claude");
        let here = std::path::PathBuf::from(path!("/here"));

        let fresh = super::agent_task(
            &agent,
            binary.clone(),
            None,
            Vec::new(),
            super::launch_cwd(None, Some(here.clone())),
            collections::HashMap::default(),
        );
        // An `AgentCommand` as the agent's own store hands one over. Its
        // `program` is the bare name the store records and is deliberately
        // ignored below — the executed program is the resolved `binary`.
        let resume = AgentCommand {
            program: "claude".into(),
            args: vec!["--resume".into(), "abc-123".into(), "--fork-session".into()],
            cwd: std::path::PathBuf::from("/elsewhere"),
        };
        let resumed = super::agent_task(
            &agent,
            binary,
            Some(&resume),
            Vec::new(),
            super::launch_cwd(Some(&resume), Some(here)),
            collections::HashMap::default(),
        );

        // Unchanged for everyone who is not resuming: no arguments, and the cwd is
        // still the window's own worktree.
        assert!(fresh.args.is_empty());
        assert_eq!(fresh.cwd, Some(std::path::PathBuf::from(path!("/here"))));

        assert_eq!(
            resumed.args,
            vec![
                "--resume".to_string(),
                "abc-123".to_string(),
                "--fork-session".to_string()
            ]
        );
        assert_eq!(
            resumed.cwd,
            Some(std::path::PathBuf::from("/elsewhere")),
            "a resumed session runs where the conversation ran, not where this \
             window is pointed"
        );
        assert_eq!(
            resumed.command,
            Some("/bin/claude".to_string()),
            "the resolved binary runs, not the bare name the store recorded"
        );
    }

    fn summary(agent: AgentKind, id: &str) -> agent_sessions::SessionSummary {
        agent_sessions::SessionSummary {
            id: id.into(),
            agent,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: std::path::PathBuf::from("/w/one"),
            branch: None,
            model: None,
            updated_at: std::time::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    /// A session the store no longer holds, for an agent that cannot be told
    /// which id to start under, is the one case that has nothing to offer but the
    /// truth.
    #[test]
    fn a_session_that_vanished_from_an_agent_that_cannot_recreate_it_is_gone() {
        for kind in [AgentKind::Codex, AgentKind::Copilot] {
            let provider = agent_sessions::provider_for(kind);
            assert!(
                matches!(
                    session_start(
                        provider.as_ref(),
                        "44444444-4444-4444-4444-444444444444",
                        Some(std::path::PathBuf::from("/w/one")),
                        None
                    ),
                    SessionStart::Gone
                ),
                "{} has no --session-id, so a vanished session has no way back",
                kind.label()
            );
        }
    }

    /// The reachability claim on `State::SessionGone` for a tracked tab, asserted
    /// rather than left as prose: Claude can always start under its own id, so
    /// that branch never fires for it.
    #[test]
    fn a_claude_session_that_vanished_starts_fresh_under_the_same_id() {
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        let id = "55555555-5555-5555-5555-555555555555";
        let SessionStart::Command(command) = session_start(
            provider.as_ref(),
            id,
            Some(std::path::PathBuf::from("/w/here")),
            None,
        ) else {
            panic!("Claude must never reach the gone state");
        };
        assert_eq!(
            command.args,
            vec!["--session-id".to_string(), id.to_string()],
            "the tab keeps the id it owns rather than being handed a new one"
        );
        assert_eq!(
            command.cwd,
            std::path::PathBuf::from("/w/here"),
            "a session that never ran starts in this window's worktree, not in \
             whatever `.` happens to be"
        );
    }

    /// The bug this asserts against: handing `agent_task` a command whose `cwd`
    /// is a placeholder. `agent_task` uses the `cwd` of any command it is given
    /// and never reaches its own fallback, so a placeholder would silently start
    /// the CLI in the wrong directory.
    #[test]
    fn with_no_worktree_to_start_in_the_cli_chooses_for_itself() {
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        assert!(
            matches!(
                session_start(
                    provider.as_ref(),
                    "77777777-7777-7777-7777-777777777777",
                    None,
                    None
                ),
                SessionStart::Fresh
            ),
            "no directory is not a reason to invent one"
        );
    }

    #[test]
    fn a_session_the_store_still_holds_is_resumed() {
        let provider = agent_sessions::provider_for(AgentKind::Codex);
        let id = "66666666-6666-6666-6666-666666666666";
        let SessionStart::Command(command) = session_start(
            provider.as_ref(),
            id,
            Some(std::path::PathBuf::from("/somewhere/else")),
            Some(summary(AgentKind::Codex, id)),
        ) else {
            panic!("a session that is there is resumed");
        };
        assert_eq!(command.args, vec!["resume".to_string(), id.to_string()]);
        assert_eq!(
            command.cwd,
            std::path::PathBuf::from("/w/one"),
            "the directory comes back with the session, not from this window"
        );
    }

    /// The bug this asserts against: a fork opened as an untracked tab started
    /// the CLI with no arguments, so nothing was forked and the tab held an
    /// unrelated empty conversation.
    #[test]
    fn a_fork_is_launched_with_the_agents_own_fork_arguments_in_the_sources_directory() {
        let id = "88888888-8888-8888-8888-888888888888";
        for (kind, expected) in [
            (
                AgentKind::Claude,
                ["--resume", id, "--fork-session"].as_slice(),
            ),
            (AgentKind::OpenCode, ["-s", id, "--fork"].as_slice()),
        ] {
            let provider = agent_sessions::provider_for(kind);
            let SessionStart::Command(command) = start_for_intent(
                provider.as_ref(),
                &SessionIntent::Fork(id.into()),
                Some(std::path::PathBuf::from("/w/here")),
                Some(summary(kind, id)),
            ) else {
                panic!("{} can fork, so a fork has a command", kind.label());
            };
            assert_eq!(command.args, expected, "{}", kind.label());
            assert_eq!(
                command.cwd,
                std::path::PathBuf::from("/w/one"),
                "a fork runs where its source ran, not where this window is pointed"
            );
        }
    }

    #[test]
    fn continuing_a_session_never_carries_a_fork_argument() {
        let id = "99999999-9999-9999-9999-999999999999";
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        let SessionStart::Command(command) = start_for_intent(
            provider.as_ref(),
            &SessionIntent::Tracked(id.into()),
            None,
            Some(summary(AgentKind::Claude, id)),
        ) else {
            panic!("a session the store holds is resumed");
        };
        assert_eq!(command.args, ["--resume", id]);
    }

    #[test]
    fn a_fork_whose_source_has_vanished_is_gone_rather_than_a_blank_session() {
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        assert!(matches!(
            start_for_intent(
                provider.as_ref(),
                &SessionIntent::Fork("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into()),
                Some(std::path::PathBuf::from("/w/here")),
                None,
            ),
            SessionStart::Gone
        ));
    }

    /// The bug this asserts against: a fork whose source could not even be
    /// looked up fell through to a blank session, which is the tab that presents
    /// itself as a branch and holds none of the conversation.
    #[test]
    fn a_fork_whose_source_cannot_be_looked_up_is_gone_rather_than_a_blank_session() {
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        let id = "dddddddd-dddd-dddd-dddd-dddddddddddd";
        assert!(matches!(
            start_after_lookup(
                provider.as_ref(),
                &SessionIntent::Fork(id.into()),
                Some(std::path::PathBuf::from("/w/here")),
                id,
                Err(anyhow::anyhow!("the store is unreadable")),
            ),
            SessionStart::Gone
        ));
    }

    /// The other half of the same decision: a tracked tab owns its id, so a store
    /// that cannot answer must not strand it -- it opens as every tab did before
    /// sessions were tracked.
    #[test]
    fn a_tracked_tab_whose_lookup_fails_still_opens() {
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        let id = "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee";
        assert!(matches!(
            start_after_lookup(
                provider.as_ref(),
                &SessionIntent::Tracked(id.into()),
                Some(std::path::PathBuf::from("/w/here")),
                id,
                Err(anyhow::anyhow!("the store is unreadable")),
            ),
            SessionStart::Fresh
        ));
    }

    #[test]
    fn an_agent_that_cannot_fork_starts_fresh_rather_than_refusing_to_start() {
        let id = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let provider = agent_sessions::provider_for(AgentKind::Codex);
        assert!(matches!(
            start_for_intent(
                provider.as_ref(),
                &SessionIntent::Fork(id.into()),
                None,
                Some(summary(AgentKind::Codex, id)),
            ),
            SessionStart::Fresh
        ));
    }

    #[test]
    fn a_tab_with_no_session_is_never_looked_up() {
        let provider = agent_sessions::provider_for(AgentKind::Claude);
        assert!(matches!(
            start_for_intent(
                provider.as_ref(),
                &SessionIntent::Untracked,
                Some(std::path::PathBuf::from("/w/here")),
                Some(summary(
                    AgentKind::Claude,
                    "cccccccc-cccc-cccc-cccc-cccccccccccc"
                )),
            ),
            SessionStart::Fresh
        ));
    }

    /// A fork's source is a launch input, not an identity: writing it down as
    /// the tab's session would bring the tab back on the original conversation.
    #[test]
    fn a_fork_owns_no_session_and_inherits_no_name() {
        let origin = SessionOrigin::new(SessionIntent::Fork("source".into()), Some("a name"));
        assert_eq!(origin.title, None);
        assert_eq!(origin.intent, SessionIntent::Fork("source".into()));
    }

    /// **The commission.** Two tabs of one agent, two conversations, and each has
    /// to come back on its own — which is exactly what a shared "most recent
    /// session" flag (`claude --continue`) could never do.
    #[gpui::test]
    async fn two_tabs_of_one_agent_keep_separate_ids(cx: &mut TestAppContext) {
        init_test(cx);
        let workspaces = cx.update(|cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspaces.next_id().await.unwrap();
        let db = cx.update(|cx| persistence::AgentViewDb::global(cx));

        let first = "11111111-1111-1111-1111-111111111111";
        let second = "22222222-2222-2222-2222-222222222222";
        db.save_agent(
            1,
            workspace_id,
            row(
                "claude-acp",
                "terminal",
                Some("auth refactor"),
                Some(first),
                None,
            ),
        )
        .await
        .unwrap();
        db.save_agent(
            2,
            workspace_id,
            row(
                "claude-acp",
                "terminal",
                Some("ui font"),
                Some(second),
                None,
            ),
        )
        .await
        .unwrap();

        let restored_first = db.get_agent(1, workspace_id).unwrap();
        let restored_second = db.get_agent(2, workspace_id).unwrap();
        assert_eq!(restored_first.session_id.as_deref(), Some(first));
        assert_eq!(restored_second.session_id.as_deref(), Some(second));
        assert_ne!(
            restored_first.session_id, restored_second.session_id,
            "two tabs of the same agent must not share a session"
        );

        // And the ids survive the read back into an intent, which is what `start`
        // actually acts on.
        assert_eq!(
            intent_from_stored(restored_first.session_id.as_deref()),
            SessionIntent::Tracked(first.into())
        );
        assert_eq!(
            intent_from_stored(restored_second.session_id.as_deref()),
            SessionIntent::Tracked(second.into())
        );
    }

    #[gpui::test]
    async fn a_session_id_survives_being_written_down_and_brought_back(cx: &mut TestAppContext) {
        init_test(cx);
        let workspaces = cx.update(|cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspaces.next_id().await.unwrap();
        let db = cx.update(|cx| persistence::AgentViewDb::global(cx));

        let id = "33333333-3333-3333-3333-333333333333";
        db.save_agent(
            7,
            workspace_id,
            row("claude-acp", "terminal", None, Some(id), None),
        )
        .await
        .unwrap();
        assert_eq!(
            db.get_agent(7, workspace_id).unwrap().session_id.as_deref(),
            Some(id)
        );

        // An untracked tab writes NULL, which is what every row saved before this
        // column existed also reads as — a different answer from "".
        db.save_agent(
            8,
            workspace_id,
            row("codex-acp", "terminal", None, None, None),
        )
        .await
        .unwrap();
        let untracked = db.get_agent(8, workspace_id).unwrap();
        assert_eq!(untracked.session_id, None);
        assert_eq!(
            intent_from_stored(untracked.session_id.as_deref()),
            SessionIntent::Untracked
        );
    }

    #[test]
    fn a_claude_tab_is_given_a_session_id() {
        let agent = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
        let SessionIntent::Tracked(id) = intent_for_new_tab(&agent) else {
            panic!("Claude has --session-id, so a fresh tab must own an id");
        };
        uuid::Uuid::parse_str(&id).expect("--session-id accepts only a UUID");
    }

    /// The guard against writing down an id the CLI will never agree to. Codex
    /// and Copilot mint their own and tell nobody, so a tab claiming one would
    /// come back on nothing at all.
    #[test]
    fn an_agent_that_cannot_be_told_an_id_is_not_given_one() {
        for id in [
            project::CODEX_AGENT_ID,
            project::COPILOT_AGENT_ID,
            "some-agent-this-editor-never-heard-of",
        ] {
            assert_eq!(
                intent_for_new_tab(&AgentId::new(id.to_string())),
                SessionIntent::Untracked,
                "{id} has no way to accept an id"
            );
        }
    }

    #[test]
    fn a_stored_id_that_is_not_a_uuid_restores_as_untracked() {
        assert_eq!(intent_from_stored(None), SessionIntent::Untracked);
        for hostile in [
            "",
            "not-a-uuid",
            "../../etc/passwd",
            "11111111-2222-3333-4444",
        ] {
            assert_eq!(
                intent_from_stored(Some(hostile)),
                SessionIntent::Untracked,
                "{hostile:?} must not reach argv"
            );
        }
        let good = "11111111-2222-3333-4444-555555555555";
        assert_eq!(
            intent_from_stored(Some(good)),
            SessionIntent::Tracked(good.into())
        );
    }

    /// Shorthand for a stored row, so a test reads as what it is asserting
    /// rather than as four positional arguments of which two are strings.
    fn row(
        agent: &str,
        mode: &str,
        name: Option<&str>,
        session_id: Option<&str>,
        session_title: Option<&str>,
    ) -> persistence::AgentViewRow {
        persistence::AgentViewRow {
            agent: agent.to_string(),
            mode: mode.to_string(),
            name: name.map(str::to_string),
            session_id: session_id.map(str::to_string),
            session_title: session_title.map(str::to_string),
            hosted: None,
            keeps_prompts: false,
        }
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            // Its own in-memory database, per test. Without it every test in this
            // binary shares `TEST_APP_DATABASE`, the process-wide `LazyLock`
            // fallback in `db`, and the ones that write `agent_views` in parallel
            // intermittently lose the table lock ("database table is locked").
            // Precedent: `workspace::tests::init_test`.
            cx.set_global(db::AppDatabase::test_new());
        });
    }

    /// Leaving a state has to end it. The terminal state owns the agent's CLI
    /// under a pty, and nothing kills that but `Drop`, which runs only on the last
    /// strong handle. Assigning over `state` looks like it is enough and silently
    /// is not the moment anything else keeps a handle, so this asserts the count
    /// really reached zero.
    #[gpui::test]
    async fn leaving_a_mode_releases_it(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/test"), json!({})).await;
        let project = Project::test(fs, [path!("/test").as_ref()], cx).await;

        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());

        // Display-only: the claim under test is about ownership, and a real pty
        // would be a process this test then has to be trusted to clean up.
        let terminal_view = cx.new_window_entity(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .expect("a display-only terminal needs nothing from the system")
                .subscribe(cx)
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });

        let agent_view = cx.new_window_entity(|_window, cx| AgentView {
            runs_private_server: false,
            origin: SessionOrigin::default(),
            agent: AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
            display_name: "Claude Code".into(),
            custom_name: None,
            bypassed: false,
            requested_prompts: PermissionPrompts::AsConfigured,
            launch_mode: None,
            recorded_mode: None,
            launch_generation: 0,
            turns_ended: 0,
            turns_interrupted: 0,
            fell_back_since: None,
            transcript: None,
            rename_editor: None,
            _rename_subscription: None,
            mode: AgentViewMode::Terminal,
            state: State::Terminal(terminal_view.clone()),
            project: project.clone(),
            session_host: Some(AgentSessionHost::Local(Vec::new())),
            workspace: workspace.downgrade(),
            focus_handle: cx.focus_handle(),
            self_handle: cx.entity().downgrade(),
            _startup: None,
            _mcp_servers: None,
            agent_hooks: None,
            _exit_watch: None,
            failed_exit: None,
            _shell_close: None,
            responding: false,
            _activity_tick: None,
            _subagent_tick: None,
            subagents: SubagentTracker::default(),
            turns: TurnTracker::default(),
            turn_silence: SilenceWatch::default(),
            ticks_since_screen_read: 0,
            attention: AgentAttention::default(),
            in_view: false,
            cli_gone: false,
            #[cfg(any(test, feature = "test-support"))]
            cli_alive_for_tests: false,
            attention_shown: false,
            _attention_watch: Vec::new(),
            idle: IdleWatch::default(),
            _first_prompt: None,
            limit: None,
            limit_memory: Default::default(),
            window: None,
            hosted: None,
            closed_by_user: Default::default(),
            account_home: None,
            ending: None,
            undelivered: None,
            held_at_start: false,
            ran_session: None,
            ran_until: None,
            input_when_reported: None,
            own_input_at: None,
            used_before_approval: false,
            unattended_launch: None,
            owed_sessions: Default::default(),
        });

        let left_behind = terminal_view.downgrade();
        drop(terminal_view);

        agent_view.update(cx, |view, cx| view.end_previous_mode(cx));
        cx.run_until_parked();

        assert!(
            left_behind.upgrade().is_none(),
            "the terminal outlived its teardown, so its child process is still running"
        );
    }

    #[gpui::test]
    async fn a_sleeping_agent_keeps_its_session_and_wakes_on_it(cx: &mut TestAppContext) {
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;
        let session = SessionIntent::Tracked("11111111-2222-3333-4444-555555555555".into());
        let terminal = agent_view.update(cx, |view, _| {
            view.origin.intent = session.clone();
            view.terminal().expect("it has a terminal").downgrade()
        });
        agent_view.update(cx, |view, cx| view.hibernate(cx));
        cx.run_until_parked();
        assert!(terminal.upgrade().is_none(), "its process is let go of");
        agent_view.read_with(cx, |view, cx| {
            assert!(view.is_hibernated());
            assert!(!view.is_working(cx));
            assert_eq!(view.origin.intent, session);
        });
        agent_view.update_in(cx, |view, window, cx| view.wake(window, cx));
        agent_view.read_with(cx, |view, _| {
            assert!(!view.is_hibernated());
            assert_eq!(view.origin.intent, session);
        });
    }

    /// Answering a permission dialog is typing too, and must not count as a
    /// draft that keeps the agent from ever sleeping.
    #[gpui::test]
    async fn an_answered_question_is_no_draft_and_a_draft_before_it_stays_one(
        cx: &mut TestAppContext,
    ) {
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;
        let type_something = |cx: &mut gpui::VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            agent_view.update(cx, |view, cx| {
                let terminal = view
                    .terminal()
                    .expect("it has one")
                    .read(cx)
                    .terminal()
                    .clone();
                terminal.update(cx, |terminal, _| terminal.input(b"y".to_vec()));
            });
        };
        let ask_and_answer = |cx: &mut gpui::VisualTestContext| {
            agent_view.update(cx, |view, cx| view.set_approval(true, cx));
            type_something(cx);
            agent_view.update(cx, |view, cx| view.set_approval(false, cx));
        };
        agent_view.update(cx, |view, cx| {
            view.idle.turn_began = Some(cx.background_executor().now());
        });
        ask_and_answer(cx);
        assert!(!agent_view.read_with(cx, |view, cx| view.typed_since_turn_began(cx)));

        type_something(cx);
        ask_and_answer(cx);
        assert!(agent_view.read_with(cx, |view, cx| view.typed_since_turn_began(cx)));
    }

    /// A Claude tab at its prompt, stopped at a limit that reset `ago`.
    async fn stopped_at_a_limit<'a>(
        ago: chrono::Duration,
        screen: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<AgentView>, &'a mut gpui::VisualTestContext) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        view.update(cx, |view, cx| {
            view.simulate_cli_alive(true, cx);
            let terminal = view.terminal().unwrap().read(cx).terminal().clone();
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(format!("\x1b[2J\x1b[H\x1b[?2004h{screen}").as_bytes(), cx);
                // Not from the last frame: a tab behind another draws none.
                assert!(terminal.takes_bracketed_paste());
                assert!(
                    !terminal
                        .last_content
                        .mode
                        .contains(::terminal::alacritty_terminal::term::TermMode::BRACKETED_PASTE)
                );
                terminal.take_input_log();
            });
            view.stop_at_limit_for_tests(Some(chrono::Utc::now() - ago), cx);
        });
        (view, cx)
    }

    fn typed(view: &Entity<AgentView>, cx: &mut gpui::VisualTestContext) -> String {
        let terminal = view.read_with(cx, |view, cx| {
            view.terminal().unwrap().read(cx).terminal().clone()
        });
        let typed = terminal.update(cx, |terminal, _| terminal.take_input_log());
        String::from_utf8(typed.concat()).unwrap()
    }

    #[gpui::test]
    async fn a_stopped_agent_goes_on_once_its_limit_has_reset(cx: &mut TestAppContext) {
        let (view, cx) = stopped_at_a_limit(chrono::Duration::minutes(5), "", cx).await;
        assert!(!view.read_with(cx, |view, cx| view.can_be_spoken_to(cx)));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(35));
        cx.run_until_parked();
        let typed_first = typed(&view, cx);
        assert!(
            typed_first.contains("Continue where you left off") && typed_first.ends_with('\r'),
            "{typed_first:?}"
        );
        assert!(view.read_with(cx, |view, _| view.limit.is_none()));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(120));
        cx.run_until_parked();
        assert_eq!(typed(&view, cx), "", "it is told once");
    }

    #[gpui::test]
    async fn a_stopped_agent_waits_for_the_reset_and_for_what_the_user_is_typing(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = stopped_at_a_limit(-chrono::Duration::hours(2), "", cx).await;
        let pass = |cx: &mut gpui::VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(65));
            cx.run_until_parked();
        };
        pass(cx);
        assert_eq!(typed(&view, cx), "", "it has not reset yet");
        assert!(view.read_with(cx, |view, _| view.waits_for_reset()));

        view.update(cx, |view, cx| {
            view.stop_at_limit_for_tests(
                Some(chrono::Utc::now() - chrono::Duration::minutes(5)),
                cx,
            );
            let terminal = view.terminal().unwrap().read(cx).terminal().clone();
            terminal.update(cx, |terminal, _| terminal.input(b"my dra".to_vec()));
        });
        pass(cx);
        assert_eq!(typed(&view, cx), "my dra", "a draft is not sent along");

        view.update(cx, |view, cx| {
            view.simulate_turn_events(&[TurnEvent::Started], cx)
        });
        assert!(view.read_with(cx, |view, _| view.limit.is_none()));
    }

    /// The Enter that answers a menu or dialog does not send what is under it.
    #[gpui::test]
    async fn a_draft_under_a_menu_is_not_taken_for_sent(cx: &mut TestAppContext) {
        let menu = "\u{276f} 1. Stop and wait for limit to reset\n  2. Buy";
        let (view, cx) = stopped_at_a_limit(-chrono::Duration::hours(2), menu, cx).await;
        view.update(cx, |view, cx| {
            let terminal = view.terminal().unwrap().read(cx).terminal().clone();
            let input = |keys: &'static str, cx: &mut App| {
                terminal.update(cx, |terminal, _| terminal.input(keys.as_bytes()))
            };
            input("draft", cx);
            view.follow_limit_menu(cx);
            input("\r", cx);
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(b"\x1b[2J\x1b[H", cx)
            });
            view.follow_limit_menu(cx);
            assert!(view.has_unsent_input(cx));

            input("\r", cx);
            assert!(!view.has_unsent_input(cx));
            view.set_approval(true, cx);
            input("1", cx);
            view.set_approval(false, cx);
            assert!(!view.has_unsent_input(cx), "that was the answer");
        });
    }

    #[gpui::test]
    async fn nothing_is_said_to_an_agent_showing_a_menu(cx: &mut TestAppContext) {
        let menu = "\u{276f} 1. Stop and wait for limit to reset\n  2. Buy";
        let (view, cx) = stopped_at_a_limit(chrono::Duration::zero(), menu, cx).await;
        view.update(cx, |view, cx| {
            view.origin.intent = SessionIntent::Tracked("0b1c".into());
            view.idle.turn_began = Some(cx.background_executor().now());
            // Dismissed, with the menu still up.
            view.limit = None;
            assert!(!view.can_be_spoken_to(cx));
            let terminal = view.terminal().unwrap().read(cx).terminal().clone();
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(b"\x1b[2J\x1b[H\x1b[?2004h", cx)
            });
            assert!(view.can_be_spoken_to(cx));
        });
    }

    /// Enter on this menu could choose to pay for more.
    #[gpui::test]
    async fn a_menu_is_closed_or_left_alone_and_never_entered(cx: &mut TestAppContext) {
        let menu =
            "What do you want to do?\n\u{276f} 1. Stop and wait for limit to reset\n  2. Buy";
        let (view, cx) = stopped_at_a_limit(chrono::Duration::minutes(5), menu, cx).await;
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(33));
        cx.run_until_parked();
        // The menu of this terminal does not close, so nothing else is typed.
        assert_eq!(typed(&view, cx), "\u{1b}");
        assert!(view.read_with(cx, |view, _| view.limit.is_some()));
    }

    #[gpui::test]
    async fn a_tab_nobody_started_asks_until_the_user_says_otherwise(cx: &mut TestAppContext) {
        let origin = SessionOrigin::new(SessionIntent::Tracked("0b1c".into()), None);
        assert!(!origin.keeps_prompts);
        let (view, cx) = tab_with_origin(origin.starting_on("fix it".into()), cx).await;
        view.update(cx, |view, cx| {
            assert!(view.origin.keeps_prompts);
            assert!(view.request_skipping_prompts(cx));
            assert!(!view.origin.keeps_prompts, "the user chose");
        });
    }

    /// A tab nobody started by hand: what its CLI is launched with, and what
    /// becomes of the session it leaves behind.
    mod unattended {
        use super::*;
        use agent_sessions::SessionSummary;
        use project::{CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID, GOOSE_AGENT_ID};
        use std::sync::Mutex;
        use std::time::{Duration, SystemTime};

        const SESSION: &str = "0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01";
        const FOLDER: &str = "/home/u/p";
        const CLAUDE_ASKS: &[&str] = &["--permission-mode", "default"];
        const CODEX_ASKS: &[&str] = &[
            "--ask-for-approval",
            "on-request",
            "--sandbox",
            "read-only",
            "-c",
            "approvals_reviewer=user",
        ];

        /// A project on another machine that has every CLI, and only notes what
        /// it is asked to start.
        struct Host {
            workspace: Entity<Workspace>,
            project: Entity<project::Project>,
            started: Arc<Mutex<Vec<rpc::proto::CreateTerminal>>>,
            /// How many launches were on record as each CLI started.
            on_record_at_start: Arc<Mutex<Vec<usize>>>,
            sessions: Arc<Mutex<Vec<SessionSummary>>>,
            _server: Entity<()>,
        }

        fn session_in_folder(agent: AgentKind, id: &str) -> SessionSummary {
            SessionSummary {
                title: "from the web".into(),
                cwd: FOLDER.into(),
                updated_at: SystemTime::now(),
                ..summary(agent, id)
            }
        }

        fn answer(
            op: &str,
            sessions: &[SessionSummary],
        ) -> anyhow::Result<rpc::proto::AgentSessionResponse> {
            use agent_sessions::wire::{SessionOp, SessionOpResult};
            let result = match serde_json::from_str::<SessionOp>(op)? {
                SessionOp::List { .. } => SessionOpResult::List {
                    sessions: sessions.iter().map(Into::into).collect(),
                    unavailable: Vec::new(),
                },
                SessionOp::Find { id, .. } if id == UNREADABLE => {
                    anyhow::bail!("this fake host cannot read {id}")
                }
                SessionOp::Find { agent, id } => SessionOpResult::Find {
                    session: sessions
                        .iter()
                        .find(|session| session.agent == agent.into() && *session.id == *id)
                        .map(Into::into),
                },
                SessionOp::DirectoriesExist { paths } => SessionOpResult::DirectoriesExist {
                    exists: vec![true; paths.len()],
                },
                other => anyhow::bail!("this fake host does not answer {other:?}"),
            };
            Ok(rpc::proto::AgentSessionResponse {
                result_json: serde_json::to_string(&result)?,
            })
        }

        async fn host(
            sessions: Vec<SessionSummary>,
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) -> (Host, gpui::VisualTestContext) {
            use remote::RemoteClient;
            use rpc::{TypedEnvelope, proto};

            init_agents_test(cx);
            cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
            server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
            let params = cx.update(workspace::AppState::test);
            let (options, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
            RemoteClient::route_mock_terminals_over_rpc(&options, cx);
            let server = server_cx.new(|_| ());
            let started: Arc<Mutex<Vec<proto::CreateTerminal>>> = Arc::default();
            let on_record_at_start: Arc<Mutex<Vec<usize>>> = Arc::default();
            let db = cx.update(|cx| persistence::AgentViewDb::global(cx));
            let sessions = Arc::new(Mutex::new(sessions));
            server_session.add_request_handler(
                server.downgrade(),
                |_, _: TypedEnvelope<proto::Ping>, _| async { Ok(proto::Ack {}) },
            );
            server_session.add_request_handler(
                server.downgrade(),
                |_, _: TypedEnvelope<proto::LocateAgentCli>, _| async {
                    Ok(proto::LocateAgentCliResponse {
                        path: Some("/usr/bin/agent".into()),
                        opencode_version: None,
                    })
                },
            );
            server_session.add_request_handler(
                server.downgrade(),
                |_, _: TypedEnvelope<proto::ProbeAgentBypassFlag>, _| async {
                    use proto::probe_agent_bypass_flag_response::{Check, Present};
                    Ok(proto::ProbeAgentBypassFlagResponse {
                        check: Some(Check::Present(Present {})),
                    })
                },
            );
            server_session.add_request_handler(server.downgrade(), {
                let started = started.clone();
                let on_record_at_start = on_record_at_start.clone();
                move |_, envelope: TypedEnvelope<proto::CreateTerminal>, _| {
                    started.lock().unwrap().push(envelope.payload);
                    let on_record = db
                        .unattended_launches()
                        .map_or(0, |launches| launches.len());
                    on_record_at_start.lock().unwrap().push(on_record);
                    async { Ok(proto::Ack {}) }
                }
            });
            server_session.add_request_handler(server.downgrade(), {
                let sessions = sessions.clone();
                move |_, envelope: TypedEnvelope<proto::AgentSessionRequest>, _| {
                    let answer = answer(&envelope.payload.op_json, &sessions.lock().unwrap());
                    async move { answer }
                }
            });
            drop(connect_guard);
            let remote_client = RemoteClient::connect_mock(options, cx).await;
            let project = cx.update(|cx| {
                Project::remote(
                    remote_client,
                    params.client.clone(),
                    params.node_runtime.clone(),
                    params.user_store.clone(),
                    params.languages.clone(),
                    params.fs.clone(),
                    false,
                    cx,
                )
            });
            let window = cx.add_window({
                let project = project.clone();
                move |window, cx| {
                    let workspace = cx.new(|cx| Workspace::new(None, project, params, window, cx));
                    MultiWorkspace::new(workspace, window, cx)
                }
            });
            let workspace = window
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
                .unwrap();
            let host = Host {
                workspace,
                project,
                started,
                on_record_at_start,
                sessions,
                _server: server,
            };
            (
                host,
                gpui::VisualTestContext::from_window(window.into(), cx),
            )
        }

        impl Host {
            /// What was started since this was last asked.
            fn started(&self) -> Vec<rpc::proto::CreateTerminal> {
                std::mem::take(&mut *self.started.lock().unwrap())
            }

            fn arguments_started(&self) -> Vec<String> {
                let mut started = self.started();
                assert_eq!(started.len(), 1, "one CLI is started: {started:?}");
                started.remove(0).args
            }

            fn open(
                &self,
                agent: &str,
                origin: SessionOrigin,
                cx: &mut gpui::VisualTestContext,
            ) -> Entity<AgentView> {
                let view = cx.update(|window, cx| {
                    cx.new(|cx| {
                        AgentView::new(
                            AgentId::new(agent.to_string()),
                            AgentViewMode::Terminal,
                            self.project.clone(),
                            self.workspace.downgrade(),
                            origin.starting_in(FOLDER.into()),
                            PermissionPrompts::AsConfigured,
                            window,
                            cx,
                        )
                    })
                });
                cx.run_until_parked();
                view
            }

            fn open_by_hand(
                &self,
                agent: &str,
                cx: &mut gpui::VisualTestContext,
            ) -> Entity<AgentView> {
                let origin = SessionOrigin::for_new_tab(&AgentId::new(agent.to_string()));
                self.open(agent, origin, cx)
            }

            fn open_unattended(
                &self,
                agent: &str,
                cx: &mut gpui::VisualTestContext,
            ) -> Entity<AgentView> {
                let origin = SessionOrigin::for_new_tab(&AgentId::new(agent.to_string()));
                self.open(agent, origin.starting_on("fix it".into()), cx)
            }

            fn skip_prompts_in_the_checkout(&self, cx: &mut gpui::VisualTestContext) {
                self.skip_prompts_in(FOLDER, cx);
            }

            fn skip_prompts_in(&self, folder: &str, cx: &mut gpui::VisualTestContext) {
                cx.update(|_, cx| {
                    let on = BypassHost::for_project(self.project.read(cx), cx).unwrap();
                    let folder = std::path::Path::new(folder);
                    PermissionBypassStore::global(cx)
                        .update(cx, |store, cx| store.set(&on, folder, folder, true, cx));
                });
            }

            /// Whether the tab that `open` brings about keeps its prompts.
            fn asks_when(
                &self,
                cx: &mut gpui::VisualTestContext,
                open: impl FnOnce(&Entity<Workspace>, &mut Window, &mut App),
            ) -> bool {
                let tabs = |cx: &mut gpui::VisualTestContext| {
                    self.workspace.read_with(cx, |workspace, cx| {
                        workspace.items_of_type::<AgentView>(cx).collect::<Vec<_>>()
                    })
                };
                let before = tabs(cx);
                cx.update(|window, cx| open(&self.workspace, window, cx));
                cx.run_until_parked();
                let opened: Vec<_> = tabs(cx)
                    .into_iter()
                    .filter(|tab| !before.contains(tab))
                    .collect();
                assert_eq!(opened.len(), 1, "one tab is opened");
                opened[0].read_with(cx, |view, _| view.origin.keeps_prompts)
            }

            /// Every way there is of opening a session again.
            fn asks_when_opened_again(
                &self,
                session: &SessionSummary,
                cx: &mut gpui::VisualTestContext,
            ) -> [bool; 3] {
                [
                    // A row of the history, and "Open" of an automation's run.
                    self.asks_when(cx, |workspace, window, cx| {
                        crate::resume_session(workspace, session, Fork::Continue, window, cx)
                    }),
                    self.asks_when(cx, |workspace, window, cx| {
                        crate::resume_session(workspace, session, Fork::New, window, cx)
                    }),
                    self.asks_when(cx, |workspace, window, cx| {
                        crate::session_handoff::continue_in_agent(
                            workspace,
                            session,
                            CODEX_AGENT_ID,
                            window,
                            cx,
                        )
                    }),
                ]
            }
        }

        fn has(arguments: &[String], wanted: &[&str]) -> bool {
            arguments
                .windows(wanted.len())
                .any(|some| some.iter().map(String::as_str).eq(wanted.iter().copied()))
        }

        fn bypass_flag(agent: &str) -> &'static str {
            builtin_agent(agent).unwrap().bypass_flag.unwrap()
        }

        /// As after a restart of the app: nothing is known but what is on disk.
        fn read_the_database_again(cx: &mut gpui::VisualTestContext) {
            cx.update(|_, cx| unattended_sessions::forget_loaded(cx));
        }

        #[gpui::test]
        async fn an_agent_nobody_watches_is_made_to_ask_whatever_its_checkout_says(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            for (agent, asks) in [
                (CLAUDE_CODE_AGENT_ID, CLAUDE_ASKS),
                (CODEX_AGENT_ID, CODEX_ASKS),
            ] {
                host.open_unattended(agent, &mut cx);
                let arguments = host.arguments_started();
                assert!(has(&arguments, asks), "{agent}: {arguments:?}");

                host.open_by_hand(agent, &mut cx);
                let arguments = host.arguments_started();
                assert!(!has(&arguments, &asks[..1]), "{agent}: {arguments:?}");
            }

            host.skip_prompts_in_the_checkout(&mut cx);
            for (agent, asks) in [
                (CLAUDE_CODE_AGENT_ID, CLAUDE_ASKS),
                (CODEX_AGENT_ID, CODEX_ASKS),
            ] {
                host.open_unattended(agent, &mut cx);
                let arguments = host.arguments_started();
                assert!(has(&arguments, asks), "{agent}: {arguments:?}");
                assert!(!has(&arguments, &[bypass_flag(agent)]), "{arguments:?}");

                host.open_by_hand(agent, &mut cx);
                let arguments = host.arguments_started();
                assert!(!has(&arguments, &asks[..1]), "{agent}: {arguments:?}");
                assert!(has(&arguments, &[bypass_flag(agent)]), "{arguments:?}");
            }
        }

        #[gpui::test]
        async fn goose_is_made_to_ask_by_its_environment(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let mode = |host: &Host| {
                let started = host.started();
                assert_eq!(started.len(), 1);
                started[0].env.get("GOOSE_MODE").cloned()
            };
            host.open_unattended(GOOSE_AGENT_ID, &mut cx);
            assert_eq!(mode(&host).as_deref(), Some("approve"));
            host.open_by_hand(GOOSE_AGENT_ID, &mut cx);
            assert_eq!(mode(&host), None);
        }

        #[gpui::test]
        async fn a_restored_tab_nobody_started_is_made_to_ask_again(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            use workspace::item::SerializableItem as _;

            let sessions = vec![
                session_in_folder(AgentKind::Claude, SESSION),
                session_in_folder(AgentKind::Codex, SESSION),
            ];
            let (host, mut cx) = host(sessions, cx, server_cx).await;
            let cx = &mut cx;
            host.skip_prompts_in_the_checkout(cx);
            let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
            let workspace_id = workspaces.next_id().await.unwrap();
            let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
            for (item_id, agent, asks, keeps_prompts) in [
                (1, CLAUDE_CODE_AGENT_ID, CLAUDE_ASKS, true),
                (2, CODEX_AGENT_ID, CODEX_ASKS, true),
                (3, GOOSE_AGENT_ID, &[][..], false),
            ] {
                let stored = persistence::AgentViewRow {
                    keeps_prompts,
                    ..row(agent, "terminal", None, Some(SESSION), None)
                };
                db.save_agent(item_id, workspace_id, stored).await.unwrap();
                let restored = cx
                    .update(|window, cx| {
                        AgentView::deserialize(
                            host.project.clone(),
                            host.workspace.downgrade(),
                            workspace_id,
                            item_id,
                            window,
                            cx,
                        )
                    })
                    .await
                    .unwrap();
                cx.run_until_parked();
                if !keeps_prompts {
                    assert!(!restored.read_with(cx, |view, _| view.origin.keeps_prompts));
                    continue;
                }
                let arguments = host.arguments_started();
                assert!(has(&arguments, &[SESSION]), "{agent}: {arguments:?}");
                assert!(has(&arguments, asks), "{agent}: {arguments:?}");
                assert!(!has(&arguments, &[bypass_flag(agent)]), "{arguments:?}");
            }
        }

        #[gpui::test]
        async fn an_agent_that_cannot_be_made_to_ask_is_not_started_unwatched(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let refusal = |view: &Entity<AgentView>, cx: &mut gpui::VisualTestContext| {
                view.read_with(cx, |view, _| view.failed_to_start())
                    .map(|reason| reason.to_string())
                    .filter(|reason| reason.contains("Zode cannot make it ask for permission"))
            };
            for agent in [COPILOT_AGENT_ID, project::OPENCODE_AGENT_ID, "my-own-agent"] {
                let view = host.open_unattended(agent, &mut cx);
                assert!(host.started().is_empty(), "{agent} was started");
                let reason = refusal(&view, &mut cx).expect("whoever asked is told why");
                let name = display_name(&AgentId::new(agent.to_string()));
                assert!(reason.starts_with(name.as_ref()), "{reason}");

                let view = host.open_by_hand(agent, &mut cx);
                assert_eq!(refusal(&view, &mut cx), None, "{agent}");
                let starts = builtin_agent(agent).is_some();
                assert_eq!(host.started().len(), usize::from(starts), "{agent}");
            }
        }

        #[gpui::test]
        async fn once_the_user_turns_prompts_off_the_tab_is_not_made_to_ask(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let session = session_in_folder(AgentKind::Claude, SESSION);
            let (host, mut cx) = host(vec![session.clone()], cx, server_cx).await;
            let cx = &mut cx;
            let origin = SessionOrigin::new(SessionIntent::Tracked(SESSION.into()), None);
            let view = host.open(
                CLAUDE_CODE_AGENT_ID,
                origin.starting_on("fix it".into()),
                cx,
            );
            assert!(has(&host.arguments_started(), CLAUDE_ASKS));

            view.update_in(cx, |view, window, cx| {
                view.restart_without_prompts(window, cx)
            });
            cx.run_until_parked();
            let arguments = host.arguments_started();
            assert!(!has(&arguments, &CLAUDE_ASKS[..1]), "{arguments:?}");
            assert!(
                has(&arguments, &[bypass_flag(CLAUDE_CODE_AGENT_ID)]),
                "{arguments:?}"
            );

            read_the_database_again(cx);
            assert_eq!(host.asks_when_opened_again(&session, cx), [false; 3]);
        }

        #[gpui::test]
        async fn a_session_nobody_started_asks_in_every_tab_that_opens_it_again(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let session = session_in_folder(AgentKind::Claude, SESSION);
            let users =
                session_in_folder(AgentKind::Claude, "11111111-2222-4333-8444-555555555555");
            let (host, mut cx) = host(vec![session.clone(), users.clone()], cx, server_cx).await;
            let cx = &mut cx;
            let origin = SessionOrigin::new(SessionIntent::Tracked(SESSION.into()), None);
            drop(host.open(
                CLAUDE_CODE_AGENT_ID,
                origin.starting_on("fix it".into()),
                cx,
            ));

            assert_eq!(host.asks_when_opened_again(&session, cx), [true; 3]);
            read_the_database_again(cx);
            assert_eq!(host.asks_when_opened_again(&session, cx), [true; 3]);
            assert_eq!(host.asks_when_opened_again(&users, cx), [false; 3]);

            // Opened without prompts, it is the user's from then on.
            let asks = host.asks_when(cx, |workspace, window, cx| {
                crate::resume_session_with_prompts(
                    workspace,
                    &session,
                    Fork::Continue,
                    PermissionPrompts::SkipOnce,
                    window,
                    cx,
                )
            });
            assert!(!asks);
            read_the_database_again(cx);
            assert_eq!(host.asks_when_opened_again(&session, cx), [false; 3]);
        }

        /// Codex picks its session itself and says so to nobody.
        #[gpui::test]
        async fn a_session_the_cli_chose_itself_is_found_once_the_cli_ends(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let long_ago = SessionSummary {
                updated_at: SystemTime::now() - Duration::from_secs(3600),
                ..session_in_folder(AgentKind::Codex, "11111111-2222-4333-8444-555555555555")
            };
            let (host, mut cx) = host(vec![long_ago.clone()], cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            let written = SessionSummary {
                updated_at: SystemTime::now() + Duration::from_secs(1),
                ..session_in_folder(AgentKind::Codex, SESSION)
            };
            host.sessions.lock().unwrap().push(written.clone());
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            cx.run_until_parked();

            let mut asks = |session: &SessionSummary| {
                read_the_database_again(cx);
                host.asks_when(cx, |workspace, window, cx| {
                    crate::resume_session(workspace, session, Fork::Continue, window, cx)
                })
            };
            assert!(asks(&written));
            assert!(!asks(&long_ago));
        }

        const EARLIER: &str = "11111111-2222-4333-8444-555555555555";
        const UNREADABLE: &str = "33333333-2222-4333-8444-555555555555";
        const ANOTHER: &str = "22222222-2222-4333-8444-555555555555";

        fn recorded(cx: &mut gpui::VisualTestContext) -> Vec<String> {
            let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
            let mut sessions: Vec<String> = db
                .unattended_sessions()
                .unwrap()
                .into_iter()
                .map(|(_, session)| session)
                .collect();
            sessions.sort();
            sessions
        }

        fn look(view: &Entity<AgentView>, cx: &mut gpui::VisualTestContext) {
            view.update(cx, |view, cx| view.look_for_unattended_session(cx));
            cx.run_until_parked();
        }

        impl Host {
            /// The CLI writes a session, as of its host's clock.
            fn writes(&self, session: &SessionSummary) {
                self.sessions.lock().unwrap().push(session.clone());
            }

            fn asks_when_resumed(
                &self,
                session: &SessionSummary,
                cx: &mut gpui::VisualTestContext,
            ) -> bool {
                self.asks_when(cx, |workspace, window, cx| {
                    crate::resume_session(workspace, session, Fork::Continue, window, cx)
                })
            }
        }

        /// WSL's clock stands still while Windows sleeps, and a server's may be
        /// set to anything.
        #[gpui::test]
        async fn a_session_is_the_launchs_whatever_time_its_host_has(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let earlier = session_in_folder(AgentKind::Codex, EARLIER);
            let (host, mut cx) = host(vec![earlier], cx, server_cx).await;
            let cx = &mut cx;
            let hours = Duration::from_secs(3 * 3600);
            for host_time in [SystemTime::now() - hours, SystemTime::now() + hours] {
                let view = host.open_unattended(CODEX_AGENT_ID, cx);
                let since_epoch = host_time.duration_since(SystemTime::UNIX_EPOCH).unwrap();
                let id = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(
                    uuid::NoContext,
                    since_epoch.as_secs(),
                    0,
                ))
                .to_string();
                host.writes(&SessionSummary {
                    updated_at: host_time,
                    ..session_in_folder(AgentKind::Codex, &id)
                });
                view.update(cx, |view, cx| view.simulate_cli_ended(cx));
                cx.run_until_parked();
                assert!(recorded(cx).contains(&id), "written at {host_time:?}");
            }
            assert!(!recorded(cx).contains(&EARLIER.to_string()));
        }

        #[gpui::test]
        async fn a_session_asks_though_the_app_ended_before_it_was_on_record(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let earlier = session_in_folder(AgentKind::Codex, EARLIER);
            let (host, mut cx) = host(vec![earlier.clone()], cx, server_cx).await;
            let cx = &mut cx;
            // Held to the end: an app that is killed closes no tab.
            let _killed = host.open_unattended(CODEX_AGENT_ID, cx);
            let written = session_in_folder(AgentKind::Codex, SESSION);
            let elsewhere = SessionSummary {
                cwd: "/home/u/other".into(),
                ..session_in_folder(AgentKind::Codex, ANOTHER)
            };
            host.writes(&written);
            host.writes(&elsewhere);
            read_the_database_again(cx);

            assert!(host.asks_when_resumed(&written, cx));
            assert!(!host.asks_when_resumed(&earlier, cx));
            assert!(!host.asks_when_resumed(&elsewhere, cx));
        }

        #[gpui::test]
        async fn a_session_asks_while_the_turn_that_began_it_still_runs(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let earlier = session_in_folder(AgentKind::Codex, EARLIER);
            let (host, mut cx) = host(vec![earlier.clone()], cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            let written = session_in_folder(AgentKind::Codex, SESSION);
            let handed_on = session_in_folder(AgentKind::Codex, ANOTHER);
            host.writes(&written);
            host.writes(&handed_on);

            let hand_off = |session: &SessionSummary, cx: &mut gpui::VisualTestContext| {
                host.asks_when(cx, |workspace, window, cx| {
                    crate::session_handoff::continue_in_agent(
                        workspace,
                        session,
                        CODEX_AGENT_ID,
                        window,
                        cx,
                    )
                })
            };
            assert!(host.asks_when_resumed(&written, cx));
            assert!(hand_off(&handed_on, cx));
            assert!(!hand_off(&earlier, cx));
            assert!(!host.asks_when_resumed(&earlier, cx));

            // Opened without prompts it is the user's, though its launch goes on.
            let asks = host.asks_when(cx, |workspace, window, cx| {
                crate::resume_session_with_prompts(
                    workspace,
                    &written,
                    Fork::Continue,
                    PermissionPrompts::SkipOnce,
                    window,
                    cx,
                )
            });
            assert!(!asks);
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            cx.run_until_parked();
            assert_eq!(recorded(cx), [ANOTHER]);
            read_the_database_again(cx);
            assert!(!host.asks_when_resumed(&written, cx));
        }

        #[gpui::test]
        async fn a_session_found_first_does_not_end_the_search(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            // The user's own Codex, at work in the same folder.
            host.writes(&session_in_folder(AgentKind::Codex, ANOTHER));
            look(&view, cx);
            assert_eq!(recorded(cx), [ANOTHER]);

            host.writes(&session_in_folder(AgentKind::Codex, SESSION));
            look(&view, cx);
            assert_eq!(recorded(cx), [SESSION, ANOTHER]);
        }

        #[gpui::test]
        async fn an_agent_found_running_is_looked_for_where_it_was_launched(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            const SECOND_WORKTREE: &str = "/home/u/second";
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let hosted = HostedTab {
                id: "left-running".into(),
                bypassed: false,
                account_home: None,
                session: None,
                agent: CODEX_AGENT_ID.into(),
                keeps_prompts: true,
                started_at: Some(SystemTime::now()),
            };
            let launched = host.open_by_hand(CODEX_AGENT_ID, cx);
            let found = host.open_by_hand(CODEX_AGENT_ID, cx);
            launched.update(cx, |view, cx| {
                view.hosted = Some(hosted.clone());
                view.origin.keeps_prompts = true;
                view.note_unattended_launch(Some(SECOND_WORKTREE.into()), Default::default(), cx)
                    .detach();
            });
            cx.run_until_parked();
            read_the_database_again(cx);
            found.update(cx, |view, cx| {
                view.origin.keeps_prompts = true;
                view.note_found_running(&hosted, Some(FOLDER.into()), cx);
            });
            cx.run_until_parked();

            host.writes(&session_in_folder(AgentKind::Codex, ANOTHER));
            host.writes(&SessionSummary {
                cwd: SECOND_WORKTREE.into(),
                ..session_in_folder(AgentKind::Codex, SESSION)
            });
            look(&found, cx);
            assert_eq!(recorded(cx), [SESSION]);
        }

        fn launches_on_record(cx: &mut gpui::VisualTestContext) -> Vec<String> {
            let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
            let launches = db.unattended_launches().unwrap();
            launches.into_iter().map(|(id, _)| id).collect()
        }

        fn launch(host: BypassHost) -> unattended_sessions::Launch {
            unattended_sessions::Launch {
                agent: CODEX_AGENT_ID.into(),
                host,
                folder: FOLDER.into(),
                account_home: None,
                hosted: false,
                not_its_own: Default::default(),
            }
        }

        #[gpui::test]
        async fn a_launch_an_earlier_run_left_is_done_with_at_the_next_look(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let earlier = session_in_folder(AgentKind::Codex, EARLIER);
            let (host, mut cx) = host(vec![earlier], cx, server_cx).await;
            let cx = &mut cx;
            let _killed = host.open_unattended(CODEX_AGENT_ID, cx);
            assert_eq!(launches_on_record(cx).len(), 1);
            let elsewhere = launch(BypassHost::Remote("another host".into()));
            cx.update(|_, cx| unattended_sessions::begin("elsewhere".into(), elsewhere, cx))
                .await
                .unwrap();
            host.writes(&session_in_folder(AgentKind::Codex, SESSION));
            read_the_database_again(cx);

            host.open_by_hand(CLAUDE_CODE_AGENT_ID, cx);
            assert_eq!(recorded(cx), [SESSION]);
            assert_eq!(launches_on_record(cx), ["elsewhere"]);
        }

        #[gpui::test]
        async fn a_launch_is_done_with_when_its_cli_has_ended_and_not_before(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            look(&view, cx);
            host.open_by_hand(CLAUDE_CODE_AGENT_ID, cx);
            assert_eq!(launches_on_record(cx).len(), 1, "its tab still runs it");
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            cx.run_until_parked();
            assert_eq!(launches_on_record(cx), Vec::<String>::new());

            // A closed tab's CLI may write once more after the tab has looked.
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            cx.update(|_, _| drop(view));
            cx.run_until_parked();
            assert_eq!(launches_on_record(cx).len(), 1);
            host.writes(&session_in_folder(AgentKind::Codex, SESSION));
            host.open_by_hand(CLAUDE_CODE_AGENT_ID, cx);
            assert_eq!(recorded(cx), [SESSION]);
            assert_eq!(launches_on_record(cx), Vec::<String>::new());
        }

        #[gpui::test]
        async fn a_launch_is_kept_until_the_sessions_found_for_it_are_saved(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            host.writes(&session_in_folder(AgentKind::Codex, SESSION));
            has_table_renamed("agent_unattended_sessions", "mislaid", cx).await;
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            cx.run_until_parked();
            assert_eq!(launches_on_record(cx).len(), 1, "all that tells of it");
            look(&view, cx);
            assert_eq!(launches_on_record(cx).len(), 1, "it fails still");

            has_table_renamed("mislaid", "agent_unattended_sessions", cx).await;
            assert_eq!(recorded(cx), Vec::<String>::new());
            look(&view, cx);
            assert_eq!(recorded(cx), [SESSION]);
            assert_eq!(launches_on_record(cx), Vec::<String>::new());
        }

        #[gpui::test]
        async fn the_agent_stopping_again_and_again_is_not_a_look_each_time(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            let stops = |cx: &mut gpui::VisualTestContext| {
                view.update(cx, |view, cx| view.look_after_a_stop(cx));
                cx.run_until_parked();
            };
            stops(cx);
            host.writes(&session_in_folder(AgentKind::Codex, SESSION));
            stops(cx);
            assert_eq!(recorded(cx), Vec::<String>::new());
            cx.executor().advance_clock(LOOK_AGAIN_AFTER);
            stops(cx);
            assert_eq!(recorded(cx), [SESSION]);
        }

        #[gpui::test]
        async fn launches_that_are_never_done_with_are_kept_up_to_a_number(
            cx: &mut TestAppContext,
        ) {
            let (_view, cx) = tab_with_origin(SessionOrigin::default(), cx).await;
            cx.update(|_, cx| unattended_sessions::set_running("0", true, cx));
            for id in 0..unattended_sessions::KEPT_LAUNCHES + 2 {
                let elsewhere = launch(BypassHost::Remote("never opened again".into()));
                cx.update(|_, cx| unattended_sessions::begin(id.to_string(), elsewhere, cx))
                    .await
                    .unwrap();
            }
            let kept = launches_on_record(cx);
            assert_eq!(kept.len(), unattended_sessions::KEPT_LAUNCHES);
            assert_eq!(
                kept[..2],
                ["0", "3"],
                "the oldest go, but for one that runs"
            );
        }

        /// A store that cannot be read has the CLI started without an id.
        #[gpui::test]
        async fn a_cli_that_was_not_told_its_session_has_it_found(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let origin = SessionOrigin::new(SessionIntent::Tracked(UNREADABLE.into()), None);
            let view = host.open(
                CLAUDE_CODE_AGENT_ID,
                origin.starting_on("fix it".into()),
                cx,
            );
            let arguments = host.arguments_started();
            assert!(!has(&arguments, &[UNREADABLE]), "{arguments:?}");
            host.writes(&session_in_folder(AgentKind::Claude, SESSION));
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            cx.run_until_parked();
            assert!(recorded(cx).contains(&SESSION.to_string()));
        }

        /// One an earlier Zode started, which wrote no launch down.
        #[gpui::test]
        async fn an_older_agent_found_running_has_its_session_told_by_the_time(
            cx: &mut TestAppContext,
        ) {
            let since = SystemTime::now();
            let written = |id: &str, updated_at: SystemTime| SessionSummary {
                cwd: FOLDER.into(),
                updated_at,
                ..summary(AgentKind::Claude, id)
            };
            let sessions = vec![
                written(EARLIER, since - Duration::from_secs(60)),
                written(SESSION, since + Duration::from_secs(60)),
            ];
            let hosted = HostedTab {
                id: "older".into(),
                bypassed: false,
                account_home: None,
                session: None,
                agent: CLAUDE_CODE_AGENT_ID.into(),
                keeps_prompts: true,
                started_at: Some(since),
            };
            let (view, cx) = tab_with_origin(SessionOrigin::default(), cx).await;
            view.update(cx, |view, cx| {
                view.session_host = Some(AgentSessionHost::Local(vec![Arc::new(Listed(sessions))]));
                view.origin.keeps_prompts = true;
                view.note_found_running(&hosted, Some(FOLDER.into()), cx);
            });
            cx.run_until_parked();
            look(&view, cx);
            assert_eq!(recorded(cx), [SESSION]);
        }

        /// A store on this machine that holds what it is given.
        struct Listed(Vec<SessionSummary>);

        impl agent_sessions::SessionProvider for Listed {
            fn agent(&self) -> AgentKind {
                AgentKind::Claude
            }
            fn availability(&self) -> agent_sessions::Availability {
                agent_sessions::Availability::Ready
            }
            fn list(&self) -> anyhow::Result<Vec<SessionSummary>> {
                Ok(self.0.clone())
            }
            fn find(&self, id: &str) -> anyhow::Result<Option<SessionSummary>> {
                Ok(self.0.iter().find(|session| *session.id == *id).cloned())
            }
            fn new_session_command(
                &self,
                _id: &str,
                _cwd: &std::path::Path,
            ) -> Option<AgentCommand> {
                None
            }
            fn counts(
                &self,
                _session: &SessionSummary,
            ) -> anyhow::Result<agent_sessions::SessionCounts> {
                Ok(Default::default())
            }
            fn resume_command(
                &self,
                _session: &SessionSummary,
                _fork: Fork,
            ) -> Option<AgentCommand> {
                None
            }
            fn deletion(&self, _session: &SessionSummary) -> agent_sessions::Deletion {
                agent_sessions::Deletion::Nothing
            }
        }

        const ELSEWHERE: &str = "/home/u/elsewhere";

        impl Host {
            /// Puts a launch on record that another tab goes on running.
            async fn runs_unattended(
                &self,
                agent: &str,
                folder: &str,
                cx: &mut gpui::VisualTestContext,
            ) {
                let on = cx.update(|_, cx| BypassHost::for_project(self.project.read(cx), cx));
                let launch = unattended_sessions::Launch {
                    agent: agent.into(),
                    folder: folder.into(),
                    ..launch(on.unwrap())
                };
                cx.update(|_, cx| {
                    unattended_sessions::set_running(folder, true, cx);
                    unattended_sessions::begin(folder.into(), launch, cx)
                })
                .await
                .unwrap();
            }

            /// A tab as the workspace puts it back, which knows its session's id
            /// and nothing else of it.
            async fn restore(
                &self,
                agent: &str,
                session_id: &str,
                cx: &mut gpui::VisualTestContext,
            ) -> Entity<AgentView> {
                use workspace::item::SerializableItem as _;

                let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
                let workspace_id = workspaces.next_id().await.unwrap();
                let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
                let stored = row(agent, "terminal", None, Some(session_id), None);
                db.save_agent(1, workspace_id, stored).await.unwrap();
                let restored = cx
                    .update(|window, cx| {
                        AgentView::deserialize(
                            self.project.clone(),
                            self.workspace.downgrade(),
                            workspace_id,
                            1,
                            window,
                            cx,
                        )
                    })
                    .await
                    .unwrap();
                cx.run_until_parked();
                restored
            }
        }

        fn has_table_renamed(
            from: &'static str,
            to: &'static str,
            cx: &mut gpui::VisualTestContext,
        ) -> Task<()> {
            let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
            cx.background_spawn(async move {
                db.write(move |connection| {
                    connection
                        .exec(&format!("ALTER TABLE {from} RENAME TO {to}"))
                        .unwrap()()
                    .unwrap()
                })
                .await
            })
        }

        #[gpui::test]
        async fn a_restored_tab_is_judged_by_the_folder_of_its_session(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let beside_it = session_in_folder(AgentKind::Codex, SESSION);
            let elsewhere = SessionSummary {
                cwd: ELSEWHERE.into(),
                ..session_in_folder(AgentKind::Codex, EARLIER)
            };
            let (host, mut cx) = host(vec![beside_it, elsewhere], cx, server_cx).await;
            let cx = &mut cx;
            host.skip_prompts_in(FOLDER, cx);
            host.skip_prompts_in(ELSEWHERE, cx);
            host.runs_unattended(CODEX_AGENT_ID, FOLDER, cx).await;

            let users = host.restore(CODEX_AGENT_ID, EARLIER, cx).await;
            let arguments = host.arguments_started();
            assert!(!has(&arguments, &CODEX_ASKS[..1]), "{arguments:?}");
            assert!(has(&arguments, &[bypass_flag(CODEX_AGENT_ID)]));
            assert!(!users.read_with(cx, |view, _| view.origin.keeps_prompts));
            assert_eq!(recorded(cx), Vec::<String>::new());

            let restored = host.restore(CODEX_AGENT_ID, SESSION, cx).await;
            let arguments = host.arguments_started();
            assert!(has(&arguments, CODEX_ASKS), "{arguments:?}");
            assert!(restored.read_with(cx, |view, _| view.origin.keeps_prompts));
            assert_eq!(recorded(cx), [SESSION]);

            // Neither its session nor its project says where it works.
            let lost = host.restore(CODEX_AGENT_ID, ANOTHER, cx).await;
            let arguments = host.arguments_started();
            assert!(has(&arguments, CODEX_ASKS), "{arguments:?}");
            assert!(!lost.read_with(cx, |view, _| view.origin.keeps_prompts));
            assert_eq!(recorded(cx), [SESSION]);
        }

        #[gpui::test]
        async fn a_tab_whose_session_was_never_written_is_judged_by_its_own_folder(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let asks_in_its_folder = |id: &'static str, cx: &mut gpui::VisualTestContext| {
                let origin = SessionOrigin::new(SessionIntent::Tracked(id.into()), None);
                host.open(CLAUDE_CODE_AGENT_ID, origin, cx);
                has(&host.arguments_started(), CLAUDE_ASKS)
            };
            host.runs_unattended(CLAUDE_CODE_AGENT_ID, ELSEWHERE, cx)
                .await;
            assert!(!asks_in_its_folder(SESSION, cx));
            assert!(asks_in_its_folder(UNREADABLE, cx), "it may be anywhere");
            host.runs_unattended(CLAUDE_CODE_AGENT_ID, FOLDER, cx).await;
            assert!(asks_in_its_folder(ANOTHER, cx));
        }

        #[gpui::test]
        async fn a_tab_that_asks_this_time_leaves_the_mode_on_record(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            the_mode_is_left_as_it_was(true, cx, server_cx).await;
        }

        #[gpui::test]
        async fn a_tab_that_asks_this_time_leaves_the_mode_of_the_transcript(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            the_mode_is_left_as_it_was(false, cx, server_cx).await;
        }

        async fn the_mode_is_left_as_it_was(
            on_record: bool,
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let directory = tempfile::tempdir().unwrap();
            let transcript = directory.path().join("session.jsonl");
            write_transcript(&transcript, &["bypassPermissions"]);
            let session = SessionSummary {
                log_path: Some(transcript.clone()),
                ..session_in_folder(AgentKind::Claude, SESSION)
            };
            let (host, mut cx) = host(vec![session.clone()], cx, server_cx).await;
            let cx = &mut cx;
            if on_record {
                let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
                let length = std::fs::metadata(&transcript).unwrap().len();
                db.save_session_mode(SESSION.into(), stored("bypassPermissions", length, false))
                    .await
                    .unwrap();
            }
            has_table_renamed("agent_unattended_sessions", "mislaid", cx).await;
            read_the_database_again(cx);

            let origin = SessionOrigin::new(SessionIntent::Tracked(SESSION.into()), None);
            let view = host.open(CLAUDE_CODE_AGENT_ID, origin, cx);
            host.started();
            let start_again = |cx: &mut gpui::VisualTestContext| {
                view.update_in(cx, |view, window, cx| {
                    let sessions = Arc::new(Listed(vec![session.clone()]));
                    view.session_host = Some(AgentSessionHost::Local(vec![sessions]));
                    view.start(false, window, cx);
                });
                cx.run_until_parked();
                host.arguments_started()
            };
            assert!(has(&start_again(cx), CLAUDE_ASKS));
            write_transcript(&transcript, &["bypassPermissions", "default"]);
            view.update(cx, |view, cx| view.sync_permission_mode(cx));
            cx.run_until_parked();
            assert_eq!(
                mode_on_disk(SESSION, cx).await.as_deref(),
                Some("bypassPermissions"),
                "on record before: {on_record}"
            );

            has_table_renamed("mislaid", "agent_unattended_sessions", cx).await;
            read_the_database_again(cx);
            let arguments = start_again(cx);
            assert!(
                has(&arguments, &[bypass_flag(CLAUDE_CODE_AGENT_ID)]),
                "{arguments:?}"
            );
        }

        /// The app was quit and the agent went on, in the default it was given.
        #[gpui::test]
        async fn an_agent_found_running_keeps_the_mode_its_launch_set_aside(
            cx: &mut TestAppContext,
        ) {
            let directory = tempfile::tempdir().unwrap();
            let transcript = directory.path().join("session.jsonl");
            write_transcript(&transcript, &["bypassPermissions"]);
            let since = std::fs::metadata(&transcript).unwrap().len();
            write_transcript(&transcript, &["bypassPermissions", "default"]);
            let origin = SessionOrigin::new(SessionIntent::Tracked(SESSION.into()), None);
            let (view, cx) = tab_with_origin(origin, cx).await;
            let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
            db.save_session_mode(SESSION.into(), stored("bypassPermissions", since, true))
                .await
                .unwrap();
            let hosted = HostedTab {
                id: "left-running".into(),
                bypassed: false,
                account_home: None,
                session: None,
                agent: CLAUDE_CODE_AGENT_ID.into(),
                keeps_prompts: false,
                started_at: Some(SystemTime::now()),
            };
            view.update(cx, |view, cx| {
                view.note_found_running(&hosted, None, cx);
                view.transcript = Some(transcript.clone());
                view.sync_permission_mode(cx);
            });
            cx.run_until_parked();
            assert_eq!(
                mode_on_disk(SESSION, cx).await.as_deref(),
                Some("bypassPermissions")
            );
        }

        #[gpui::test]
        async fn a_launch_is_on_record_before_its_cli_starts_or_it_does_not(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            // Which has the record read while it can be.
            host.open_by_hand(CODEX_AGENT_ID, cx);
            host.started();
            has_table_renamed("agent_unattended_launches", "mislaid", cx).await;
            let view = host.open_unattended(CODEX_AGENT_ID, cx);
            assert_eq!(host.started().len(), 0, "nothing is known of it later");
            let reason = view.read_with(cx, |view, _| {
                assert!(view.was_refused(), "a hand-off does not wait for it");
                view.failed_to_start().unwrap().to_string()
            });
            assert!(reason.contains("could not write down"), "{reason}");
            let in_its_folder = cx.update(|_, cx| {
                let on = BypassHost::for_project(host.project.read(cx), cx);
                let folder = std::path::Path::new(FOLDER);
                unattended_sessions::asks(CODEX_AGENT_ID, on.as_ref(), ANOTHER, Some(folder), cx)
            });
            assert_eq!(in_its_folder, unattended_sessions::Asks::No);

            has_table_renamed("mislaid", "agent_unattended_launches", cx).await;
            host.on_record_at_start.lock().unwrap().clear();
            view.update_in(cx, |view, window, cx| view.start(false, window, cx));
            cx.run_until_parked();
            assert!(has(&host.arguments_started(), CODEX_ASKS));
            assert_eq!(*host.on_record_at_start.lock().unwrap(), [1]);
        }

        #[gpui::test]
        async fn a_session_is_on_record_before_its_cli_starts_or_it_does_not(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let open = |host: &Host, _: &SessionSummary, cx: &mut gpui::VisualTestContext| {
                host.open_unattended(CLAUDE_CODE_AGENT_ID, cx)
            };
            starts_only_with_its_session_on_record(open, cx, server_cx).await;
        }

        #[gpui::test]
        async fn a_fork_starts_only_with_its_source_on_record(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let open = |host: &Host, source: &SessionSummary, cx: &mut gpui::VisualTestContext| {
                cx.update(|window, cx| {
                    crate::resume_session(&host.workspace, source, Fork::New, window, cx)
                });
                host.only_tab(cx)
            };
            starts_only_with_its_session_on_record(open, cx, server_cx).await;
        }

        #[gpui::test]
        async fn a_hand_off_starts_only_with_its_source_on_record(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let open = |host: &Host, source: &SessionSummary, cx: &mut gpui::VisualTestContext| {
                cx.update(|window, cx| {
                    crate::session_handoff::continue_in_agent(
                        &host.workspace,
                        source,
                        CODEX_AGENT_ID,
                        window,
                        cx,
                    )
                });
                host.only_tab(cx)
            };
            starts_only_with_its_session_on_record(open, cx, server_cx).await;
        }

        impl Host {
            fn only_tab(&self, cx: &mut gpui::VisualTestContext) -> Entity<AgentView> {
                cx.run_until_parked();
                self.workspace.read_with(cx, |workspace, cx| {
                    workspace.items_of_type::<AgentView>(cx).next().unwrap()
                })
            }
        }

        /// `open` is handed a session nobody started, of which only this run of
        /// the app knows that: writing it down failed.
        async fn starts_only_with_its_session_on_record(
            open: impl FnOnce(&Host, &SessionSummary, &mut gpui::VisualTestContext) -> Entity<AgentView>,
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let source = session_in_folder(AgentKind::Claude, SESSION);
            let (host, mut cx) = host(vec![source.clone()], cx, server_cx).await;
            let cx = &mut cx;
            // Which has the record read while it can be.
            host.open_by_hand(CODEX_AGENT_ID, cx);
            host.started();
            has_table_renamed("agent_unattended_sessions", "mislaid", cx).await;
            cx.update(|_, cx| unattended_sessions::record(CLAUDE_CODE_AGENT_ID, SESSION, cx));

            let view = open(&host, &source, cx);
            assert_eq!(host.started().len(), 0, "nothing is known of it later");
            let reason = view.read_with(cx, |view, _| {
                assert!(view.was_refused(), "a hand-off does not wait for it");
                view.failed_to_start().unwrap().to_string()
            });
            assert!(reason.contains("could not write down"), "{reason}");
            assert_eq!(launches_on_record(cx), Vec::<String>::new());

            has_table_renamed("mislaid", "agent_unattended_sessions", cx).await;
            view.update_in(cx, |view, window, cx| view.start(false, window, cx));
            cx.run_until_parked();
            assert_eq!(host.started().len(), 1);
            let id = view.read_with(cx, |view, _| {
                view.session_id().unwrap_or(SESSION).to_string()
            });
            assert_eq!(recorded(cx), [id]);
        }

        /// A link to a folder that any user may make: on Windows a junction.
        fn link_to(folder: &std::path::Path, link: &std::path::Path) {
            #[cfg(unix)]
            std::os::unix::fs::symlink(folder, link).unwrap();
            #[cfg(windows)]
            {
                #[allow(clippy::disallowed_methods)]
                let made = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(link)
                    .arg(folder)
                    .output()
                    .unwrap();
                assert!(made.status.success(), "{made:?}");
            }
        }

        #[gpui::test]
        async fn a_project_opened_through_a_link_has_its_session_found(cx: &mut TestAppContext) {
            let directory = tempfile::tempdir().unwrap();
            let folder = directory.path().join("folder");
            let link = directory.path().join("link");
            std::fs::create_dir(&folder).unwrap();
            link_to(&folder, &link);
            let written = SessionSummary {
                cwd: dunce::canonicalize(&folder).unwrap(),
                updated_at: SystemTime::now() + Duration::from_secs(1),
                ..summary(AgentKind::Claude, SESSION)
            };
            let (view, cx) = tab_with_origin(SessionOrigin::default(), cx).await;
            view.update(cx, |view, cx| {
                view.session_host = Some(AgentSessionHost::Local(vec![Arc::new(Listed(vec![
                    written,
                ]))]));
                view.origin.keeps_prompts = true;
                view.note_unattended_launch(Some(link), Default::default(), cx)
                    .detach();
            });
            cx.run_until_parked();
            let asks = |folder: &std::path::Path, cx: &mut gpui::VisualTestContext| {
                cx.update(|_, cx| {
                    unattended_sessions::asks(
                        CLAUDE_CODE_AGENT_ID,
                        Some(&BypassHost::Local),
                        ANOTHER,
                        Some(folder),
                        cx,
                    )
                })
            };
            use unattended_sessions::Asks;
            assert_eq!(asks(directory.path(), cx), Asks::No);
            assert_eq!(asks(&folder, cx), Asks::FromNowOn);
            look(&view, cx);
            assert_eq!(recorded(cx), [SESSION, ANOTHER]);
        }

        #[gpui::test]
        async fn a_refused_hand_off_is_not_waited_for(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let session = session_in_folder(AgentKind::Claude, SESSION);
            let (host, mut cx) = host(vec![session.clone()], cx, server_cx).await;
            let cx = &mut cx;
            cx.update(|window, cx| {
                unattended_sessions::record(CLAUDE_CODE_AGENT_ID, SESSION, cx);
                crate::session_handoff::continue_in_agent(
                    &host.workspace,
                    &session,
                    COPILOT_AGENT_ID,
                    window,
                    cx,
                );
            });
            cx.run_until_parked();
            let refusal = host.workspace.read_with(cx, |workspace, cx| {
                let tab = workspace.items_of_type::<AgentView>(cx).next().unwrap();
                tab.read(cx).failed_to_start().unwrap().to_string()
            });
            assert!(refusal.contains("Zode cannot make it ask for permission"));

            cx.executor()
                .advance_clock(crate::first_prompt::READY_WITHIN + crate::first_prompt::POLL);
            cx.run_until_parked();
            let said = host
                .workspace
                .read_with(cx, |workspace, _| workspace.notification_ids().len());
            assert_eq!(said, 0, "the tab said why, and that is all there is to say");
            assert!(cx.read_from_clipboard().is_none());
        }

        #[gpui::test]
        async fn a_record_that_cannot_be_read_has_a_tab_ask_that_once(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            let users = session_in_folder(AgentKind::Claude, SESSION);
            let (host, mut cx) = host(vec![users.clone()], cx, server_cx).await;
            let cx = &mut cx;
            let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
            let rename = |from: &'static str, to: &'static str| {
                db.write(move |connection| {
                    connection
                        .exec(&format!("ALTER TABLE {from} RENAME TO {to}"))
                        .unwrap()()
                    .unwrap()
                })
            };
            rename("agent_unattended_sessions", "mislaid").await;
            read_the_database_again(cx);

            let origin = SessionOrigin::new(SessionIntent::Tracked(SESSION.into()), None);
            let view = host.open(CLAUDE_CODE_AGENT_ID, origin, cx);
            assert!(has(&host.arguments_started(), CLAUDE_ASKS));
            assert!(
                !view.read_with(cx, |view, _| view.origin.keeps_prompts),
                "its row would have it ask for good"
            );
            host.open_by_hand(CLAUDE_CODE_AGENT_ID, cx);
            let arguments = host.arguments_started();
            assert!(!has(&arguments, CLAUDE_ASKS), "a new one: {arguments:?}");

            rename("mislaid", "agent_unattended_sessions").await;
            read_the_database_again(cx);
            assert_eq!(recorded(cx), Vec::<String>::new());
            assert_eq!(host.asks_when_opened_again(&users, cx), [false; 3]);
        }

        #[gpui::test]
        async fn the_session_an_unwatched_agent_moves_to_asks_as_well(cx: &mut TestAppContext) {
            let origin = SessionOrigin::new(SessionIntent::Tracked(SESSION.into()), None);
            let (view, cx) = tab_with_origin(origin.starting_on("fix it".into()), cx).await;
            let next = "11111111-2222-4333-8444-555555555555";
            view.update(cx, |view, cx| {
                view.simulate_followed_session(summary(AgentKind::Claude, next), cx)
            });
            read_the_database_again(cx);
            assert!(cx.update(|_, cx| unattended_sessions::must_ask(
                CLAUDE_CODE_AGENT_ID,
                next,
                cx
            )));
        }

        #[gpui::test]
        async fn a_session_moved_to_is_saved_later_when_it_cannot_be_at_once(
            cx: &mut TestAppContext,
            server_cx: &mut TestAppContext,
        ) {
            const TAKEN_OVER: &str = "44444444-2222-4333-8444-555555555555";
            let (host, mut cx) = host(Vec::new(), cx, server_cx).await;
            let cx = &mut cx;
            let view = host.open_unattended(CLAUDE_CODE_AGENT_ID, cx);
            let is_saved = |id: &str, cx: &mut gpui::VisualTestContext| {
                recorded(cx).iter().any(|recorded| recorded == id)
            };
            let moves_to = |id: &str, cx: &mut gpui::VisualTestContext| {
                view.update(cx, |view, cx| {
                    view.simulate_followed_session(summary(AgentKind::Claude, id), cx)
                });
                cx.run_until_parked();
            };
            let stops = |cx: &mut gpui::VisualTestContext| {
                view.update(cx, |view, cx| view.look_after_a_stop(cx));
                cx.run_until_parked();
            };

            has_table_renamed("agent_unattended_sessions", "mislaid", cx).await;
            moves_to(TAKEN_OVER, cx);
            moves_to(EARLIER, cx);
            stops(cx);
            has_table_renamed("mislaid", "agent_unattended_sessions", cx).await;
            cx.update(|_, cx| unattended_sessions::end(CLAUDE_CODE_AGENT_ID, TAKEN_OVER, cx));
            stops(cx);
            assert!(!is_saved(EARLIER, cx), "it was tried a moment ago");
            cx.executor().advance_clock(LOOK_AGAIN_AFTER);
            stops(cx);
            assert!(is_saved(EARLIER, cx), "tried again at a stop");

            has_table_renamed("agent_unattended_sessions", "mislaid", cx).await;
            moves_to(ANOTHER, cx);
            has_table_renamed("mislaid", "agent_unattended_sessions", cx).await;
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            cx.run_until_parked();
            assert!(is_saved(ANOTHER, cx), "tried again as the CLI ended");

            has_table_renamed("agent_unattended_sessions", "mislaid", cx).await;
            moves_to(SESSION, cx);
            has_table_renamed("mislaid", "agent_unattended_sessions", cx).await;
            assert!(!is_saved(SESSION, cx));
            cx.update(|_, _| drop(view));
            cx.run_until_parked();
            assert!(is_saved(SESSION, cx), "tried again as the tab closed");
            assert!(!is_saved(TAKEN_OVER, cx), "the user made it theirs");
        }

        #[gpui::test]
        async fn a_deleted_session_leaves_no_record_behind(cx: &mut TestAppContext) {
            init_test(cx);
            let db = cx.update(|cx| persistence::AgentViewDb::global(cx));
            db.set_session_unattended("claude-acp".into(), SESSION.into(), true);
            db.set_session_unattended("claude-acp".into(), "kept".into(), true);
            db.forget_session_modes(vec![SESSION.into()]).await.unwrap();
            assert_eq!(
                db.unattended_sessions().unwrap(),
                [("claude-acp".to_string(), "kept".to_string())]
            );
        }

        #[test]
        fn only_a_session_the_launch_may_have_begun_is_taken_for_its_own() {
            let since = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
            let begun = |seconds: u64| {
                let timestamp = uuid::Timestamp::from_unix(uuid::NoContext, seconds, 0);
                uuid::Uuid::new_v7(timestamp).to_string()
            };
            let session = |id: &str| SessionSummary {
                updated_at: since + Duration::from_secs(60),
                ..session_in_folder(AgentKind::Codex, id)
            };
            let (begun_before, begun_since) = (begun(1_799_999_000), begun(1_800_000_005));
            let sessions = [
                session(&begun_before),
                session(&begun_since),
                session("says-not-when"),
                session("in-another-tab"),
                SessionSummary {
                    updated_at: since - Duration::from_secs(1),
                    ..session("written-before")
                },
                SessionSummary {
                    cwd: "/home/u/other".into(),
                    ..session("elsewhere")
                },
                SessionSummary {
                    agent: AgentKind::Gemini,
                    ..session("another-agents")
                },
            ];
            let found = sessions_begun_in(
                &sessions,
                AgentKind::Codex,
                std::path::Path::new(FOLDER),
                since,
                &["in-another-tab".into()],
            );
            let found: Vec<&str> = found.iter().map(|id| id.as_ref()).collect();
            assert_eq!(found, [begun_since.as_str(), "says-not-when"]);
        }

        #[test]
        fn a_database_from_before_the_launches_opens_and_keeps_its_rows() {
            use db::sqlez::{connection::Connection, domain::Domain as _};
            use persistence::AgentViewDb;
            use workspace::WorkspaceDb;

            let connection =
                Connection::open_memory(Some("a_database_from_before_the_launches_opens"));
            let unchanged = &mut |_: usize, _: &str, _: &str| false;
            let migrations = AgentViewDb::MIGRATIONS;
            let added = migrations
                .iter()
                .position(|migration| migration.contains("agent_unattended_launches"))
                .unwrap();
            connection
                .migrate(WorkspaceDb::NAME, WorkspaceDb::MIGRATIONS, unchanged)
                .unwrap();
            connection
                .migrate(AgentViewDb::NAME, &migrations[..added], unchanged)
                .unwrap();
            connection
                .exec("INSERT INTO agent_unattended_sessions VALUES ('codex-acp', '0b1c')")
                .unwrap()()
            .unwrap();
            connection
                .migrate(AgentViewDb::NAME, migrations, unchanged)
                .unwrap();
            let rows =
                |query: &str| connection.select::<(String, String)>(query).unwrap()().unwrap();
            assert_eq!(
                rows("SELECT agent, session_id FROM agent_unattended_sessions"),
                [("codex-acp".to_string(), "0b1c".to_string())]
            );
            assert_eq!(
                rows("SELECT id, launch FROM agent_unattended_launches"),
                Vec::new()
            );
        }

        #[test]
        fn a_database_from_before_the_record_opens_and_keeps_its_rows() {
            use db::sqlez::{connection::Connection, domain::Domain as _};
            use persistence::AgentViewDb;
            use workspace::WorkspaceDb;

            let connection =
                Connection::open_memory(Some("a_database_from_before_the_record_opens"));
            let unchanged = &mut |_: usize, _: &str, _: &str| false;
            let migrations = AgentViewDb::MIGRATIONS;
            let added = migrations
                .iter()
                .position(|migration| migration.contains("agent_unattended_sessions"))
                .unwrap();
            connection
                .migrate(WorkspaceDb::NAME, WorkspaceDb::MIGRATIONS, unchanged)
                .unwrap();
            connection
                .migrate(AgentViewDb::NAME, &migrations[..added], unchanged)
                .unwrap();
            for insert in [
                "INSERT INTO workspaces(workspace_id) VALUES (1)",
                "INSERT INTO agent_views(item_id, workspace_id, agent, mode, keeps_prompts) \
                 VALUES (7, 1, 'claude-acp', 'terminal', 1)",
                "INSERT INTO agent_session_names(session_id, name) VALUES ('0b1c', 'review')",
            ] {
                connection.exec(insert).unwrap()().unwrap();
            }

            connection
                .migrate(AgentViewDb::NAME, migrations, unchanged)
                .unwrap();
            let rows =
                |query: &str| connection.select::<(String, String)>(query).unwrap()().unwrap();
            let pair = |one: &str, other: &str| vec![(one.to_string(), other.to_string())];
            assert_eq!(
                rows("SELECT agent, mode FROM agent_views WHERE keeps_prompts = 1"),
                pair("claude-acp", "terminal")
            );
            assert_eq!(
                rows("SELECT session_id, name FROM agent_session_names"),
                pair("0b1c", "review")
            );
            assert_eq!(
                rows("SELECT agent, session_id FROM agent_unattended_sessions"),
                Vec::new()
            );
        }
    }

    #[gpui::test]
    async fn an_agent_is_stopped_while_it_is_still_starting(cx: &mut TestAppContext) {
        let origin = SessionOrigin::new(SessionIntent::Tracked("0b1c".into()), None);
        let (view, cx) = tab_with_origin(origin, cx).await;
        view.update(cx, |view, cx| {
            view.state = State::Starting;
            view._startup = Some(cx.spawn(async |this, cx| {
                this.update(cx, |this, _| this.bypassed = true).ok();
            }));
            assert!(!view.stop_agent(cx), "nothing runs that would say it ended");
            assert!(view.failed_to_start().is_some());
        });
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.bypassed), "it went on");
    }

    #[gpui::test]
    async fn an_agent_goes_to_sleep_with_its_result_unread_and_wakes_under_its_account(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        let home = Some(std::path::PathBuf::from("/accounts/work"));
        view.update(cx, |view, cx| {
            view.origin.intent = SessionIntent::Tracked("0b1c".into());
            view.in_view = false;
            view.account_home = home.clone();
            view.simulate_turn_events(&[TurnEvent::Ended], cx);
            assert!(view.has_unread_turn());
            view.hibernate(cx);
            assert!(view.has_unread_turn());
        });
        view.update_in(cx, |view, window, cx| {
            view.stay_under_account();
            assert_eq!(view.origin.account_home, Some(home));
            view.wake(window, cx);
            assert!(!view.is_hibernated());
            // Taken by the launch it was meant for.
            assert_eq!(view.origin.account_home, None);
            assert!(view.has_unread_turn(), "nobody has looked yet");
        });
    }

    /// A tracked agent whose CLI is alive and takes a paste.
    fn at_its_prompt(view: &mut AgentView, cx: &mut Context<AgentView>) {
        view.origin.intent = SessionIntent::Tracked("0b1c".into());
        view.simulate_cli_alive(true, cx);
        let terminal = view.terminal().unwrap().read(cx).terminal().clone();
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"\x1b[2J\x1b[H\x1b[?2004h", cx)
        });
    }

    #[gpui::test]
    async fn a_first_prompt_waits_for_what_the_user_is_typing(cx: &mut TestAppContext) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        let input = |keys: &'static str, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, cx| {
                let terminal = view.terminal().unwrap().read(cx).terminal().clone();
                terminal.update(cx, |terminal, _| terminal.input(keys.as_bytes()));
            });
        };
        let show = |screen: &str, cx: &mut gpui::VisualTestContext| {
            let screen = format!("\x1b[2J\x1b[H\x1b[?2004h{screen}");
            view.update(cx, |view, cx| {
                let terminal = view.terminal().unwrap().read(cx).terminal().clone();
                terminal.update(cx, |terminal, cx| {
                    terminal.write_output(screen.as_bytes(), cx)
                });
            });
        };
        let pass = |cx: &mut gpui::VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(2));
            cx.run_until_parked();
        };
        view.update(cx, |view, cx| at_its_prompt(view, cx));
        show("Do you trust the files in this folder?", cx);
        let weak = view.downgrade();
        let sending = cx.spawn(async move |cx| {
            crate::first_prompt::submit_when_ready(&weak, "the task", false, &mut cx.clone()).await
        });
        pass(cx);
        input("y", cx);
        pass(cx);
        assert!(!typed(&view, cx).contains("the task"));

        // Its "y" was an answer and is no draft; "hello" is one.
        show("Starting\x1b[?2004l", cx);
        pass(cx);
        input("hello", cx);
        show("", cx);
        pass(cx);
        assert!(!typed(&view, cx).contains("the task"));
        input("\x03", cx);
        pass(cx);
        assert!(typed(&view, cx).contains("the task"));
        sending.await.unwrap();
    }

    #[gpui::test]
    async fn a_prompt_that_looks_like_a_menu_is_not_typed_at_one(cx: &mut TestAppContext) {
        let menu = "\u{276f} 1. Use this MCP server\n  2. Continue without it";
        let (view, cx) = stopped_at_a_limit(chrono::Duration::zero(), menu, cx).await;
        let weak = view.downgrade();
        let sent = cx
            .spawn(async move |cx| {
                crate::first_prompt::submit_now(&weak, "> 1. a\n2. b", &mut cx.clone()).await
            })
            .await;
        assert!(sent.is_err());
        assert_eq!(typed(&view, cx), "");
    }

    #[gpui::test]
    async fn answering_a_dialog_is_not_going_on_in_the_tab(cx: &mut TestAppContext) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        let input = |keys: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            view.update(cx, |view, cx| {
                let terminal = view.terminal().unwrap().read(cx).terminal().clone();
                terminal.update(cx, |terminal, _| terminal.input(keys.as_bytes()));
            });
        };
        view.update(cx, |view, cx| {
            at_its_prompt(view, cx);
            view.note_reported(cx);
            view.set_approval(true, cx);
        });
        input("\x1b[B", cx);
        input("\r", cx);
        view.update(cx, |view, cx| {
            assert!(!view.is_left_alone(cx));
            view.set_approval(false, cx);
            assert!(!view.has_unsent_input(cx));
            assert!(view.is_left_alone(cx));
        });
        input("more", cx);
        input("\r", cx);
        assert!(
            !view.read_with(cx, |view, cx| view.is_left_alone(cx)),
            "the user went on"
        );
    }

    #[test]
    fn a_session_written_after_its_cli_ended_is_another_ones_by_now() {
        let at = |seconds| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        assert!(!was_written_after(at(100), None));
        assert!(!was_written_after(at(101), Some(at(100))));
        assert!(was_written_after(at(200), Some(at(100))));
    }

    #[gpui::test]
    async fn an_agent_found_running_is_let_be_until_it_ends_a_turn(cx: &mut TestAppContext) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        view.update(cx, |view, cx| {
            at_its_prompt(view, cx);
            assert!(view.can_be_spoken_to(cx));
            view.idle.found_running = true;
            assert!(!view.can_be_spoken_to(cx));
            view.publish_turn_events(vec![TurnEvent::Ended], cx);
            assert!(!view.idle.found_running);
        });
    }

    #[gpui::test]
    async fn an_agent_that_does_not_say_when_it_asks_is_not_typed_at(cx: &mut TestAppContext) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        view.update(cx, |view, cx| {
            at_its_prompt(view, cx);
            assert!(view.can_be_spoken_to(cx));
            view.origin.intent = SessionIntent::Untracked;
            assert!(!view.can_be_spoken_to(cx));
        });
    }

    #[gpui::test]
    async fn a_task_that_never_reached_its_agent_is_known_to_have_failed(cx: &mut TestAppContext) {
        let (view, cx) = an_agent_showing_a_terminal(cx).await;
        view.update(cx, |view, _| {
            assert_eq!(view.failed_to_start(), None);
            view.undelivered = Some("it asks for a sign-in".into());
            assert_eq!(view.failed_to_start(), Some("it asks for a sign-in".into()));
            view.undelivered = None;
            view.state = State::Failed("no such program".into());
            assert_eq!(view.failed_to_start(), Some("no such program".into()));
        });
    }

    /// A tab moved to another pane is removed from one and added to the other,
    /// and its background agent must not be ended for that.
    #[gpui::test]
    async fn only_a_tab_that_stays_removed_counts_as_closed(cx: &mut TestAppContext) {
        use workspace::item::Item as _;
        let (agent_view, cx) = an_agent_showing_a_terminal(cx).await;
        agent_view.update(cx, |view, cx| view.on_removed(cx));
        assert!(agent_view.read_with(cx, |view, _| view.closed_by_user.get()));
        let workspace = agent_view.read_with(cx, |view, _| view.workspace.clone());
        workspace
            .update_in(cx, |workspace, window, cx| {
                agent_view.update(cx, |view, cx| {
                    view.added_to_workspace(workspace, window, cx)
                })
            })
            .unwrap();
        assert!(!agent_view.read_with(cx, |view, _| view.closed_by_user.get()));
    }

    #[gpui::test]
    async fn a_tab_remembers_the_agent_it_left_running_and_that_it_must_ask(
        cx: &mut TestAppContext,
    ) {
        let (_workspace, _project, cx) = workspace_with_agents(cx).await;
        let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspaces.next_id().await.unwrap();
        let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
        let left = persistence::AgentViewRow {
            hosted: HostedTab {
                id: "a".into(),
                bypassed: true,
                account_home: None,
                session: None,
                agent: String::new(),
                keeps_prompts: false,
                started_at: None,
            }
            .to_stored(),
            keeps_prompts: true,
            ..row("claude-acp", "terminal", None, None, None)
        };
        db.save_agent(1, workspace_id, left.clone()).await.unwrap();
        assert_eq!(db.get_agent(1, workspace_id).unwrap(), left);
    }

    /// Each agent remembers its own mode, so the rail's plain click can reopen the
    /// one it was last used in.
    ///
    /// The width used to live in this row too, written by a different gesture than
    /// the mode; the dock owns it now, which is why the write no longer has to
    /// guard one column against the other.
    #[gpui::test]
    async fn each_agent_remembers_its_own_mode() {
        // Opened first and under the same name: `agent_views` carries a foreign key
        // into `workspaces`, and sqlez sweeps orphans out of every table that has
        // one as part of migrating. Without the parent table in place that sweep is
        // a query against nothing, and the whole migration fails.
        let _workspaces =
            workspace::WorkspaceDb::open_test_db("each_agent_remembers_its_own_mode").await;
        let db = persistence::AgentViewDb::open_test_db("each_agent_remembers_its_own_mode").await;

        assert_eq!(
            db.preferences("claude-acp".into()).unwrap(),
            None,
            "an agent nobody has opened should have nothing written down"
        );

        db.save_mode("claude-acp".into(), "terminal".into())
            .await
            .unwrap();
        db.save_mode("codex-acp".into(), "chat".into())
            .await
            .unwrap();

        assert_eq!(
            db.preferences("claude-acp".into()).unwrap(),
            Some(Some("terminal".into())),
        );
        assert_eq!(
            db.preferences("codex-acp".into()).unwrap(),
            Some(Some("chat".into())),
            "one agent's choice must not stand for the other's"
        );

        db.save_mode("claude-acp".into(), "chat".into())
            .await
            .unwrap();
        assert_eq!(
            db.preferences("claude-acp".into()).unwrap(),
            Some(Some("chat".into())),
            "a second choice replaces the first"
        );
    }

    /// A tab has to come back as the agent, mode and name it was left as.
    ///
    /// The name is the half that has never worked: the previous life of
    /// `SerializableItem` answered `should_serialize` with `false`, so only the
    /// workspace-wide pass ever wrote a row, and a rename does not trigger that
    /// pass. It is asserted here as `Some` and as `None`, because "never named" is
    /// a different answer from "named the empty string".
    ///
    /// `agent_views` has a foreign key into `workspaces`, so the row needs a real
    /// parent. `WorkspaceDb::next_id()` is the public way to make one -- the same
    /// mechanism `editor::items`' own deserialize tests use from outside
    /// `crates/workspace`.
    #[gpui::test]
    async fn a_tab_comes_back_as_the_agent_mode_and_name_it_was_left_as(cx: &mut TestAppContext) {
        let (_workspace, _project, cx) = workspace_with_agents(cx).await;

        let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspaces.next_id().await.unwrap();
        let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));

        assert!(
            db.get_agent(1, workspace_id).is_err(),
            "an item nobody recorded must not resolve to a tab"
        );

        db.save_agent(
            1,
            workspace_id,
            row("claude-acp", "terminal", None, None, None),
        )
        .await
        .unwrap();
        db.save_agent(
            2,
            workspace_id,
            row("codex-acp", "chat", Some("refactor"), None, None),
        )
        .await
        .unwrap();

        assert_eq!(
            db.get_agent(1, workspace_id).unwrap(),
            row("claude-acp", "terminal", None, None, None),
            "a tab never renamed must come back without a name, not with a blank one"
        );
        assert_eq!(
            db.get_agent(2, workspace_id).unwrap(),
            row("codex-acp", "chat", Some("refactor"), None, None),
            "the name a session was given is the whole reason two Claude tabs \
             can be told apart"
        );

        // A rename over an existing row: the path `should_serialize` now opens.
        db.save_agent(
            2,
            workspace_id,
            row("codex-acp", "chat", Some("review"), None, None),
        )
        .await
        .unwrap();
        assert_eq!(
            db.get_agent(2, workspace_id).unwrap().name,
            Some("review".into()),
            "renaming twice must leave the second name, not the first"
        );

        // Only item 2 came back, so item 1's row is what `cleanup` is for.
        db.delete_unloaded(workspace_id, vec![2]).await.unwrap();
        assert!(
            db.get_agent(1, workspace_id).is_err(),
            "a tab the workspace did not restore must not leave its row behind"
        );
        assert!(
            db.get_agent(2, workspace_id).is_ok(),
            "and a tab it did restore must keep its own"
        );
    }

    /// The whole restore path, end to end: a named tab written down by `serialize`
    /// and brought back by `deserialize` as the same agent, mode and name.
    ///
    /// This is the claim the feature actually rests on, and the one the DB
    /// round-trip above only half covers — that test proves the row survives, this
    /// proves the *view* is rebuilt from it. `Workspace::set_database_id` is public
    /// precisely so a test can stand the workspace on a real `workspaces` row,
    /// which `agent_views`' foreign key requires.
    ///
    /// The conversation is deliberately NOT part of the claim: a thread is the
    /// agent's own state, reachable through its CLI's resume. Restoring a tab and
    /// lying about its history would be worse than restoring an empty one.
    ///
    /// Nor does this cover `should_serialize` — it calls `serialize` outright,
    /// which is the workspace's job to schedule. That gate is what decides whether
    /// a rename ever reaches this path at all, and it has its own test below.
    #[gpui::test]
    async fn a_named_tab_survives_being_written_down_and_brought_back(cx: &mut TestAppContext) {
        use workspace::item::SerializableItem as _;

        let (workspace, project, cx) = workspace_with_agents(cx).await;

        let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspaces.next_id().await.unwrap();
        workspace.update(cx, |workspace, _| {
            workspace.set_database_id(workspace_id);
        });

        open_claude(&workspace, cx);
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .expect("the agent just opened")
        });

        // Renamed the way a user does — dispatch, type, Enter — so what gets
        // written down is what a real rename produces.
        cx.update(|window, cx| {
            view.read(cx)
                .focus_handle(cx)
                .dispatch_action(&crate::RenameAgent, window, cx);
        });
        cx.run_until_parked();
        let editor = view
            .read_with(cx, |view, _| view.rename_editor().cloned())
            .expect("Rename must open the editor");
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("the refactor", window, cx);
        });
        cx.update(|window, cx| {
            editor
                .read(cx)
                .focus_handle(cx)
                .dispatch_action(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();

        let item_id: workspace::ItemId = 4321;
        let write = workspace
            .update_in(cx, |workspace, window, cx| {
                view.update(cx, |view, cx| {
                    view.serialize(workspace, item_id, false, window, cx)
                })
            })
            .expect("a workspace with a database id must produce a write");
        write.await.unwrap();

        let restored = cx
            .update(|window, cx| {
                AgentView::deserialize(
                    project,
                    workspace.downgrade(),
                    workspace_id,
                    item_id,
                    window,
                    cx,
                )
            })
            .await
            .expect("the row was just written, so it must deserialize");
        cx.run_until_parked();

        restored.read_with(cx, |restored, _| {
            assert!(
                restored.is_agent(&AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string())),
                "the tab must come back as the same agent"
            );
            assert_eq!(
                restored.mode,
                AgentViewMode::Terminal,
                "and in the mode it was left in"
            );
            assert_eq!(
                restored.tab_label(),
                "the refactor",
                "and under the name it was given"
            );
        });
    }

    /// The claim the new column exists for: a resumed tab comes back named, with
    /// no rename involved.
    ///
    /// Kept apart from the rename round trip above so each keeps one claim. The
    /// interesting half here is the *absence* of a `custom_name` — that test
    /// always has one, so it cannot see this.
    #[gpui::test]
    async fn a_resumed_tabs_title_survives_being_written_down_and_brought_back(
        cx: &mut TestAppContext,
    ) {
        use workspace::item::SerializableItem as _;

        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspaces.next_id().await.unwrap();
        workspace.update(cx, |workspace, _| {
            workspace.set_database_id(workspace_id);
        });

        let view = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(
                SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01")),
                Some("implement phase 3"),
            ),
            cx,
        );

        let item_id: workspace::ItemId = 8765;
        let write = workspace
            .update_in(cx, |workspace, window, cx| {
                view.update(cx, |view, cx| {
                    view.serialize(workspace, item_id, false, window, cx)
                })
            })
            .expect("a workspace with a database id must produce a write");
        write.await.unwrap();

        let restored = cx
            .update(|window, cx| {
                AgentView::deserialize(
                    project.clone(),
                    workspace.downgrade(),
                    workspace_id,
                    item_id,
                    window,
                    cx,
                )
            })
            .await
            .expect("the row was just written, so it must deserialize");
        cx.run_until_parked();
        restored.read_with(cx, |restored, _| {
            assert_eq!(
                restored.tab_label(),
                "implement phase 3",
                "a restart must not take the session's name off the tab"
            );
            assert!(
                restored.custom_name.is_none(),
                "and it must come back as an inherited title, not as a rename"
            );
        });

        // A rename on top still outranks it after the round trip, so the priority
        // survives the database and not merely the struct.
        rename_to(&view, "review", cx);
        let write = workspace
            .update_in(cx, |workspace, window, cx| {
                view.update(cx, |view, cx| {
                    view.serialize(workspace, item_id, false, window, cx)
                })
            })
            .expect("a workspace with a database id must produce a write");
        write.await.unwrap();

        let restored = cx
            .update(|window, cx| {
                AgentView::deserialize(
                    project,
                    workspace.downgrade(),
                    workspace_id,
                    item_id,
                    window,
                    cx,
                )
            })
            .await
            .expect("the row was just rewritten");
        cx.run_until_parked();
        restored.read_with(cx, |restored, _| {
            assert_eq!(
                restored.tab_label(),
                "review",
                "the user's own name outranks the inherited one, on disk as in memory"
            );
        });
    }

    /// A row written before the column existed has no title, and `NULL` must come
    /// back as "no title" rather than as an empty one.
    #[gpui::test]
    async fn a_row_from_before_the_column_existed_restores_without_a_title() {
        // Its own database: this test takes no `cx`, so it cannot set the per-App
        // one the others get from `init_test`. Opened under a single name, and
        // workspaces first, for the foreign-key reason
        // `each_agent_remembers_its_own_mode` gives above.
        let workspaces = workspace::WorkspaceDb::open_test_db(
            "a_row_from_before_the_column_existed_restores_without_a_title",
        )
        .await;
        let db = persistence::AgentViewDb::open_test_db(
            "a_row_from_before_the_column_existed_restores_without_a_title",
        )
        .await;
        let workspace_id = workspaces.next_id().await.unwrap();

        db.save_agent(
            11,
            workspace_id,
            row("claude-acp", "terminal", None, None, None),
        )
        .await
        .unwrap();
        let stored = db.get_agent(11, workspace_id).unwrap();
        assert_eq!(stored.session_title, None);

        db.save_agent(
            12,
            workspace_id,
            row(
                "claude-acp",
                "terminal",
                None,
                Some("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01"),
                Some("implement phase 3"),
            ),
        )
        .await
        .unwrap();
        let stored = db.get_agent(12, workspace_id).unwrap();
        assert_eq!(stored.session_title.as_deref(), Some("implement phase 3"));
    }

    /// A rename has to be written down, and only `should_serialize` opens that door.
    ///
    /// The previous life of this impl answered `false`, so nothing but the
    /// workspace-wide pass ever wrote the row — and a rename does not trigger that
    /// pass. That is exactly why a session's name never survived a restart, and it
    /// is a one-word regression to reintroduce.
    #[gpui::test]
    async fn a_rename_is_worth_writing_down(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/test"), json!({})).await;
        let project = Project::test(fs, [path!("/test").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());

        let view = cx.update(|window, cx| {
            cx.new(|cx| {
                AgentView::new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    workspace.downgrade(),
                    SessionOrigin::default(),
                    PermissionPrompts::AsConfigured,
                    window,
                    cx,
                )
            })
        });

        view.read_with(cx, |view, _| {
            use workspace::item::SerializableItem as _;
            assert!(
                view.should_serialize(&AgentViewEvent::UpdateTab),
                "a rename arrives as `UpdateTab`, and it belongs in the row"
            );
        });
    }

    /// `SessionOrigin::new` is the only constructor, so both naming rules are
    /// enforced in one place: a tab with no session identity inherits no name,
    /// and a blank title is no title.
    #[gpui::test]
    async fn a_session_origin_only_carries_a_name_it_can_honour(_cx: &mut TestAppContext) {
        let tracked =
            || SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01"));

        assert_eq!(
            SessionOrigin::new(SessionIntent::Untracked, Some("implement phase 3")).title,
            None,
            "a tab with no identity must not wear a session's name"
        );
        assert_eq!(SessionOrigin::new(tracked(), None).title, None);
        assert_eq!(
            SessionOrigin::new(tracked(), Some("")).title,
            None,
            "the agent has not titled the transcript yet"
        );
        assert_eq!(
            SessionOrigin::new(tracked(), Some("   \t ")).title,
            None,
            "an all-space label would be an unclickable tab"
        );
        assert_eq!(
            SessionOrigin::new(tracked(), Some("  implement phase 3  ")).title,
            Some(SharedString::from("implement phase 3")),
            "trimmed, not rejected"
        );
    }

    /// The bug this all exists for: resuming a session used to relabel the tab
    /// "Claude Code" and, through `tab_label()`, the branch panel's row with it.
    #[gpui::test]
    async fn a_resumed_tab_is_called_what_the_session_was_called(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;

        let view = workspace.update_in(cx, |workspace, _window, cx| {
            let handle = workspace.weak_handle();
            cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project.clone(),
                    handle,
                    SessionOrigin::new(
                        SessionIntent::Tracked(SharedString::from(
                            "0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01",
                        )),
                        Some("implement phase 3"),
                    ),
                    cx,
                )
            })
        });

        view.read_with(cx, |view, _| {
            assert_eq!(view.tab_label(), "implement phase 3");
        });
    }

    /// The other half of the rule: a tab that inherited nothing is still called
    /// after its agent. Both an untracked tab and a *tracked* one with no title --
    /// `intent_for_new_tab` mints a real id for Claude, so a brand-new tab is
    /// `Tracked`, and the guard is the `None` the call site passes.
    #[gpui::test]
    async fn a_tab_with_nothing_to_inherit_is_called_after_its_agent(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;

        for origin in [
            SessionOrigin::default(),
            SessionOrigin::new(
                SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01")),
                None,
            ),
        ] {
            let view = workspace.update_in(cx, |workspace, _window, cx| {
                let handle = workspace.weak_handle();
                let project = project.clone();
                cx.new(|cx| {
                    AgentView::test_new(
                        AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                        AgentViewMode::Terminal,
                        project,
                        handle,
                        origin,
                        cx,
                    )
                })
            });
            view.read_with(cx, |view, _| {
                assert_eq!(view.tab_label(), "Claude Code");
            });
        }
    }

    /// A session's mode as the next launch would read it, once every write
    /// queued before this has landed. See [`names_on_disk`] for why a sentinel.
    async fn mode_on_disk(id: &str, cx: &mut gpui::VisualTestContext) -> Option<String> {
        let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
        db.save_session_mode("mode-sentinel".to_string(), stored("default", 0, false))
            .await
            .expect("the sentinel write lands");
        db.session_mode(id.to_string())
            .expect("the modes table reads")
            .map(|record| record.mode)
    }

    fn tracked(id: &str) -> SessionOrigin {
        SessionOrigin::new(
            SessionIntent::Tracked(SharedString::from(id.to_string())),
            None,
        )
    }

    /// Kept by session, so it outlives the tab, and carried to the session the
    /// CLI moves on to, which runs in the same process and so the same mode.
    #[gpui::test]
    async fn a_sessions_mode_is_kept_by_session_and_follows_the_cli(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(&workspace, &project, tracked("mode-first"), cx);

        view.update(cx, |view, cx| {
            view.record_permission_mode(stored("bypassPermissions", 0, false), cx);
            view.follow_session(summary(AgentKind::Claude, "mode-second"), cx);
        });
        cx.run_until_parked();

        assert_eq!(
            mode_on_disk("mode-first", cx).await.as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            mode_on_disk("mode-second", cx).await.as_deref(),
            Some("bypassPermissions"),
            "the session the CLI moved to runs in the same mode"
        );
    }

    /// A new launch starts with nothing to carry: a tab sent from a bypass
    /// session to a fresh one must not write bypass under the fresh one's id.
    #[gpui::test]
    async fn a_new_launch_carries_no_mode_to_the_next_session(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(&workspace, &project, tracked("mode-before"), cx);

        view.update(cx, |view, cx| {
            view.record_permission_mode(stored("bypassPermissions", 0, false), cx);
            view.forget_launch_mode();
            view.follow_session(summary(AgentKind::Claude, "mode-after"), cx);
        });
        cx.run_until_parked();

        assert_eq!(mode_on_disk("mode-after", cx).await, None);
        assert_eq!(
            mode_on_disk("mode-before", cx).await.as_deref(),
            Some("bypassPermissions"),
            "the session it left keeps its own"
        );
    }

    /// A mode changed inside the CLI reaches the record when a turn ends. In a
    /// launch that fell back, the `default` it had to start in does not -- but a
    /// mode the user picks there does, and ends the fallback.
    #[gpui::test]
    async fn the_transcripts_mode_is_written_down_unless_it_is_the_fallbacks_default(
        cx: &mut TestAppContext,
    ) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(&workspace, &project, tracked("mode-synced"), cx);
        let directory = tempfile::tempdir().expect("a temporary directory");
        let transcript = directory.path().join("session.jsonl");

        write_transcript(&transcript, &["plan"]);
        view.update(cx, |view, cx| {
            view.transcript = Some(transcript.clone());
            view.sync_permission_mode(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            mode_on_disk("mode-synced", cx).await.as_deref(),
            Some("plan")
        );

        let since = std::fs::metadata(&transcript)
            .expect("the transcript is there")
            .len();
        view.update(cx, |view, cx| {
            view.record_permission_mode(stored("bypassPermissions", since, true), cx);
            view.fell_back_since = Some(since);
        });
        cx.run_until_parked();
        write_transcript(&transcript, &["plan", "default"]);
        view.update(cx, |view, cx| view.sync_permission_mode(cx));
        cx.run_until_parked();
        assert_eq!(
            mode_on_disk("mode-synced", cx).await.as_deref(),
            Some("bypassPermissions"),
            "a fallback launch must not write its default over the chosen mode"
        );

        write_transcript(&transcript, &["plan", "default", "acceptEdits"]);
        view.update(cx, |view, cx| view.sync_permission_mode(cx));
        cx.run_until_parked();
        assert_eq!(
            mode_on_disk("mode-synced", cx).await.as_deref(),
            Some("acceptEdits"),
            "a mode picked in a fallback launch is the user's"
        );
        view.read_with(cx, |view, _| {
            assert_eq!(view.fell_back_since, None, "the pick ends the fallback");
        });

        write_transcript(&transcript, &["plan", "default", "acceptEdits", "default"]);
        view.update(cx, |view, cx| view.sync_permission_mode(cx));
        cx.run_until_parked();
        assert_eq!(
            mode_on_disk("mode-synced", cx).await.as_deref(),
            Some("default"),
            "after the pick, a default is the user's too"
        );
    }

    /// The fallback belongs to the session it launched; the one the CLI moves on
    /// to started in nothing this editor chose for it.
    #[gpui::test]
    async fn a_fallback_ends_when_the_cli_moves_to_another_session(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(&workspace, &project, tracked("mode-fell-back"), cx);

        view.update(cx, |view, cx| {
            view.fell_back_since = Some(40);
            view.follow_session(summary(AgentKind::Claude, "mode-moved-to"), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.fell_back_since, None));
    }

    fn write_transcript(path: &std::path::Path, modes: &[&str]) {
        let lines: Vec<String> = modes
            .iter()
            .map(|mode| format!(r#"{{"type":"permission-mode","permissionMode":"{mode}"}}"#))
            .collect();
        std::fs::write(path, lines.join("\n") + "\n").expect("the transcript writes");
    }

    /// The user switched out of bypass and then ended the CLI with `/exit`
    /// before a turn ended: the exit is when the switch is written down.
    #[gpui::test]
    async fn a_mode_changed_before_the_cli_exits_is_written_down(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(&workspace, &project, tracked("mode-exited"), cx);
        let directory = tempfile::tempdir().expect("a temporary directory");
        let transcript = directory.path().join("session.jsonl");
        write_transcript(&transcript, &["bypassPermissions", "plan"]);

        view.update(cx, |view, cx| {
            view.transcript = Some(transcript.clone());
            view.record_permission_mode(stored("bypassPermissions", 0, false), cx);
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| view.simulate_cli_ended(cx));
        cx.run_until_parked();

        assert_eq!(
            mode_on_disk("mode-exited", cx).await.as_deref(),
            Some("plan")
        );
    }

    /// A read that was out when a new launch started, or when the CLI moved to
    /// another session, speaks for neither and is dropped.
    #[gpui::test]
    async fn a_mode_read_for_an_earlier_launch_or_session_is_dropped(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let directory = tempfile::tempdir().expect("a temporary directory");
        let transcript = directory.path().join("session.jsonl");
        write_transcript(&transcript, &["bypassPermissions"]);

        let relaunched = resumed_tab(&workspace, &project, tracked("mode-relaunched"), cx);
        relaunched.update(cx, |view, cx| {
            view.transcript = Some(transcript.clone());
            view.sync_permission_mode(cx);
            view.forget_launch_mode();
        });
        cx.run_until_parked();
        assert_eq!(mode_on_disk("mode-relaunched", cx).await, None);

        let moved = resumed_tab(&workspace, &project, tracked("mode-left"), cx);
        moved.update(cx, |view, cx| {
            view.transcript = Some(transcript.clone());
            view.sync_permission_mode(cx);
            view.follow_session(summary(AgentKind::Claude, "mode-moved-to"), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            mode_on_disk("mode-moved-to", cx).await,
            None,
            "the old session's mode must not land on the new one"
        );
    }

    /// A write that did not land is not counted as written, so the same mode
    /// is written again the next time it is learned.
    #[gpui::test]
    async fn a_mode_whose_write_failed_is_written_again(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(&workspace, &project, tracked("mode-retried"), cx);
        let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
        let rename = |from: &'static str, to: &'static str| {
            let db = db.clone();
            async move {
                db.write(move |connection| {
                    connection.exec(&format!("ALTER TABLE {from} RENAME TO {to}"))?()
                })
                .await
                .expect("the table renames");
            }
        };

        rename("agent_session_modes", "agent_session_modes_away").await;
        view.update(cx, |view, cx| {
            view.record_permission_mode(stored("plan", 0, false), cx);
        });
        cx.run_until_parked();
        rename("agent_session_modes_away", "agent_session_modes").await;
        assert_eq!(mode_on_disk("mode-retried", cx).await, None);

        view.update(cx, |view, cx| {
            view.record_permission_mode(stored("plan", 0, false), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            mode_on_disk("mode-retried", cx).await.as_deref(),
            Some("plan")
        );
    }

    /// `/resume` into a session that has its own mode on record does not
    /// overwrite it with the mode of the session the tab left; that session's
    /// transcript says what it runs in from its next turn on.
    #[gpui::test]
    async fn a_session_resumed_into_keeps_its_own_mode(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
        db.save_session_mode("mode-resumed-into".to_string(), stored("plan", 40, false))
            .await
            .expect("the mode saves");
        let view = resumed_tab(&workspace, &project, tracked("mode-resumed-from"), cx);

        view.update(cx, |view, cx| {
            view.record_permission_mode(stored("bypassPermissions", 0, false), cx);
            view.follow_session(summary(AgentKind::Claude, "mode-resumed-into"), cx);
        });
        cx.run_until_parked();

        assert_eq!(
            mode_on_disk("mode-resumed-into", cx).await.as_deref(),
            Some("plan")
        );
    }

    /// Puts a tab carrying `origin` into the workspace and hands it back.
    fn resumed_tab(
        workspace: &Entity<Workspace>,
        project: &Entity<project::Project>,
        origin: SessionOrigin,
        cx: &mut gpui::VisualTestContext,
    ) -> Entity<AgentView> {
        let project = project.clone();
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let handle = workspace.weak_handle();
            let view = cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    AgentViewMode::Terminal,
                    project,
                    handle,
                    origin,
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        cx.run_until_parked();
        view
    }

    /// Renames the way a user does -- dispatch, type, Enter -- so the rule under
    /// test is the one a real rename goes through.
    fn rename_to(view: &Entity<AgentView>, typed: &str, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| {
            view.read(cx)
                .focus_handle(cx)
                .dispatch_action(&crate::RenameAgent, window, cx);
        });
        cx.run_until_parked();
        let editor = view
            .read_with(cx, |view, _| view.rename_editor().cloned())
            .expect("Rename must open the editor");
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text(typed, window, cx);
        });
        cx.update(|window, cx| {
            editor
                .read(cx)
                .focus_handle(cx)
                .dispatch_action(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();
    }

    /// Clearing a rename must land on the session's title, not on "Claude Code".
    ///
    /// This is the whole point of keeping the inherited title in its own field
    /// rather than writing it into `custom_name`: the two are different facts, and
    /// undoing the user's one has to reveal the other.
    #[gpui::test]
    async fn clearing_a_rename_falls_back_to_the_session_title(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(
                SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01")),
                Some("implement phase 3"),
            ),
            cx,
        );

        rename_to(&view, "review", cx);
        view.read_with(cx, |view, _| assert_eq!(view.tab_label(), "review"));

        rename_to(&view, "", cx);
        view.read_with(cx, |view, _| {
            assert!(
                view.custom_name.is_none(),
                "blanking the box must clear the rename"
            );
            assert_eq!(
                view.tab_label(),
                "implement phase 3",
                "and reveal the session's own title, never the agent's name"
            );
        });
    }

    /// A name outlives the tab it was typed into: the session reopened in a new
    /// tab -- from the history or the worktrees list, after the first tab
    /// closed -- comes back under it, and the record is on disk for the next
    /// launch.
    #[gpui::test]
    async fn a_rename_outlives_its_tab(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let origin = SessionOrigin::new(
            SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01")),
            Some("implement phase 3"),
        );

        let first = resumed_tab(&workspace, &project, origin.clone(), cx);
        rename_to(&first, "review", cx);
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let first_id = first.entity_id();
        drop(first);
        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(first_id, false, true, window, cx);
        });
        cx.run_until_parked();

        let reopened = resumed_tab(&workspace, &project, origin, cx);
        reopened.read_with(cx, |view, _| {
            assert_eq!(view.tab_label(), "review");
            assert_eq!(
                view.custom_name.as_ref().map(|name| name.as_ref()),
                Some("review"),
                "a name, not an inherited title -- or clearing it could not reveal the title"
            );
        });

        let stored = names_on_disk(cx).await;
        assert_eq!(
            stored,
            vec![(
                "0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01".to_string(),
                "review".to_string()
            )],
            "and it is on disk, where the next launch reads it from"
        );
    }

    /// Clearing a name clears it for the session too, so the next tab onto it
    /// comes back under the transcript's own title.
    #[gpui::test]
    async fn clearing_a_rename_forgets_it_for_the_session(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let origin = SessionOrigin::new(
            SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01")),
            Some("implement phase 3"),
        );

        let first = resumed_tab(&workspace, &project, origin.clone(), cx);
        rename_to(&first, "review", cx);
        rename_to(&first, "", cx);

        let reopened = resumed_tab(&workspace, &project, origin, cx);
        reopened.read_with(cx, |view, _| {
            assert_eq!(view.tab_label(), "implement phase 3");
        });
        assert!(
            names_on_disk(cx).await.is_empty(),
            "the row written by the rename must be gone, not merely never written"
        );
    }

    /// What the next launch would read, once every write queued before it has
    /// landed.
    ///
    /// The writes go to the database's writer thread, which parking the
    /// executor does not wait for. One more write is queued behind them and
    /// awaited: the queue runs in order, so once it lands the others have.
    async fn names_on_disk(cx: &mut gpui::VisualTestContext) -> Vec<(String, String)> {
        let db = cx.update(|_, cx| persistence::AgentViewDb::global(cx));
        db.save_session_name("written-last".to_string(), None)
            .await
            .expect("the sentinel write lands");
        db.session_names().expect("the names table reads")
    }

    /// A tab with no name of its own that follows the CLI into a session the
    /// user named takes that name, rather than writing "no name" over it.
    #[gpui::test]
    async fn following_into_a_named_session_keeps_its_name(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        cx.update(|_, cx| {
            crate::SessionNames::global(cx).update(cx, |names, cx| {
                names.set(Arc::from("destination"), Some("review".into()), cx)
            });
        });
        let view = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(SessionIntent::Tracked("source".into()), None),
            cx,
        );

        view.update(cx, |view, cx| {
            view.follow_session(summary(AgentKind::Claude, "destination"), cx)
        });

        view.read_with(cx, |view, _| assert_eq!(view.tab_label(), "review"));
        assert_eq!(
            names_on_disk(cx).await,
            vec![("destination".to_string(), "review".to_string())]
        );
    }

    /// A named tab that follows the CLI into a new session carries its name
    /// there, so reopening the session it now shows finds it.
    #[gpui::test]
    async fn a_named_tab_carries_its_name_to_the_session_it_follows(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(SessionIntent::Tracked("source".into()), None),
            cx,
        );
        rename_to(&view, "review", cx);

        view.update(cx, |view, cx| {
            view.follow_session(summary(AgentKind::Claude, "destination"), cx)
        });

        let names = cx.update(|_, cx| crate::SessionNames::global(cx));
        names.read_with(cx, |names, _| {
            assert_eq!(
                names.name("destination").map(|name| name.as_ref()),
                Some("review")
            );
        });
    }

    /// A list marking which sessions have a tab must hear when a tab moves to
    /// another session, or it keeps the mark on the session the tab left.
    #[gpui::test]
    async fn following_a_session_tells_the_tab_lists(cx: &mut TestAppContext) {
        struct Probe(usize);
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(SessionIntent::Tracked("source".into()), None),
            cx,
        );
        let probe = cx.update(|_, cx| cx.new(|_| Probe(0)));
        let _subscription = probe.update(cx, |_, cx| {
            agent_tabs::observe_tabs(cx, |probe: &mut Probe, _| probe.0 += 1)
        });
        cx.run_until_parked();
        let before = probe.read_with(cx, |probe, _| probe.0);

        view.update(cx, |view, cx| {
            view.follow_session(summary(AgentKind::Claude, "destination"), cx)
        });
        cx.run_until_parked();

        assert!(
            probe.read_with(cx, |probe, _| probe.0) > before,
            "a tab that follows a new session must notify the tab lists"
        );
    }

    /// Deleting a session takes its name with it.
    #[gpui::test]
    async fn a_deleted_session_leaves_no_name_behind(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let view = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(SessionIntent::Tracked("doomed".into()), None),
            cx,
        );
        rename_to(&view, "review", cx);

        let store = cx.update(|_, cx| crate::SessionStore::install_global_for_test(Vec::new(), cx));
        store.update(cx, |store, cx| store.forget("doomed", cx));
        cx.run_until_parked();

        assert!(
            names_on_disk(cx).await.is_empty(),
            "a deleted session's label must not stay in the table"
        );
    }

    /// A fork is a new conversation and does not take its source's name.
    #[gpui::test]
    async fn a_fork_does_not_take_its_sources_name(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let id = SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01");

        let source = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(
                SessionIntent::Tracked(id.clone()),
                Some("implement phase 3"),
            ),
            cx,
        );
        rename_to(&source, "review", cx);

        let fork = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(SessionIntent::Fork(id), Some("implement phase 3")),
            cx,
        );
        fork.read_with(cx, |view, _| assert!(view.custom_name.is_none()));
    }

    /// Typing what the tab already says is not a rename.
    ///
    /// The old rule compared the typed text against `display_name`, which was the
    /// inherited label only by coincidence. Both halves are asserted because the
    /// coincidence still has to hold where it always did.
    #[gpui::test]
    async fn typing_the_label_a_tab_already_shows_is_not_a_rename(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;

        let titled = resumed_tab(
            &workspace,
            &project,
            SessionOrigin::new(
                SessionIntent::Tracked(SharedString::from("0b1e7f6a-3c4d-4f2a-9b8e-5d6c7a8b9c01")),
                Some("implement phase 3"),
            ),
            cx,
        );
        rename_to(&titled, "implement phase 3", cx);
        titled.read_with(cx, |view, _| {
            assert!(
                view.custom_name.is_none(),
                "typing the inherited title back is a no-op, not a rename"
            );
            assert_eq!(view.tab_label(), "implement phase 3");
        });

        let untitled = resumed_tab(&workspace, &project, SessionOrigin::default(), cx);
        rename_to(&untitled, "Claude Code", cx);
        untitled.read_with(cx, |view, _| {
            assert!(
                view.custom_name.is_none(),
                "where the inherited label IS the agent name, the old rule still holds"
            );
            assert_eq!(view.tab_label(), "Claude Code");
        });
    }

    /// The one mode still survives the round trip through its name, and — the
    /// part worth asserting — **anything else read from disk comes back as
    /// terminal**. Rows written by a build that still had a chat mode are on real
    /// machines right now, and `"chat"` must not resolve to a mode that no longer
    /// exists.
    #[gpui::test]
    async fn any_stored_mode_name_comes_back_as_terminal(_cx: &mut TestAppContext) {
        assert_eq!(
            mode_from_name(mode_name(AgentViewMode::Terminal)),
            AgentViewMode::Terminal
        );
        assert_eq!(
            mode_from_name("chat"),
            AgentViewMode::Terminal,
            "a row left behind by a build with a chat mode has to open something"
        );
        assert_eq!(mode_from_name("ui"), AgentViewMode::Terminal);
        assert_eq!(mode_from_name("nonsense"), AgentViewMode::Terminal);
        assert_eq!(AgentViewMode::default(), AgentViewMode::Terminal);
    }

    #[gpui::test]
    async fn every_built_in_agent_has_its_own_glyph(_cx: &mut TestAppContext) {
        let claude = agent_icon(project::CLAUDE_CODE_AGENT_ID);
        let codex = agent_icon(project::CODEX_AGENT_ID);
        assert_ne!(
            claude, codex,
            "the two agents must be told apart on the rail and the tab"
        );
        assert_ne!(claude, agent_icon("something-else"));
    }

    fn init_agents_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            // Its own in-memory database, per test. Without it every test in this
            // binary shares `TEST_APP_DATABASE`, the process-wide `LazyLock`
            // fallback in `db`, and the ones that write `agent_views` in parallel
            // intermittently lose the table lock ("database table is locked").
            // Precedent: `workspace::tests::init_test`.
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            crate::init(cx);
            // Without this `open_path` has nothing to build a file into, and the
            // half of the claim about files sharing the agent's tab bar cannot be
            // asserted at all.
            workspace::register_project_item::<Editor>(cx);
        });
    }

    /// A workspace with `crate::init` already run, so the rail's actions are
    /// registered on it and a dispatch reaches the real handler.
    ///
    /// Dispatching rather than calling the handler body is not thoroughness for
    /// its own sake: `register_action` hands the handler a leased `Workspace`, and
    /// a body that reaches back through a workspace handle aborts the process
    /// under that lease while behaving perfectly when called directly. Only a
    /// dispatch proves the real path.
    async fn workspace_with_agents(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<project::Project>,
        &mut gpui::VisualTestContext,
    ) {
        init_agents_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/test"), json!({ "a.rs": "fn a() {}" }))
            .await;
        let project = Project::test(fs, [path!("/test").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        (workspace, project, cx)
    }

    /// Built through the real constructor, so what is checked is the decision
    /// a launched tab carries: a tracked tab of a project with a host to ask
    /// follows its transcript there, and the same tab of a collaboration
    /// guest's project, whose sessions are on a machine nothing here can ask,
    /// follows none.
    #[gpui::test]
    async fn a_tab_of_a_guest_project_never_follows_a_transcript(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        let tracked_tab = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                cx.new(|cx| {
                    AgentView::new(
                        AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                        AgentViewMode::Terminal,
                        project.clone(),
                        workspace.downgrade(),
                        SessionOrigin::new(SessionIntent::Tracked("0b1c".into()), None),
                        PermissionPrompts::AsConfigured,
                        window,
                        cx,
                    )
                })
            })
        };

        let local = tracked_tab(cx);
        assert!(
            local.read_with(cx, |view, _| view.follows_transcript()),
            "the fixture must be a tab that follows its transcript when local"
        );

        project.update(cx, |project, _| project.mark_as_collab_for_testing());
        let remote = tracked_tab(cx);
        remote.read_with(cx, |view, _| {
            assert!(view.session_host.is_none());
            assert!(
                !view.follows_transcript(),
                "a tab whose transcript no host here can read must not follow one"
            );
        });
        cx.run_until_parked();
    }

    fn open_claude(workspace: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        workspace.update_in(cx, |workspace, window, cx| {
            AgentView::open(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Some(AgentViewMode::Terminal),
                window,
                cx,
            );
        });
        cx.run_until_parked();
    }

    fn agent_tabs(workspace: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) -> usize {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<AgentView>(cx).count()
        })
    }

    /// The whole point of the change: the agent is an item of the editor's panes,
    /// in one tab bar with the code, rather than a column of its own.
    #[gpui::test]
    async fn an_agent_opens_as_a_tab_of_the_editors_pane(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;
        open_claude(&workspace, cx);

        let (in_a_pane, is_active) = workspace.read_with(cx, |workspace, cx| {
            let view = workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .expect("opening an agent must produce a tab");
            (
                workspace.pane_for(&view).is_some(),
                workspace
                    .active_item(cx)
                    .is_some_and(|item| item.item_id() == view.entity_id()),
            )
        });

        assert!(
            in_a_pane,
            "the agent must belong to one of the workspace's own panes -- that \
             membership is what puts it in the editor's tab bar"
        );
        assert!(is_active, "and opening it must bring it to the front");
    }

    /// A plain press comes back to the session already running. Starting a second
    /// process for the same agent is `open_new`'s job, and only the `+` menu
    /// reaches that.
    #[gpui::test]
    async fn a_second_press_comes_back_to_the_running_session(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;
        open_claude(&workspace, cx);
        let first = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .expect("the agent just opened")
                .entity_id()
        });

        open_claude(&workspace, cx);

        assert_eq!(
            agent_tabs(&workspace, cx),
            1,
            "a second press must not start a second Claude process"
        );
        assert_eq!(
            workspace.read_with(cx, |workspace, cx| workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .unwrap()
                .entity_id()),
            first,
            "and it must be the same session, not a replacement"
        );
    }

    /// `open_new` is the other half: a deliberate second session, side by side
    /// with the first, which is why two Claude tabs have to be nameable.
    #[gpui::test]
    async fn a_deliberate_new_session_stands_beside_the_first(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;
        open_claude(&workspace, cx);

        workspace.update_in(cx, |workspace, window, cx| {
            AgentView::open_new(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Some(AgentViewMode::Terminal),
                PermissionPrompts::AsConfigured,
                window,
                cx,
            );
        });
        cx.run_until_parked();

        assert_eq!(
            agent_tabs(&workspace, cx),
            2,
            "the `+` menu exists precisely to run two sessions of one agent"
        );
    }

    /// The behaviour this change was asked for, and the one `c056596` moved the
    /// agent into a dock to prevent: a file opened while the agent has focus lands
    /// as a tab beside it rather than displacing it.
    ///
    /// It is the same mechanism either way -- `open_path` falls back to the active
    /// pane -- so what changed is not the code but whether that is wanted. It is,
    /// so it is asserted rather than guarded against.
    #[gpui::test]
    async fn a_file_opened_from_the_agents_tab_joins_the_same_tab_bar(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;
        open_claude(&workspace, cx);

        let agent_pane = workspace.read_with(cx, |workspace, cx| {
            let view = workspace.items_of_type::<AgentView>(cx).next().unwrap();
            workspace.pane_for(&view).expect("the agent is in a pane")
        });

        let worktree_id = project.read_with(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        });
        let opened = workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path("a.rs")), None, true, window, cx)
        });
        opened.await.expect("a.rs is in the fake tree");
        cx.run_until_parked();

        let (items, still_holds_agent) = agent_pane.read_with(cx, |pane, _| {
            (
                pane.items_len(),
                pane.items()
                    .any(|item| item.downcast::<AgentView>().is_some()),
            )
        });
        assert_eq!(
            items, 2,
            "the file must arrive as a second tab in the agent's own pane, not \
             somewhere else and not in place of it"
        );
        assert!(
            still_holds_agent,
            "and the agent must survive the file being opened"
        );
    }

    /// The rail button has to stay a toggle now that there is no dock to close.
    ///
    /// Dispatched, not called: see `workspace_with_agents`.
    #[gpui::test]
    async fn the_rail_button_steps_back_to_the_file_and_forward_again(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;

        let worktree_id = project.read_with(cx, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        });
        let opened = workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path("a.rs")), None, true, window, cx)
        });
        let file = opened.await.expect("a.rs is in the fake tree");
        cx.run_until_parked();

        let toggle = zode_actions::agent::ToggleAgent {
            agent: project::CLAUDE_CODE_AGENT_ID.to_string(),
        };

        // First press: no agent open, so this is the open path.
        cx.update(|window, cx| window.dispatch_action(Box::new(toggle.clone()), cx));
        cx.run_until_parked();
        let agent = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .expect("the first press must open the agent")
                .entity_id()
        });
        assert_eq!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .map(|item| item.item_id())),
            Some(agent),
            "the agent is what the first press brings forward"
        );

        // Second press: put away, back to the file.
        cx.update(|window, cx| window.dispatch_action(Box::new(toggle.clone()), cx));
        cx.run_until_parked();
        assert_eq!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .map(|item| item.item_id())),
            Some(file.item_id()),
            "a second press must step back to the tab that was being read"
        );
        assert_eq!(
            agent_tabs(&workspace, cx),
            1,
            "put away, not closed -- the session and its process stay"
        );

        // Third press: forward again, to the session that was never ended.
        cx.update(|window, cx| window.dispatch_action(Box::new(toggle), cx));
        cx.run_until_parked();
        assert_eq!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .map(|item| item.item_id())),
            Some(agent),
            "and a third press comes back to the same session, not a new one"
        );
    }

    /// Every agent the tab bar's `+` menu offers must actually open.
    ///
    /// That menu builds one entry per `project::BUILTIN_AGENTS`, each dispatching
    /// `NewAgent { agent: agent.id }` (see `default_render_tab_bar_buttons` in
    /// `crates/workspace/src/pane.rs`). An id no handler resolves would be a menu
    /// entry that silently does nothing when clicked — the failure mode the rail's
    /// own `every_rail_agent_is_a_registered_builtin` guards against, on the other
    /// route in. Dispatched rather than called, so the registered handler is what
    /// answers.
    ///
    /// What this does NOT cover: that the menu widget renders those entries. The
    /// labels live inside a `PopoverMenu::menu` closure that only runs when the
    /// popover opens, and `ContextMenu`'s item list is private to `crates/ui`, so
    /// the text itself is out of reach from here.
    #[gpui::test]
    async fn every_agent_the_new_menu_offers_can_actually_be_opened(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;

        assert!(
            !project::BUILTIN_AGENTS.is_empty(),
            "an empty list would make this pass while the menu offered nothing"
        );

        for (opened, agent) in project::BUILTIN_AGENTS.iter().enumerate() {
            cx.update(|window, cx| {
                window.dispatch_action(
                    Box::new(zode_actions::agent::NewAgent {
                        agent: agent.id.to_string(),
                        mode: None,
                        permission_prompts: Default::default(),
                    }),
                    cx,
                )
            });
            cx.run_until_parked();

            assert_eq!(
                agent_tabs(&workspace, cx),
                opened + 1,
                "the `+` menu offers `{}`, so dispatching its action must open a tab",
                agent.id
            );
            assert!(
                workspace.read_with(cx, |workspace, cx| {
                    let id = AgentId::new(agent.id.to_string());
                    workspace
                        .items_of_type::<AgentView>(cx)
                        .any(|view| view.read(cx).is_agent(&id))
                }),
                "and the tab it opens must be `{}` rather than whatever came first",
                agent.id
            );
        }
    }

    /// Accepting a notification must surface the agent that raised it.
    ///
    /// The dock version revealed the whole column, which held every open agent at
    /// once, so "which one" never came up. A tab is one item and only one can be in
    /// front, so taking whichever `AgentView` iterates first would answer a Codex
    /// notification with a Claude Code tab — silently, and only when two different
    /// agents happen to be open, which is why no earlier test caught it.
    ///
    /// Built with `test_new` rather than opened: the claim is about which tab comes
    /// forward, and starting two agents for it would run two real CLIs.
    #[gpui::test]
    async fn a_notification_surfaces_the_agent_that_raised_it(cx: &mut TestAppContext) {
        let (workspace, project, cx) = workspace_with_agents(cx).await;

        let claude = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
        let codex = AgentId::new(project::CODEX_AGENT_ID.to_string());

        // Claude added first, so it is the one an unfiltered `.next()` reaches for.
        for agent in [&claude, &codex] {
            let agent = agent.clone();
            let project = project.clone();
            workspace.update_in(cx, |workspace, window, cx| {
                let handle = workspace.weak_handle();
                let view = cx.new(|cx| {
                    AgentView::test_new(
                        agent,
                        AgentViewMode::Terminal,
                        project,
                        handle,
                        SessionOrigin::default(),
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
            });
        }
        cx.run_until_parked();
        assert_eq!(agent_tabs(&workspace, cx), 2, "both agents must be open");

        // Codex is in front; a Claude notification has to reach past it.
        cx.update(|window, cx| {
            AgentView::activate_for_agent(workspace.clone(), &claude, window, cx)
        });
        cx.run_until_parked();
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<AgentView>())
                .is_some_and(|view| view.read(cx).is_agent(&claude))),
            "a Claude notification must bring the Claude tab forward"
        );

        // And back the other way, so this cannot pass by picking first-in-order.
        cx.update(|window, cx| {
            AgentView::activate_for_agent(workspace.clone(), &codex, window, cx)
        });
        cx.run_until_parked();
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<AgentView>())
                .is_some_and(|view| view.read(cx).is_agent(&codex))),
            "and a Codex notification must bring the Codex tab forward"
        );
    }

    /// An agent split out into another pane is somewhere the user put it on
    /// purpose. Pressing the rail button while reading code in a *different* pane
    /// therefore means "take me to it", not "put it away" — `put_away` only ever
    /// looks at the active pane's active item.
    #[gpui::test]
    async fn the_rail_button_reaches_an_agent_in_another_pane(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;
        open_claude(&workspace, cx);

        let agent = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .expect("the agent just opened")
        });

        // A second pane beside it, holding something else and holding focus.
        workspace.update_in(cx, |workspace, window, cx| {
            let agent_pane = workspace.active_pane().clone();
            let other =
                workspace.split_pane(agent_pane, workspace::SplitDirection::Right, window, cx);
            let item = cx.new(workspace::item::test::TestItem::new);
            other.update(cx, |pane, cx| {
                pane.add_item(Box::new(item), true, true, None, window, cx);
            });
        });
        cx.run_until_parked();
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .is_some_and(|item| item.downcast::<AgentView>().is_none())),
            "the second pane must be the active one, or this proves nothing"
        );

        cx.update(|window, cx| {
            window.dispatch_action(
                Box::new(zode_actions::agent::ToggleAgent {
                    agent: project::CLAUDE_CODE_AGENT_ID.to_string(),
                }),
                cx,
            )
        });
        cx.run_until_parked();

        assert_eq!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .map(|item| item.item_id())),
            Some(agent.entity_id()),
            "the press must carry the user to the agent where it stands"
        );
        assert_eq!(
            agent_tabs(&workspace, cx),
            1,
            "and must not have started a second session to do it"
        );
    }

    /// Rename has to reach the view, not just the tab.
    ///
    /// Both ways in — the tab's context menu and a double-click on the tab —
    /// dispatch through the *item's* focus handle (`Pane::render_tab`). A handler
    /// registered only on the tab's own element is in that path just while the tab
    /// is unselected, which is never the tab someone right-clicks to rename.
    /// Nothing happened, and nothing errored either.
    ///
    /// Carried over from the agent column's own tests when that column came down:
    /// the column is gone, renaming a session is not, and a feature that outlives
    /// its test is a feature nobody will notice breaking.
    #[gpui::test]
    async fn rename_reaches_the_agent_and_enter_commits_it(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;
        open_claude(&workspace, cx);

        let view = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<AgentView>(cx)
                .next()
                .expect("the agent just opened")
        });
        assert_eq!(
            view.read_with(cx, |view, _| view.tab_label()),
            "Claude Code",
            "the tab starts on the agent's own name"
        );

        // Exactly what `Pane::render_tab` does for both the menu entry and the
        // double-click: dispatch through the item's focus handle.
        cx.update(|window, cx| {
            view.read(cx)
                .focus_handle(cx)
                .dispatch_action(&crate::RenameAgent, window, cx);
        });
        cx.run_until_parked();

        let editor = view
            .read_with(cx, |view, _| view.rename_editor().cloned())
            .expect("dispatching Rename must open the editor, or the menu entry does nothing");
        assert!(
            cx.update(|window, cx| editor.focus_handle(cx).is_focused(window)),
            "and the editor has to take focus, or there is nothing to type into"
        );
        assert_eq!(
            editor.read_with(cx, |editor, cx| editor.text(cx)),
            "Claude Code",
            "opening it selects the current name, so typing replaces it"
        );

        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("Refactor run", window, cx);
        });
        cx.update(|window, cx| {
            editor
                .focus_handle(cx)
                .dispatch_action(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(
            view.read_with(cx, |view, _| view.tab_label()),
            "Refactor run",
            "Enter must commit the new name"
        );
        assert!(
            view.read_with(cx, |view, _| view.rename_editor().is_none()),
            "and close the editor behind it"
        );
    }

    /// A pane holding nothing but the agent has nowhere to step back to. It must
    /// stay exactly as it is: closing the tab would end a live session over the
    /// second press of a button whose whole job is to be pressed twice.
    #[gpui::test]
    async fn a_pane_holding_only_the_agent_keeps_it_on_a_second_press(cx: &mut TestAppContext) {
        let (workspace, _project, cx) = workspace_with_agents(cx).await;

        let toggle = zode_actions::agent::ToggleAgent {
            agent: project::CLAUDE_CODE_AGENT_ID.to_string(),
        };
        cx.update(|window, cx| window.dispatch_action(Box::new(toggle.clone()), cx));
        cx.run_until_parked();
        assert_eq!(agent_tabs(&workspace, cx), 1, "the agent opened");

        cx.update(|window, cx| window.dispatch_action(Box::new(toggle), cx));
        cx.run_until_parked();

        assert_eq!(
            agent_tabs(&workspace, cx),
            1,
            "with nothing to step back to, the agent stays open"
        );
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_item(cx)
                .is_some_and(|item| item.downcast::<AgentView>().is_some())),
            "and stays in front, rather than leaving an empty pane behind"
        );
    }

    /// What a sidebar counting waiting tabs relies on: `needs_attention` moves
    /// with the user's eyes and the turn, and says so exactly once per move.
    mod attention {
        use super::*;
        use agent_sessions::TurnMark;
        use std::cell::RefCell;
        use std::rc::Rc;
        use workspace::SerializableItem as _;

        fn tab(
            agent: &str,
            intent: SessionIntent,
            workspace: &Entity<Workspace>,
            project: &Entity<project::Project>,
            focus: bool,
            cx: &mut gpui::VisualTestContext,
        ) -> Entity<AgentView> {
            let agent = AgentId::new(agent.to_string());
            let project = project.clone();
            workspace.update_in(cx, |workspace, window, cx| {
                let handle = workspace.weak_handle();
                let view = cx.new(|cx| {
                    AgentView::test_new(
                        agent,
                        AgentViewMode::Terminal,
                        project,
                        handle,
                        SessionOrigin::new(intent, None),
                        cx,
                    )
                });
                view.update(cx, |view, cx| view.watch_attention(window, cx));
                workspace.add_item_to_active_pane(Box::new(view.clone()), None, focus, window, cx);
                view
            })
        }

        fn claude(
            workspace: &Entity<Workspace>,
            project: &Entity<project::Project>,
            focus: bool,
            cx: &mut gpui::VisualTestContext,
        ) -> Entity<AgentView> {
            let intent = SessionIntent::Tracked("session-one".into());
            let view = tab(
                project::CLAUDE_CODE_AGENT_ID,
                intent,
                workspace,
                project,
                focus,
                cx,
            );
            cx.run_until_parked();
            view
        }

        fn count_attention(
            view: &Entity<AgentView>,
            cx: &mut gpui::VisualTestContext,
        ) -> (Rc<RefCell<usize>>, gpui::Subscription) {
            let count = Rc::new(RefCell::new(0));
            let subscription = cx.update(|_, cx| {
                let count = count.clone();
                cx.subscribe(view, move |_, event: &AgentViewEvent, _| {
                    if matches!(event, AgentViewEvent::Attention) {
                        *count.borrow_mut() += 1;
                    }
                })
            });
            (count, subscription)
        }

        fn needs(view: &Entity<AgentView>, cx: &mut gpui::VisualTestContext) -> bool {
            view.read_with(cx, |view, _| view.needs_attention())
        }

        fn focus(view: &Entity<AgentView>, cx: &mut gpui::VisualTestContext) {
            view.update_in(cx, |view, window, cx| {
                let handle = view.focus_handle.clone();
                window.focus(&handle, cx);
            });
            cx.run_until_parked();
        }

        #[gpui::test]
        async fn attention_is_raised_once_per_change(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            let (count, _subscription) = count_attention(&view, cx);

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx);
                view.simulate_turn_events(&[TurnEvent::Ended], cx);
                cx.emit(AgentViewEvent::Activity);
                cx.emit(AgentViewEvent::Activity);
            });
            assert!(needs(&view, cx));
            assert_eq!(*count.borrow(), 1, "a repeated end is not a change");

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Started], cx);
            });
            assert!(!needs(&view, cx));
            assert_eq!(*count.borrow(), 2);

            let before = *count.borrow();
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended, TurnEvent::Interrupted], cx);
            });
            assert!(!needs(&view, cx));
            assert_eq!(*count.borrow(), before, "an end cut short never flashes");
        }

        #[gpui::test]
        async fn an_attention_event_costs_no_database_write(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            view.read_with(cx, |view, _| {
                assert!(!view.should_serialize(&AgentViewEvent::Attention));
            });
            let mut forwarded = 0;
            <AgentView as workspace::item::Item>::to_item_events(
                &AgentViewEvent::Attention,
                &mut |_| {
                    forwarded += 1;
                },
            );
            assert_eq!(forwarded, 0);
        }

        #[gpui::test]
        async fn a_pending_approval_counts_even_while_the_tab_is_focused(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, true, cx);
            focus(&view, cx);
            let (count, _subscription) = count_attention(&view, cx);

            view.update(cx, |view, cx| view.simulate_approval(true, cx));
            assert!(needs(&view, cx));
            assert_eq!(*count.borrow(), 1);

            focus(&view, cx);
            assert!(needs(&view, cx), "looking at a dialog does not answer it");

            view.update(cx, |view, cx| view.simulate_approval(false, cx));
            assert!(!needs(&view, cx));
            assert_eq!(*count.borrow(), 2);
        }

        /// Claude's hooks decide the dialog when they speak: this tab has no
        /// screen to read, so only the hook can raise it.
        #[gpui::test]
        async fn claudes_hooks_raise_and_settle_the_dialog_without_a_screen_read(
            cx: &mut TestAppContext,
        ) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            let (hooks, _) =
                crate::agent_hooks::AgentHooks::create(crate::agent_hooks::HookedAgent::Claude)
                    .unwrap();
            let events = hooks.events_path().to_path_buf();
            view.update(cx, |view, _| {
                view.agent_hooks = Some(hooks);
                view.turns.apply(TurnPass {
                    marks: &[
                        agent_sessions::TurnMark::Prompt,
                        agent_sessions::TurnMark::ToolCall("toolu_one".into()),
                    ],
                    finished: &[],
                    live: true,
                    background_quiet_for: None,
                });
            });
            let hook = |name: &str| {
                use std::io::Write as _;
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&events)
                    .unwrap()
                    .write_all(format!("{name}\n").as_bytes())
                    .unwrap();
            };

            hook("PermissionRequest");
            view.update(cx, |view, cx| view.check_for_approval(true, cx));
            assert!(needs(&view, cx), "the hook alone raises the dialog");

            hook("PostToolUse");
            view.update(cx, |view, cx| view.check_for_approval(true, cx));
            assert!(!needs(&view, cx));
        }

        /// An agent with no transcript to follow takes its whole turn from its
        /// hooks: they raise and settle the dialog, and the end they report
        /// is unread in a tab nobody is looking at.
        #[gpui::test]
        async fn hooks_drive_the_turns_of_agents_without_a_transcript(cx: &mut TestAppContext) {
            use crate::agent_hooks::{AgentHooks, HookedAgent};

            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let agents = [
                (
                    project::CODEX_AGENT_ID,
                    HookedAgent::Codex,
                    [
                        "UserPromptSubmit",
                        "PermissionRequest",
                        "PostToolUse",
                        "Stop",
                    ],
                ),
                (
                    project::COPILOT_AGENT_ID,
                    HookedAgent::Copilot,
                    [
                        "UserPromptSubmit",
                        "PermissionRequest",
                        "PostToolUse",
                        "Stop",
                    ],
                ),
                (
                    project::OPENCODE_AGENT_ID,
                    HookedAgent::OpenCode,
                    [
                        "session.execution.started",
                        "permission.asked",
                        "permission.replied",
                        "session.execution.succeeded",
                    ],
                ),
            ];
            for (agent, hooked, [start, ask, settle, end]) in agents {
                let view = tab(
                    agent,
                    SessionIntent::Tracked("session-one".into()),
                    &workspace,
                    &project,
                    false,
                    cx,
                );
                cx.run_until_parked();
                let (hooks, _) = AgentHooks::create(hooked).unwrap();
                let events = hooks.events_path().to_path_buf();
                view.update(cx, |view, cx| {
                    view.agent_hooks = Some(hooks);
                    view.follow_hooks(cx);
                });
                assert!(
                    !view.read_with(cx, |view, _| view.reports_turns()),
                    "{agent}: silent hooks report nothing"
                );
                let hook = |name: &str| {
                    use std::io::Write as _;
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&events)
                        .unwrap()
                        .write_all(format!("{name}\n").as_bytes())
                        .unwrap();
                };

                hook(start);
                hook(ask);
                view.update(cx, |view, cx| view.follow_hooks(cx));
                assert!(
                    view.read_with(cx, |view, _| view.awaiting_approval()),
                    "{agent}: the hook raises the dialog"
                );
                assert!(needs(&view, cx), "{agent}");

                hook(settle);
                view.update(cx, |view, cx| view.follow_hooks(cx));
                assert!(!view.read_with(cx, |view, _| view.awaiting_approval()));
                assert!(!needs(&view, cx), "{agent}: settled and still working");

                hook(end);
                view.update(cx, |view, cx| view.follow_hooks(cx));
                assert!(
                    view.read_with(cx, |view, _| view.has_unread_turn()),
                    "{agent}: the end is unread"
                );

                hook(start);
                hook(ask);
                view.update(cx, |view, cx| view.follow_hooks(cx));
                assert!(view.read_with(cx, |view, _| view.awaiting_approval()));
                view.update(cx, |view, cx| {
                    view.simulate_cli_alive(false, cx);
                    view.track_responding(cx);
                });
                cx.executor().advance_clock(ACTIVITY_TICK * 2);
                cx.run_until_parked();
                assert!(
                    !view.read_with(cx, |view, _| view.awaiting_approval()),
                    "{agent}: a CLI that quit at its dialog is not asking"
                );
            }
        }

        #[gpui::test]
        async fn focusing_the_tab_clears_an_unread_end(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            let (count, _subscription) = count_attention(&view, cx);

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(needs(&view, cx));

            focus(&view, cx);
            assert!(!needs(&view, cx));
            assert_eq!(*count.borrow(), 2);
        }

        #[gpui::test]
        async fn a_turn_ending_under_the_users_eyes_is_never_unread(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, true, cx);
            focus(&view, cx);
            let (count, _subscription) = count_attention(&view, cx);

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });

            assert!(!needs(&view, cx));
            assert_eq!(*count.borrow(), 0);
        }

        #[gpui::test]
        async fn a_blurred_window_counts_as_not_looking_until_it_returns(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, true, cx);
            focus(&view, cx);

            cx.deactivate_window();
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(needs(&view, cx), "the window was not looking at it");

            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            assert!(
                !needs(&view, cx),
                "back in an active window with the keyboard still inside the tab"
            );
        }

        /// Focus-out must reach a tab whose workspace stops being the active
        /// one. Otherwise `in_view` stays true and a turn ending in the
        /// background is taken for one the user watched.
        #[gpui::test]
        async fn a_tab_in_a_workspace_that_was_switched_away_from_is_not_in_view(
            cx: &mut TestAppContext,
        ) {
            init_agents_test(cx);
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(path!("/test"), json!({})).await;
            fs.insert_tree(path!("/other"), json!({})).await;
            let project = project::Project::test(fs.clone(), [path!("/test").as_ref()], cx).await;
            let other = project::Project::test(fs, [path!("/other").as_ref()], cx).await;
            let (multi, cx) = cx.add_window_view(|window, cx| {
                MultiWorkspace::test_new(project.clone(), window, cx)
            });
            let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
            let view = claude(&workspace, &project, true, cx);
            focus(&view, cx);
            assert!(view.read_with(cx, |view, _| view.in_view));

            multi.update_in(cx, |multi, window, cx| {
                multi.test_enable_background_retention(cx);
                multi.test_add_workspace(other, window, cx);
            });
            cx.run_until_parked();
            assert!(
                multi.read_with(cx, |multi, _| multi.workspace() != &workspace),
                "the first workspace must have been swapped out for this to mean anything"
            );

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(
                needs(&view, cx),
                "a turn ending in a workspace nobody is looking at is unread"
            );
        }

        #[gpui::test]
        async fn a_dead_cli_or_a_reset_clears_everything(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx);
                view.simulate_approval(true, cx);
            });
            assert!(needs(&view, cx));

            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            assert!(
                needs(&view, cx),
                "the approval belongs to the turn tracker, which a dead CLI does not reset"
            );
            view.update(cx, |view, cx| view.end_previous_mode(cx));
            assert!(!needs(&view, cx));
            view.read_with(cx, |view, _| assert!(!view.turns.awaiting_approval()));

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(needs(&view, cx));
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            assert!(!needs(&view, cx));
        }

        #[gpui::test]
        async fn a_restarted_transcript_drops_the_unread_end(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            let (count, _subscription) = count_attention(&view, cx);
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(needs(&view, cx));

            view.update(cx, |view, cx| view.on_transcript_restarted(cx));

            assert!(
                !needs(&view, cx),
                "the end belonged to a conversation that is gone"
            );
            assert_eq!(*count.borrow(), 2);
        }

        #[gpui::test]
        async fn an_end_arriving_after_the_cli_exited_is_not_unread(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));

            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(
                !needs(&view, cx),
                "no tick is left to retract a flag set on a dead CLI"
            );

            view.update(cx, |view, cx| view.end_previous_mode(cx));
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            assert!(needs(&view, cx), "a fresh start listens again");
        }

        #[gpui::test]
        async fn a_resumed_sessions_past_turns_are_not_news(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = claude(&workspace, &project, false, cx);

            view.update(cx, |view, cx| {
                let events = view.turns.apply(TurnPass {
                    marks: &[
                        TurnMark::Prompt,
                        TurnMark::EndTurn {
                            message_id: Some("m1".into()),
                        },
                        TurnMark::TurnDuration {
                            background_pending: false,
                        },
                    ],
                    finished: &[],
                    live: false,
                    background_quiet_for: None,
                });
                view.simulate_turn_events(&events, cx);
            });

            assert!(!needs(&view, cx));
        }

        #[gpui::test]
        async fn a_tab_that_does_not_report_turns_never_needs_attention(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let tracked = || SessionIntent::Tracked("session-one".into());
            let codex = tab(
                project::CODEX_AGENT_ID,
                tracked(),
                &workspace,
                &project,
                false,
                cx,
            );
            let untracked = tab(
                project::CLAUDE_CODE_AGENT_ID,
                SessionIntent::Untracked,
                &workspace,
                &project,
                false,
                cx,
            );
            cx.run_until_parked();

            for view in [&codex, &untracked] {
                let (count, _subscription) = count_attention(view, cx);
                view.update(cx, |view, cx| {
                    view.simulate_turn_events(&[TurnEvent::Ended], cx);
                    view.simulate_approval(true, cx);
                });
                assert!(!needs(view, cx));
                assert_eq!(*count.borrow(), 0);
            }
        }
    }

    /// A tab that keeps up with the session it runs: through a conversation
    /// cleared under it, onto the very copy that was vetted, and out of a wait
    /// that never ends.
    mod following {
        use super::*;
        use agent_sessions::SessionProvider;
        use std::cell::RefCell;
        use std::rc::Rc;
        use workspace::SerializableItem as _;

        const ONE: &str = "00000000-0000-4000-8000-000000000001";
        const TWO: &str = "00000000-0000-4000-8000-000000000002";

        fn tracked(id: &str) -> SessionOrigin {
            SessionOrigin::new(
                SessionIntent::Tracked(id.to_string().into()),
                Some("a title"),
            )
        }

        fn count_events(
            view: &Entity<AgentView>,
            cx: &mut gpui::VisualTestContext,
            matching: fn(&AgentViewEvent) -> bool,
        ) -> (Rc<RefCell<usize>>, gpui::Subscription) {
            let count = Rc::new(RefCell::new(0));
            let subscription = cx.update(|_, cx| {
                let count = count.clone();
                cx.subscribe(view, move |_, event: &AgentViewEvent, _| {
                    if matching(event) {
                        *count.borrow_mut() += 1;
                    }
                })
            });
            (count, subscription)
        }

        #[gpui::test]
        async fn a_cleared_conversation_is_followed_under_its_new_id(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            let (updates, _subscription) = count_events(&view, cx, |event| {
                matches!(event, AgentViewEvent::UpdateTab)
            });
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx);
            });
            assert!(view.read_with(cx, |view, _| view.needs_attention()));

            view.update(cx, |view, cx| {
                view.simulate_followed_session(summary(AgentKind::Claude, TWO), cx);
            });

            view.read_with(cx, |view, _| {
                assert_eq!(
                    view.session_id(),
                    Some(TWO),
                    "a restart and a remote device both mean the conversation on screen"
                );
                assert!(
                    !view.needs_attention(),
                    "the unread end belonged to the conversation that was cleared"
                );
                assert_eq!(
                    view.origin.title.as_ref().map(|title| title.as_ref()),
                    Some("a title"),
                    "the label the person was aiming at does not move"
                );
                assert_eq!(
                    view.origin.anchor.as_ref().map(|session| &*session.id),
                    Some(TWO)
                );
                assert!(view.should_serialize(&AgentViewEvent::UpdateTab));
            });
            assert_eq!(*updates.borrow(), 1, "the new id is worth writing down");
        }

        /// What the notifier reads after a clear: turn marks from the new
        /// transcript, not silence from the old one.
        #[gpui::test]
        async fn after_following_a_session_the_silence_starts_over(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            view.update(cx, |view, cx| view.simulate_transcript_silence(cx));
            assert!(view.read_with(cx, |view, _| !view.reports_turns()));

            view.update(cx, |view, cx| {
                view.simulate_followed_session(summary(AgentKind::Claude, TWO), cx);
            });

            assert!(
                view.read_with(cx, |view, _| view.reports_turns()),
                "a transcript that was never read has not yet proved silent"
            );
        }

        #[gpui::test]
        async fn a_transcript_that_never_marks_hands_the_tab_back_to_the_heuristic(
            cx: &mut TestAppContext,
        ) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            let (attention, _subscription) = count_events(&view, cx, |event| {
                matches!(event, AgentViewEvent::Attention)
            });
            view.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx);
            });
            assert!(view.read_with(cx, |view, _| view.reports_turns() && view.needs_attention()));
            assert_eq!(*attention.borrow(), 1);

            view.update(cx, |view, cx| view.simulate_transcript_silence(cx));

            view.read_with(cx, |view, _| {
                assert!(
                    !view.reports_turns(),
                    "the notifier reads this per event, so the pty edges count again"
                );
                assert!(
                    !view.needs_attention(),
                    "a badge must not stay lit off a transcript that is not being read"
                );
            });
            assert_eq!(*attention.borrow(), 2, "the badge going out is announced");

            view.update(cx, |view, cx| view.simulate_turn_marks(cx));
            assert!(
                view.read_with(cx, |view, _| view.reports_turns()),
                "marks arriving late prove the transcript works"
            );
            assert!(view.read_with(cx, |view, _| view.needs_attention()));
        }

        #[gpui::test]
        async fn a_tab_that_marks_normally_never_falls_back(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            view.update(cx, |view, cx| view.simulate_turn_marks(cx));
            view.update(cx, |view, cx| view.simulate_transcript_silence(cx));
            assert!(
                view.read_with(cx, |view, _| view.reports_turns()),
                "a tab that has produced marks is not one whose transcript is unreadable"
            );
        }

        #[gpui::test]
        async fn restarting_forgets_the_subagents_of_the_process_being_replaced(
            cx: &mut TestAppContext,
        ) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            let running = agent_sessions::SubagentSummary {
                id: "agent-bg".into(),
                kind: "reviewer".into(),
                description: "Review".into(),
                tool_use_id: "toolu_bg".into(),
                background: true,
                spawned_at: std::time::UNIX_EPOCH,
            };
            view.update(cx, |view, cx| {
                view.simulate_subagent_pass(vec![running], &[], cx);
            });
            view.update(cx, |view, cx| view.simulate_cli_ended(cx));
            assert!(
                view.read_with(cx, |view, _| view.any_subagent_running()),
                "the record outlives the process that left it open"
            );

            view.update(cx, |view, cx| view.end_previous_mode(cx));

            view.read_with(cx, |view, _| {
                assert!(!view.any_subagent_running());
                assert!(view.subagents.subagents().is_empty());
            });
        }

        #[gpui::test]
        async fn a_new_session_does_not_wear_the_old_ones_name(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            rename_to(&view, "my own name", cx);
            assert_eq!(
                view.read_with(cx, |view, _| view.tab_label()),
                SharedString::from("my own name")
            );

            view.update_in(cx, |view, window, cx| view.start_new_session(window, cx));

            view.read_with(cx, |view, _| {
                assert!(view.custom_name.is_none());
                assert!(view.session_id().is_none());
                assert_eq!(
                    view.tab_label(),
                    SharedString::from("Claude Code"),
                    "the tab is called after its agent again"
                );
            });
        }

        /// Clearing the conversation happens at an idle prompt. A tab in the middle
        /// of a turn that has gone quiet is a long build, and looking for a
        /// successor then is how it comes to take another session's transcript.
        #[gpui::test]
        async fn a_tab_in_the_middle_of_a_turn_does_not_look_for_a_successor(
            cx: &mut TestAppContext,
        ) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            view.update(cx, |view, cx| {
                view.simulate_cli_alive(true, cx);
                // Marks came, then stopped while the CLI kept writing.
                view.turn_silence.saw_marks();
                view.turn_silence
                    .observe(true, std::time::Duration::from_secs(30));
            });
            let search_skips = |view: &Entity<AgentView>, cx: &mut gpui::VisualTestContext| {
                view.update(cx, |view, cx| {
                    view.next_subagent_request(true, std::time::SystemTime::now(), cx)
                        .map(|request| request.search_skips().is_some())
                })
            };

            view.update(cx, |view, _| {
                view.turns.apply(TurnPass {
                    marks: &[agent_sessions::TurnMark::Prompt],
                    finished: &[],
                    live: true,
                    background_quiet_for: None,
                });
            });
            assert_eq!(
                search_skips(&view, cx),
                Some(false),
                "a turn is running, so nothing was cleared"
            );

            view.update(cx, |view, _| {
                view.turns.apply(TurnPass {
                    marks: &[
                        agent_sessions::TurnMark::EndTurn { message_id: None },
                        agent_sessions::TurnMark::TurnDuration {
                            background_pending: false,
                        },
                    ],
                    finished: &[],
                    live: true,
                    background_quiet_for: None,
                });
            });
            assert_eq!(
                search_skips(&view, cx),
                Some(true),
                "between turns, a transcript that stopped growing may have been left"
            );
        }

        /// Two tabs stalled in the same second find the same transcript, each
        /// with a list of what the other follows taken before the other moved.
        #[gpui::test]
        async fn two_tabs_never_follow_the_same_session(cx: &mut TestAppContext) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let first = resumed_tab(&workspace, &project, tracked(ONE), cx);
            let second = resumed_tab(&workspace, &project, tracked(TWO), cx);
            let (second_updates, _subscription) = count_events(&second, cx, |event| {
                matches!(event, AgentViewEvent::UpdateTab)
            });
            second.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx);
            });
            let third = "00000000-0000-4000-8000-000000000003";

            first.update(cx, |view, cx| {
                view.simulate_followed_session(summary(AgentKind::Claude, third), cx);
            });
            second.update(cx, |view, cx| {
                view.simulate_followed_session(summary(AgentKind::Claude, third), cx);
            });

            assert_eq!(
                first.read_with(cx, |view, _| view.session_id().map(str::to_owned)),
                Some(third.into())
            );
            second.read_with(cx, |view, _| {
                assert_eq!(
                    view.session_id(),
                    Some(TWO),
                    "the first tab got there first"
                );
                assert!(
                    view.needs_attention(),
                    "and nothing of this tab was reset for a move it did not make"
                );
            });
            assert_eq!(*second_updates.borrow(), 0);
        }

        /// The marks that bring a silent transcript back hold every turn it has
        /// had, the ones the pty heuristic announced among them. Taken as news
        /// they would announce the same turn a second time.
        #[gpui::test]
        async fn the_marks_that_end_a_fallback_are_the_past(cx: &mut TestAppContext) {
            use agent_sessions::TurnMark;
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            let (turns, _subscription) =
                count_events(&view, cx, |event| matches!(event, AgentViewEvent::Turn(_)));
            let a_turn = |reply: &str| {
                vec![
                    TurnMark::Prompt,
                    TurnMark::EndTurn {
                        message_id: Some(reply.into()),
                    },
                    TurnMark::TurnDuration {
                        background_pending: false,
                    },
                ]
            };

            // The transcript does not exist when the tab opens, so everything
            // written to it later is news -- until the tab has given up on it.
            view.update(cx, |view, cx| {
                view.simulate_transcript_pass(Vec::new(), 0, cx)
            });
            view.update(cx, |view, cx| view.simulate_transcript_silence(cx));
            assert!(view.read_with(cx, |view, _| !view.reports_turns()));

            view.update(cx, |view, cx| {
                view.simulate_transcript_pass(a_turn("m1"), 100, cx)
            });
            assert!(view.read_with(cx, |view, _| view.reports_turns()));
            assert_eq!(
                *turns.borrow(),
                0,
                "what was already there is not announced"
            );
            assert!(view.read_with(cx, |view, _| !view.needs_attention()));

            view.update(cx, |view, cx| {
                view.simulate_transcript_pass(a_turn("m2"), 200, cx)
            });
            assert_eq!(
                *turns.borrow(),
                2,
                "a turn written after that is a start and an end, as ever"
            );
            assert!(view.read_with(cx, |view, _| view.needs_attention()));
        }

        /// A store that, asked for any id, answers with the copy it was given,
        /// or fails when it was given none to fail with.
        struct HostStore(anyhow::Result<Option<agent_sessions::SessionSummary>>);

        impl SessionProvider for HostStore {
            fn agent(&self) -> AgentKind {
                AgentKind::Claude
            }
            fn availability(&self) -> agent_sessions::Availability {
                agent_sessions::Availability::Ready
            }
            fn list(&self) -> anyhow::Result<Vec<agent_sessions::SessionSummary>> {
                Ok(Vec::new())
            }
            fn find(&self, _id: &str) -> anyhow::Result<Option<agent_sessions::SessionSummary>> {
                match &self.0 {
                    Ok(found) => Ok(found.clone()),
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                }
            }
            fn new_session_command(
                &self,
                _id: &str,
                _cwd: &std::path::Path,
            ) -> Option<AgentCommand> {
                None
            }
            fn counts(
                &self,
                _session: &agent_sessions::SessionSummary,
            ) -> anyhow::Result<agent_sessions::SessionCounts> {
                Ok(agent_sessions::SessionCounts::default())
            }
            fn resume_command(
                &self,
                _session: &agent_sessions::SessionSummary,
                _fork: Fork,
            ) -> Option<AgentCommand> {
                None
            }
            fn deletion(
                &self,
                _session: &agent_sessions::SessionSummary,
            ) -> agent_sessions::Deletion {
                agent_sessions::Deletion::Nothing
            }
        }

        fn host_holding(
            found: anyhow::Result<Option<agent_sessions::SessionSummary>>,
        ) -> Option<AgentSessionHost> {
            Some(AgentSessionHost::Local(vec![Arc::new(HostStore(found))]))
        }

        fn copy(cwd: &str, log: Option<PathBuf>) -> agent_sessions::SessionSummary {
            agent_sessions::SessionSummary {
                cwd: PathBuf::from(cwd),
                log_path: log,
                ..summary(AgentKind::Claude, ONE)
            }
        }

        async fn resolve(
            intent: SessionIntent,
            anchor: Option<agent_sessions::SessionSummary>,
            host: Option<AgentSessionHost>,
            cx: &mut TestAppContext,
        ) -> SessionStart {
            resolve_session(
                &AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                &intent,
                anchor,
                Some(PathBuf::from("/default")),
                host,
                &mut cx.to_async(),
            )
            .await
            .0
        }

        fn args_of(start: SessionStart) -> Option<(Vec<String>, PathBuf)> {
            match start {
                SessionStart::Command(command) => Some((command.args, command.cwd)),
                SessionStart::Fresh | SessionStart::Gone => None,
            }
        }

        /// The host is where the session is, and for a remote project that is
        /// not this machine: what its store holds decides, never this one's.
        #[gpui::test]
        async fn a_tracked_tab_resumes_the_session_its_host_holds(cx: &mut TestAppContext) {
            let on_host = copy("/home/u/project", None);
            let start = resolve(
                SessionIntent::Tracked(ONE.into()),
                None,
                host_holding(Ok(Some(on_host))),
                cx,
            )
            .await;
            assert_eq!(
                args_of(start),
                Some((
                    vec!["--resume".to_string(), ONE.to_string()],
                    PathBuf::from("/home/u/project")
                )),
                "the session the host holds is resumed where it ran"
            );
        }

        /// The transcript a resumed session's mode is read from: the found
        /// session's own, and only from a store on this machine.
        #[gpui::test]
        async fn a_resumed_session_hands_back_its_transcript(cx: &mut TestAppContext) {
            let log = PathBuf::from("/home/u/.claude/projects/p/one.jsonl");
            let found = copy("/home/u/project", Some(log.clone()));
            let (_, transcript) = resolve_session(
                &AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                &SessionIntent::Tracked(ONE.into()),
                None,
                Some(PathBuf::from("/default")),
                host_holding(Ok(Some(found))),
                &mut cx.to_async(),
            )
            .await;
            assert_eq!(transcript, Some(log.clone()));

            let (_, transcript) = resolve_session(
                &AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                &SessionIntent::Tracked(ONE.into()),
                None,
                Some(PathBuf::from("/default")),
                host_holding(Ok(None)),
                &mut cx.to_async(),
            )
            .await;
            assert_eq!(transcript, None, "a session never written has no mode");

            let found = copy("/home/u/project", Some(log));
            let (_, transcript) = resolve_session(
                &AgentId::new(project::CODEX_AGENT_ID.to_string()),
                &SessionIntent::Tracked(ONE.into()),
                None,
                Some(PathBuf::from("/default")),
                host_holding(Ok(Some(found))),
                &mut cx.to_async(),
            )
            .await;
            assert_eq!(
                transcript, None,
                "only a Claude transcript records its permission mode"
            );
        }

        #[gpui::test]
        async fn a_fork_branches_off_the_source_its_host_holds(cx: &mut TestAppContext) {
            let source = copy("/home/u/project", None);
            let start = resolve(
                SessionIntent::Fork(ONE.into()),
                Some(source.clone()),
                host_holding(Ok(Some(source))),
                cx,
            )
            .await;
            assert_eq!(
                args_of(start),
                Some((
                    vec![
                        "--resume".to_string(),
                        ONE.to_string(),
                        "--fork-session".to_string()
                    ],
                    PathBuf::from("/home/u/project")
                ))
            );
        }

        /// A stored id is a claim, not a fact: the host says whether the CLI
        /// ever wrote that session. One it does not hold starts under the id,
        /// so the tab's next restart finds it.
        #[gpui::test]
        async fn a_tracked_tab_its_host_holds_nothing_for_starts_under_its_id(
            cx: &mut TestAppContext,
        ) {
            let start = resolve(
                SessionIntent::Tracked(ONE.into()),
                None,
                host_holding(Ok(None)),
                cx,
            )
            .await;
            assert_eq!(
                args_of(start),
                Some((
                    vec!["--session-id".to_string(), ONE.to_string()],
                    PathBuf::from("/default")
                ))
            );
        }

        #[gpui::test]
        async fn a_host_that_cannot_answer_starts_a_tab_fresh_and_loses_a_fork(
            cx: &mut TestAppContext,
        ) {
            let tracked = resolve(
                SessionIntent::Tracked(ONE.into()),
                None,
                host_holding(Err(anyhow::anyhow!("the remote server did not answer"))),
                cx,
            )
            .await;
            assert!(matches!(tracked, SessionStart::Fresh));
            let fork = resolve(
                SessionIntent::Fork(ONE.into()),
                None,
                host_holding(Err(anyhow::anyhow!("the remote server did not answer"))),
                cx,
            )
            .await;
            assert!(matches!(fork, SessionStart::Gone));
        }

        /// A collaboration guest's sessions are on a collaborator's machine,
        /// which nothing here can ask: nothing is looked up, anywhere.
        #[gpui::test]
        async fn a_tab_with_no_host_to_ask_starts_fresh_and_a_fork_is_gone(
            cx: &mut TestAppContext,
        ) {
            assert!(matches!(
                resolve(SessionIntent::Tracked(ONE.into()), None, None, cx).await,
                SessionStart::Fresh
            ));
            assert!(matches!(
                resolve(SessionIntent::Fork(ONE.into()), None, None, cx).await,
                SessionStart::Gone
            ));
            assert!(matches!(
                resolve(SessionIntent::Untracked, None, None, cx).await,
                SessionStart::Fresh
            ));
        }

        /// The same id under two project directories: the tab was opened onto
        /// one, and the host, asked by id, answers with the other.
        #[gpui::test]
        async fn a_tab_runs_the_copy_that_was_vetted_and_not_the_one_a_lookup_finds_first(
            cx: &mut TestAppContext,
        ) {
            let directory = tempfile::tempdir().unwrap();
            let vetted_log = directory.path().join("vetted.jsonl");
            std::fs::write(&vetted_log, "{}\n").unwrap();
            let vetted = copy("/inside/an/open/folder", Some(vetted_log));
            let other = copy("/outside/every/open/folder", None);

            let start = resolve(
                SessionIntent::Tracked(ONE.into()),
                Some(vetted),
                host_holding(Ok(Some(other))),
                cx,
            )
            .await;
            assert_eq!(
                args_of(start).map(|(_, cwd)| cwd),
                Some(PathBuf::from("/inside/an/open/folder")),
                "the CLI runs where the vetted copy ran"
            );
        }

        /// A transcript that grows by a hundred bytes per read, and remembers
        /// where each read began -- or fails every read, when told to.
        struct GrowingTranscript {
            reads_from: Arc<std::sync::Mutex<Vec<u64>>>,
            failing: bool,
        }

        impl SessionProvider for GrowingTranscript {
            fn agent(&self) -> AgentKind {
                AgentKind::Claude
            }
            fn availability(&self) -> agent_sessions::Availability {
                agent_sessions::Availability::Ready
            }
            fn list(&self) -> anyhow::Result<Vec<agent_sessions::SessionSummary>> {
                Ok(Vec::new())
            }
            fn find(&self, id: &str) -> anyhow::Result<Option<agent_sessions::SessionSummary>> {
                Ok(Some(summary(AgentKind::Claude, id)))
            }
            fn new_session_command(
                &self,
                _id: &str,
                _cwd: &std::path::Path,
            ) -> Option<AgentCommand> {
                None
            }
            fn counts(
                &self,
                _session: &agent_sessions::SessionSummary,
            ) -> anyhow::Result<agent_sessions::SessionCounts> {
                Ok(agent_sessions::SessionCounts::default())
            }
            fn transcript_progress(
                &self,
                _session: &agent_sessions::SessionSummary,
                from: u64,
            ) -> anyhow::Result<agent_sessions::TranscriptProgress> {
                if let Ok(mut reads_from) = self.reads_from.lock() {
                    reads_from.push(from);
                }
                if self.failing {
                    anyhow::bail!(mark("the remote server did not answer within 30s"));
                }
                Ok(agent_sessions::TranscriptProgress {
                    scanned_to: from + 100,
                    ..agent_sessions::TranscriptProgress::default()
                })
            }
            fn reports_turns(&self) -> bool {
                true
            }
            fn resume_command(
                &self,
                _session: &agent_sessions::SessionSummary,
                _fork: Fork,
            ) -> Option<AgentCommand> {
                None
            }
            fn deletion(
                &self,
                _session: &agent_sessions::SessionSummary,
            ) -> agent_sessions::Deletion {
                agent_sessions::Deletion::Nothing
            }
        }

        /// Starts the subagent loop of a live tab whose sessions are on
        /// `provider`'s host, and says where each read of the transcript began.
        async fn tracking_through(
            failing: bool,
            cx: &mut TestAppContext,
        ) -> (
            Entity<AgentView>,
            Arc<std::sync::Mutex<Vec<u64>>>,
            &mut gpui::VisualTestContext,
        ) {
            let (workspace, project, cx) = workspace_with_agents(cx).await;
            let view = resumed_tab(&workspace, &project, tracked(ONE), cx);
            let reads_from: Arc<std::sync::Mutex<Vec<u64>>> = Arc::default();
            let host = AgentSessionHost::Local(vec![Arc::new(GrowingTranscript {
                reads_from: reads_from.clone(),
                failing,
            })]);
            view.update(cx, |view, cx| {
                view.session_host = Some(host);
                view.simulate_cli_alive(true, cx);
                view.track_subagents(cx);
            });
            cx.run_until_parked();
            (view, reads_from, cx)
        }

        fn reads(reads_from: &Arc<std::sync::Mutex<Vec<u64>>>) -> Vec<u64> {
            reads_from
                .lock()
                .map(|reads_from| reads_from.clone())
                .unwrap_or_default()
        }

        /// The tab asks its own host, once per beat, from where the last
        /// answer stopped -- never a second request while one is out, and never
        /// the whole transcript again.
        #[gpui::test]
        async fn a_tab_reads_its_hosts_transcript_once_a_beat_from_where_it_stopped(
            cx: &mut TestAppContext,
        ) {
            let (_view, reads_from, cx) = tracking_through(false, cx).await;
            assert_eq!(reads(&reads_from), vec![0], "the first pass runs at once");

            for _ in 0..3 {
                cx.executor().advance_clock(SUBAGENT_SCAN_EVERY);
                cx.run_until_parked();
            }

            assert_eq!(reads(&reads_from), vec![0, 100, 200, 300]);
        }

        /// A host that does not answer is asked again on the next beat and no
        /// sooner: a failure does not turn the loop into a spin.
        #[gpui::test]
        async fn a_host_that_fails_every_read_is_asked_once_a_beat(cx: &mut TestAppContext) {
            let (_view, reads_from, cx) = tracking_through(true, cx).await;
            for _ in 0..3 {
                cx.executor().advance_clock(SUBAGENT_SCAN_EVERY);
                cx.run_until_parked();
            }
            assert_eq!(
                reads(&reads_from),
                vec![0, 0, 0, 0],
                "one read per beat, each from where nothing was read"
            );
        }

        /// A project cut off from its host has nothing to answer with: every
        /// request would wait out its deadline on a link that is down.
        #[gpui::test]
        async fn a_disconnected_project_is_not_asked_for_its_transcript(cx: &mut TestAppContext) {
            let (view, reads_from, cx) = tracking_through(false, cx).await;
            assert_eq!(reads(&reads_from), vec![0]);
            let project = view.read_with(cx, |view, _| view.project.clone());
            project.update(cx, |project, cx| {
                project.mark_as_collab_for_testing();
                project.disconnected_from_host(cx);
            });
            assert!(project.read_with(cx, |project, cx| project.is_disconnected(cx)));

            for _ in 0..3 {
                cx.executor().advance_clock(SUBAGENT_SCAN_EVERY);
                cx.run_until_parked();
            }

            assert_eq!(
                reads(&reads_from),
                vec![0],
                "nothing is read while the host is out of reach"
            );
        }

        #[gpui::test]
        async fn resuming_a_session_pins_the_tab_to_the_summary_it_was_given(
            cx: &mut TestAppContext,
        ) {
            let (workspace, _project, cx) = workspace_with_agents(cx).await;
            let session = agent_sessions::SessionSummary {
                cwd: std::env::temp_dir(),
                title: "vetted".into(),
                ..summary(AgentKind::Claude, ONE)
            };

            cx.update(|window, cx| {
                crate::resume_session(&workspace, &session, Fork::Continue, window, cx);
            });
            cx.run_until_parked();

            let anchor = workspace.read_with(cx, |workspace, cx| {
                workspace
                    .items_of_type::<AgentView>(cx)
                    .next()
                    .expect("the tab opened")
                    .read(cx)
                    .origin
                    .anchor
                    .clone()
            });
            assert_eq!(anchor, Some(session));
        }

        /// The check stats the session's folder, which is as slow as a stalled mount
        /// is. A task that is not ready until the executor runs it is one the
        /// foreground did not do.
        #[gpui::test]
        async fn whether_a_session_may_be_resumed_is_decided_off_the_foreground(
            cx: &mut TestAppContext,
        ) {
            let (_workspace, _project, cx) = workspace_with_agents(cx).await;
            let session = agent_sessions::SessionSummary {
                cwd: std::env::temp_dir(),
                ..summary(AgentKind::Claude, ONE)
            };

            let host = project::agent_session_host::AgentSessionHost::Local(
                agent_sessions::default_providers(),
            );
            let refusal =
                cx.update(|_, cx| crate::resume_refusal_on(&host, &session, Fork::Continue, cx));
            assert!(!refusal.is_ready(), "nothing was stat-ed on this thread");
            assert_eq!(refusal.await.expect("this machine answers"), None);
        }

        #[gpui::test]
        async fn resuming_a_session_whose_folder_is_gone_opens_nothing(cx: &mut TestAppContext) {
            let (workspace, _project, cx) = workspace_with_agents(cx).await;
            let session = agent_sessions::SessionSummary {
                cwd: std::env::temp_dir().join("agent-ui-resume-no-such-folder"),
                ..summary(AgentKind::Claude, ONE)
            };

            cx.update(|window, cx| {
                crate::resume_session(&workspace, &session, Fork::Continue, window, cx);
            });
            cx.run_until_parked();

            assert_eq!(agent_tabs(&workspace, cx), 0);
        }

        #[gpui::test]
        async fn two_requests_for_one_session_before_its_tab_exists_open_one_tab(
            cx: &mut TestAppContext,
        ) {
            let (workspace, _project, cx) = workspace_with_agents(cx).await;
            let open = |cx: &mut gpui::VisualTestContext| {
                workspace.update_in(cx, |workspace, window, cx| {
                    AgentView::open_tracked(
                        workspace,
                        project::CLAUDE_CODE_AGENT_ID,
                        tracked(ONE),
                        window,
                        cx,
                    );
                });
            };

            open(cx);
            open(cx);
            cx.run_until_parked();

            assert_eq!(
                agent_tabs(&workspace, cx),
                1,
                "a relay retry or a double tap must not put two CLIs on one transcript"
            );

            workspace.update_in(cx, |workspace, window, cx| {
                AgentView::open_tracked(
                    workspace,
                    project::CLAUDE_CODE_AGENT_ID,
                    tracked(TWO),
                    window,
                    cx,
                );
            });
            cx.run_until_parked();
            assert_eq!(
                agent_tabs(&workspace, cx),
                2,
                "another session is another tab"
            );
        }

        #[gpui::test]
        async fn a_session_is_claimed_the_moment_it_is_asked_for_and_released_once_its_tab_exists(
            cx: &mut TestAppContext,
        ) {
            let (workspace, _project, cx) = workspace_with_agents(cx).await;
            workspace.update_in(cx, |workspace, window, cx| {
                AgentView::open_tracked(
                    workspace,
                    project::CLAUDE_CODE_AGENT_ID,
                    tracked(ONE),
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.update(|_, cx| agent_tabs::claims_outstanding(cx)),
                1,
                "recorded before the deferred task runs, which is the whole point"
            );

            cx.run_until_parked();

            assert_eq!(
                cx.update(|_, cx| agent_tabs::claims_outstanding(cx)),
                0,
                "the tab itself answers for the session from here"
            );
        }

        /// The claim is for the gap before the tab exists, and a request whose
        /// window is closed in that gap never builds one. Left in place it would
        /// refuse every later request for the session until the process ended.
        #[gpui::test]
        async fn a_request_that_opens_nothing_still_releases_its_claim(cx: &mut TestAppContext) {
            let (workspace, _project, cx) = workspace_with_agents(cx).await;
            workspace.update_in(cx, |workspace, window, cx| {
                AgentView::open_tracked(
                    workspace,
                    project::CLAUDE_CODE_AGENT_ID,
                    tracked(ONE),
                    window,
                    cx,
                );
            });
            assert_eq!(cx.update(|_, cx| agent_tabs::claims_outstanding(cx)), 1);

            cx.update(|window, _| window.remove_window());
            cx.run_until_parked();

            assert_eq!(
                cx.cx.update(|cx| agent_tabs::claims_outstanding(cx)),
                0,
                "no tab came of it, and nothing may keep the session claimed"
            );
        }
    }
}

/// The sessions an automation or another agent started, by agent and id, and the
/// launches of theirs whose session is not known yet.
///
/// What such a session has read may be a stranger's text, so it goes on asking
/// in whichever tab opens it, until the user has it skip its prompts. Kept by
/// session and not by tab, whose row goes when the tab closes.
pub(crate) mod unattended_sessions {
    use super::persistence::AgentViewDb;
    use crate::permission_bypass::BypassHost;
    use agent_sessions::{AgentKind, SessionSummary};
    use collections::{HashMap, HashSet};
    use gpui::{App, AppContext as _, Global, Task};
    use serde::{Deserialize, Serialize};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use util::ResultExt as _;

    /// How many launches are kept. One that is over is done with at the next
    /// look on its host, which never comes for a host that is not opened again:
    /// past this many the oldest that no tab runs is dropped.
    pub(super) const KEPT_LAUNCHES: usize = 100;

    /// A launch nobody watches whose CLI did not say which session it writes. As
    /// long as it is on record, a session of its agent in its folder that is not
    /// one of `not_its_own` is taken for its.
    ///
    /// Told by what was there before and not by the time: the host's clock wrote
    /// that of a session, and it need not agree with this machine's.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub(crate) struct Launch {
        pub(super) agent: String,
        #[serde(with = "host_as_stored")]
        pub(super) host: BypassHost,
        /// As [`comparable`] has it.
        pub(super) folder: PathBuf,
        pub(super) account_home: Option<PathBuf>,
        /// Whether the agent host runs it, and it may so outlive the app.
        pub(super) hosted: bool,
        /// The sessions that were there before, and those the user made theirs.
        pub(super) not_its_own: HashSet<String>,
    }

    mod host_as_stored {
        use super::BypassHost;
        use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};

        pub fn serialize<S: Serializer>(
            host: &BypassHost,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match host {
                BypassHost::Local => None,
                BypassHost::Remote(identity) => Some(identity),
            }
            .serialize(serializer)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<BypassHost, D::Error> {
            let identity = Option::<String>::deserialize(deserializer)?;
            Ok(identity.map_or(BypassHost::Local, BypassHost::Remote))
        }
    }

    /// A launch to look for the sessions of.
    pub(super) struct ToLookFor {
        pub(super) id: String,
        pub(super) launch: Launch,
        /// Whether no tab runs it any more.
        pub(super) is_over: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Asks {
        No,
        /// It cannot be told who started the session.
        ThisTime,
        FromNowOn,
    }

    struct UnattendedSessions {
        sessions: HashSet<(String, String)>,
        /// Oldest first.
        launches: Vec<(String, Launch)>,
    }

    impl Global for UnattendedSessions {}

    /// The launches the tabs of this run of the app are running.
    #[derive(Default)]
    struct RunningLaunches(HashSet<String>);

    impl Global for RunningLaunches {}

    /// `path` in the form folders are compared in. A CLI writes down the folder
    /// the system says it is in, which on this machine has its links resolved
    /// and may be spelled unlike the project's. Another machine's is compared as
    /// it was written. Blocking.
    pub(super) fn comparable(path: &Path, is_local: bool) -> PathBuf {
        if is_local && let Ok(resolved) = dunce::canonicalize(path) {
            return resolved;
        }
        dunce::simplified(path).to_path_buf()
    }

    /// [`comparable`] for a folder on `host`.
    pub(super) fn folder_on(host: &BypassHost, path: &Path) -> PathBuf {
        comparable(path, *host == BypassHost::Local)
    }

    /// The sessions of `kind` in `folder`, which is [`comparable`]. Blocking.
    pub(super) fn sessions_in(
        sessions: &[SessionSummary],
        kind: AgentKind,
        folder: &Path,
        is_local: bool,
    ) -> Vec<Arc<str>> {
        let mut is_there = HashMap::default();
        sessions
            .iter()
            .filter(|session| session.agent == kind)
            .filter(|session| {
                *is_there
                    .entry(session.cwd.as_path())
                    .or_insert_with(|| comparable(&session.cwd, is_local) == folder)
            })
            .map(|session| session.id.clone())
            .collect()
    }

    /// Reads the record on first use, synchronously: a tab has to know before it
    /// starts its agent. `false` when it cannot be read.
    fn is_loaded(cx: &mut App) -> bool {
        if cx.has_global::<UnattendedSessions>() {
            return true;
        }
        let db = AgentViewDb::global(cx);
        let read = db
            .unattended_sessions()
            .and_then(|sessions| Ok((sessions, db.unattended_launches()?)));
        match read {
            Ok((sessions, launches)) => {
                let launches = launches
                    .into_iter()
                    .filter_map(|(id, launch)| Some((id, serde_json::from_str(&launch).log_err()?)))
                    .collect();
                cx.set_global(UnattendedSessions {
                    sessions: sessions.into_iter().collect(),
                    launches,
                });
                true
            }
            Err(error) => {
                log::error!("reading which agent sessions were started unattended: {error:#}");
                false
            }
        }
    }

    /// Whether the session is on record as one its CLI has to ask in.
    pub(crate) fn must_ask(agent: &str, session_id: &str, cx: &mut App) -> bool {
        // A record that cannot be read does not say that a person started it.
        !is_loaded(cx)
            || cx
                .global::<UnattendedSessions>()
                .sessions
                .contains(&(agent.to_string(), session_id.to_string()))
    }

    /// Whether the session has to be opened with its CLI asking: it is on
    /// record, or a launch that is may have begun it. `folder` is where it runs,
    /// when that is known.
    pub(crate) fn asks(
        agent: &str,
        host: Option<&BypassHost>,
        session_id: &str,
        folder: Option<&Path>,
        cx: &mut App,
    ) -> Asks {
        if !is_loaded(cx) {
            return Asks::ThisTime;
        }
        if must_ask(agent, session_id, cx) {
            return Asks::FromNowOn;
        }
        let folders: Vec<&Path> = cx
            .global::<UnattendedSessions>()
            .launches
            .iter()
            .filter(|(_, launch)| {
                launch.agent == agent
                    && Some(&launch.host) == host
                    && !launch.not_its_own.contains(session_id)
            })
            .map(|(_, launch)| launch.folder.as_path())
            .collect();
        let (false, Some(host)) = (folders.is_empty(), host) else {
            return Asks::No;
        };
        // A store may hold a session without saying where it ran.
        let Some(folder) = folder.filter(|folder| !folder.as_os_str().is_empty()) else {
            return Asks::ThisTime;
        };
        // On this thread, but only while such a launch is on record, and whoever
        // resumes a session has just found its folder to be there.
        if !folders.contains(&folder_on(host, folder).as_path()) {
            return Asks::No;
        }
        record(agent, session_id, cx);
        Asks::FromNowOn
    }

    pub(crate) fn record(agent: &str, session_id: &str, cx: &mut App) {
        set(agent, session_id, true, cx);
    }

    /// [`record`] for a CLI that is not to start before the task is done. Written
    /// also when the session is known to be on record: that write may have failed.
    pub(super) fn save(agent: String, id: String, cx: &mut App) -> Task<anyhow::Result<()>> {
        save_all(agent, vec![id], cx)
    }

    fn save_all(agent: String, ids: Vec<String>, cx: &mut App) -> Task<anyhow::Result<()>> {
        if is_loaded(cx) {
            let sessions = &mut cx.global_mut::<UnattendedSessions>().sessions;
            sessions.extend(ids.iter().map(|id| (agent.clone(), id.clone())));
        }
        let saved = AgentViewDb::global(cx).save_unattended_sessions(agent, ids);
        cx.background_spawn(saved)
    }

    /// The user had the session skip its prompts, so it is theirs, also when the
    /// launch that began it still runs.
    pub(crate) fn end(agent: &str, session_id: &str, cx: &mut App) {
        set(agent, session_id, false, cx);
        if !is_loaded(cx) {
            return;
        }
        let mut changed = Vec::new();
        for (id, launch) in &mut cx.global_mut::<UnattendedSessions>().launches {
            if launch.agent == agent && launch.not_its_own.insert(session_id.to_string()) {
                changed.push((id.clone(), launch.clone()));
            }
        }
        let db = AgentViewDb::global(cx);
        for (id, launch) in changed {
            if let Some(launch) = serde_json::to_string(&launch).log_err() {
                db.change_unattended_launch(id, launch);
            }
        }
    }

    fn set(agent: &str, session_id: &str, unattended: bool, cx: &mut App) {
        let session = (agent.to_string(), session_id.to_string());
        if is_loaded(cx) {
            let sessions = &mut cx.global_mut::<UnattendedSessions>().sessions;
            let changed = if unattended {
                sessions.insert(session.clone())
            } else {
                sessions.remove(&session)
            };
            if !changed {
                return;
            }
        }
        AgentViewDb::global(cx).set_session_unattended(session.0, session.1, unattended);
    }

    /// Puts a launch on record under `id`: on disk once the task is done, unless
    /// that fails.
    pub(super) fn begin(id: String, launch: Launch, cx: &mut App) -> Task<anyhow::Result<()>> {
        let stored = match serde_json::to_string(&launch) {
            Ok(stored) => stored,
            Err(error) => return Task::ready(Err(error.into())),
        };
        if is_loaded(cx) {
            let running = cx.default_global::<RunningLaunches>().0.clone();
            let launches = &mut cx.global_mut::<UnattendedSessions>().launches;
            launches.push((id.clone(), launch));
            let mut dropped = Vec::new();
            while launches.len() > KEPT_LAUNCHES
                && let Some(oldest) = launches.iter().position(|(id, _)| !running.contains(id))
            {
                dropped.push(launches.remove(oldest).0);
            }
            let db = AgentViewDb::global(cx);
            for id in dropped {
                log::warn!("the sessions of an agent nobody watched were never looked for");
                db.forget_unattended_launch(id);
            }
        }
        let db = AgentViewDb::global(cx);
        cx.background_spawn(async move { db.save_unattended_launch(id, stored).await })
    }

    /// Whether the launch `id` is on record. One that cannot be read may be.
    pub(super) fn is_on_record(id: &str, cx: &mut App) -> bool {
        !is_loaded(cx)
            || cx
                .global::<UnattendedSessions>()
                .launches
                .iter()
                .any(|(launch, _)| launch == id)
    }

    /// Says whether a tab runs the launch `id`.
    pub(super) fn set_running(id: &str, runs: bool, cx: &mut App) {
        let running = &mut cx.default_global::<RunningLaunches>().0;
        if runs {
            running.insert(id.to_string());
        } else {
            running.remove(id);
        }
    }

    /// The launches on `host` a look is for: `own`, and those no tab runs.
    pub(super) fn to_look_for(
        host: &BypassHost,
        own: Option<&str>,
        cx: &mut App,
    ) -> Vec<ToLookFor> {
        if !is_loaded(cx) {
            return Vec::new();
        }
        let running = cx.default_global::<RunningLaunches>().0.clone();
        cx.global::<UnattendedSessions>()
            .launches
            .iter()
            .filter(|(_, launch)| launch.host == *host)
            .map(|(id, launch)| ToLookFor {
                id: id.clone(),
                launch: launch.clone(),
                is_over: !running.contains(id),
            })
            .filter(|look| look.is_over || Some(look.id.as_str()) == own)
            .collect()
    }

    /// Puts those of `sessions`, found in the folder of the launch `id`, on
    /// record that are its. Which are is read now: the user may have made one
    /// theirs since the look began. Until the task is done the launch is all that
    /// tells of them on disk, also of one an earlier look has found.
    pub(super) fn save_written(
        id: &str,
        sessions: &[Arc<str>],
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        if !is_loaded(cx) {
            return Task::ready(Ok(()));
        }
        let launches = &cx.global::<UnattendedSessions>().launches;
        let Some((_, launch)) = launches.iter().find(|(launch, _)| launch == id) else {
            return Task::ready(Ok(()));
        };
        let agent = launch.agent.clone();
        let written: Vec<String> = sessions
            .iter()
            .filter(|session| !launch.not_its_own.contains(session.as_ref()))
            .map(|session| session.to_string())
            .collect();
        if written.is_empty() {
            return Task::ready(Ok(()));
        }
        save_all(agent, written, cx)
    }

    /// Done with the launch `id`, unless a tab has taken it up meanwhile.
    pub(super) fn settle(id: &str, cx: &mut App) {
        if cx.default_global::<RunningLaunches>().0.contains(id) || !is_loaded(cx) {
            return;
        }
        cx.global_mut::<UnattendedSessions>()
            .launches
            .retain(|(launch, _)| launch != id);
        AgentViewDb::global(cx).forget_unattended_launch(id.to_string());
    }

    /// Has the next look read the database, as after a restart of the app.
    #[cfg(test)]
    pub(crate) fn forget_loaded(cx: &mut App) {
        if cx.has_global::<UnattendedSessions>() {
            cx.remove_global::<UnattendedSessions>();
        }
        cx.default_global::<RunningLaunches>().0.clear();
    }
}

pub(crate) mod persistence {
    use anyhow::Context as _;
    use db::{
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use futures::channel::oneshot;
    use util::ResultExt as _;
    use workspace::{ItemId, WorkspaceDb, WorkspaceId};

    /// One row of `agent_views`.
    ///
    /// A struct rather than a tuple because the tuple had already reached three
    /// fields of which two were `String` — a four-field version would be a shape
    /// where swapping two arguments compiles and restores the wrong thing.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AgentViewRow {
        pub agent: String,
        pub mode: String,
        pub name: Option<String>,
        /// `None` for a tab with no session identity, and for every row written
        /// before the column existed.
        pub session_id: Option<String>,
        /// What that session was called when the tab opened onto it. `None` for a
        /// tab with no session identity, for a session that had no title yet, and
        /// for every row written before the column existed.
        pub session_title: Option<String>,
        /// The agent left running for this tab, as `hosted` writes it. `None`
        /// for one that ends with the app.
        pub hosted: Option<String>,
        /// Whether it was started by nobody, and so asks whatever its checkout
        /// is set to.
        pub keeps_prompts: bool,
    }

    pub struct AgentViewDb(ThreadSafeConnection);

    impl Domain for AgentViewDb {
        const NAME: &str = stringify!(AgentViewDb);

        const MIGRATIONS: &[&str] = &[
            // What `SerializableItem for AgentView` writes an agent tab into.
            //
            // It backed that impl while the agent lived among the editor's tabs,
            // then sat unread from `c056596` — which moved the agent into a dock,
            // where the workspace's item-restore machinery does not reach — until
            // the agent rejoined those tabs and the impl came back with it.
            //
            // The table survived that round trip only because these migrations
            // are append-only: editing a past one orphans every install that has
            // already run it. That is also why the custom name arrives as an
            // `ALTER` below rather than a fourth column here.
            sql!(
                CREATE TABLE agent_views(
                    workspace_id INTEGER,
                    item_id INTEGER UNIQUE,

                    agent TEXT,
                    mode TEXT,

                    PRIMARY KEY(workspace_id, item_id),
                    FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                    ON DELETE CASCADE
                ) STRICT;
            ),
            // Deliberately without a workspace: this is how the person likes to
            // work with an agent, and that travels with them from project to
            // project rather than belonging to one.
            sql!(
                CREATE TABLE agent_preferences(
                    agent TEXT PRIMARY KEY,

                    mode TEXT,
                    width REAL
                ) STRICT;
            ),
            // The name the user gave this session, appended rather than folded
            // into the `CREATE TABLE` above for the reason stated there.
            //
            // Nullable, and read as such: most tabs are never renamed, and a
            // blank string is not the same answer as "never named".
            sql!(
                ALTER TABLE agent_views ADD COLUMN name TEXT;
            ),
            // The session this tab belongs to, so reopening the app puts it back
            // on that conversation rather than on a fresh one.
            //
            // One column, and only the id. The arguments that resume it are
            // derivable from the id through the agent's own session provider,
            // which is the single place that knows each CLI's flags — storing
            // them here would mean a row spawning a stale command the day one of
            // those flags changes, with nothing to catch it. The directory comes
            // back with the session the provider finds.
            //
            // Nullable and read as such: every row written before this column
            // existed has no id, and NULL is a different answer from "".
            sql!(
                ALTER TABLE agent_views ADD COLUMN session_id TEXT;
            ),
            // What the session was called when a tab opened onto it.
            //
            // Stored rather than looked up, unlike the resume arguments argued
            // about above, and the distinction is the point: those are a function
            // of *code* and go stale when a CLI's flags change. This is a function
            // of *time*. The index re-summarises a transcript as it grows, so
            // asking again after a restart answers a different question -- "what
            // is it called now" -- and the tab would rename itself under the
            // reader. Once the next message lands, this column holds the only
            // copy of what the tab was called.
            //
            // Nullable and read as such: every row written before this column
            // existed has no title, and NULL is a different answer from "".
            sql!(
                ALTER TABLE agent_views ADD COLUMN session_title TEXT;
            ),
            // The name the user gave a session, keyed by the session rather than
            // by the tab showing it.
            //
            // `agent_views.name` goes when its tab closes, so a session renamed,
            // closed and reopened from a list came back under its transcript's
            // title. Without a workspace for the same reason: the session is the
            // same conversation whichever window reopens it.
            sql!(
                CREATE TABLE agent_session_names(
                    session_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL
                ) STRICT;
            ),
            // The permission mode a session was last running in, keyed by the
            // session for the reason the names above are.
            //
            // The transcript records a mode too, but it records whatever the CLI
            // was started in, including a default this editor fell back to when
            // a bypass could not be restored -- after which every launch read
            // the default back. This holds what the user chose.
            sql!(
                CREATE TABLE agent_session_modes(
                    session_id TEXT PRIMARY KEY,
                    mode TEXT NOT NULL
                ) STRICT;
            ),
            // When a mode was written down, so the newer of it and the
            // transcript wins: the record is kept on turn ends and exits, and a
            // mode changed after the last of those is only in the transcript.
            // `fell_back` marks a bypass whose launch ran in the default
            // instead, whose transcript lines past `transcript_len` are that
            // default and not the user's.
            sql!(
                ALTER TABLE agent_session_modes ADD COLUMN transcript_len INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE agent_session_modes ADD COLUMN fell_back INTEGER NOT NULL DEFAULT 0;
            ),
            // How to find the tab's agent again when it went on running after
            // the app was quit. JSON, because it is only ever read whole.
            sql!(
                ALTER TABLE agent_views ADD COLUMN hosted TEXT;
            ),
            // Said of tabs started by another agent or an automation.
            sql!(
                ALTER TABLE agent_views ADD COLUMN keeps_prompts INTEGER NOT NULL DEFAULT 0;
            ),
            // The sessions an automation or another agent started, which ask in
            // whichever tab opens them. Not a column of a tab's row, which goes
            // with the tab.
            sql!(
                CREATE TABLE agent_unattended_sessions(
                    agent TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    PRIMARY KEY(agent, session_id)
                ) STRICT;
            ),
            // Those of them whose session is not known yet: JSON, because it is
            // only ever read whole. Written before the agent runs, so that what
            // it wrote is still found when the app did not live to look.
            sql!(
                CREATE TABLE agent_unattended_launches(
                    id TEXT PRIMARY KEY,
                    launch TEXT NOT NULL
                ) STRICT;
            ),
        ];
    }

    db::static_connection!(AgentViewDb, [WorkspaceDb]);

    /// A session's permission mode as this editor wrote it down.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct StoredMode {
        pub mode: String,
        /// The transcript's length when this was written. A mode line the
        /// transcript gains after it is newer, and wins.
        pub transcript_len: u64,
        /// Written by a launch that could not restore this mode -- a bypass --
        /// and ran in the default instead. Whatever the transcript gains after
        /// `transcript_len` is that fallback, not the user's choice, and does
        /// not win.
        pub fell_back: bool,
    }

    impl AgentViewDb {
        /// The mode this agent was last left in, if it ever has been.
        ///
        /// Nullable: someone can have opened an agent without ever choosing a
        /// mode for it.
        ///
        /// The row still carries a `width`, which nothing reads or writes any
        /// more — the dock owns the column's width now. The column stays
        /// because these migrations are append-only and a past one may not be
        /// edited without orphaning every install that already ran it.
        pub fn preferences(&self, agent: String) -> anyhow::Result<Option<Option<String>>> {
            let sql_stmt = sql!(
                SELECT mode FROM agent_preferences WHERE agent = ?
            );
            self.select_row_bound::<String, Option<String>>(sql_stmt)?(agent)
        }

        pub async fn save_mode(&self, agent: String, mode: String) -> anyhow::Result<()> {
            self.write(move |connection| {
                Self::ensure_row(connection, &agent)?;
                let sql_stmt = sql!(
                    UPDATE agent_preferences SET mode = ? WHERE agent = ?
                );
                let mut query = connection.exec_bound::<(String, String)>(sql_stmt)?;
                query((mode, agent)).context(format!(
                    "exec_bound failed to execute or parse for: {}",
                    sql_stmt
                ))
            })
            .await
        }

        /// Writes down one agent tab, so the workspace can put it back.
        ///
        /// `INSERT OR REPLACE` is safe here where it would not be on
        /// `agent_preferences`: this row has one writer, and it sets every
        /// column it has.
        pub async fn save_agent(
            &self,
            item_id: ItemId,
            workspace_id: WorkspaceId,
            row: AgentViewRow,
        ) -> anyhow::Result<()> {
            self.write(move |connection| {
                let sql_stmt = sql!(
                    INSERT OR REPLACE INTO agent_views(item_id, workspace_id, agent, mode, name, session_id, session_title, hosted, keeps_prompts)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                );
                let mut query = connection.exec_bound::<(
                    ItemId,
                    WorkspaceId,
                    String,
                    String,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    bool,
                )>(sql_stmt)?;
                query((
                    item_id,
                    workspace_id,
                    row.agent,
                    row.mode,
                    row.name,
                    row.session_id,
                    row.session_title,
                    row.hosted,
                    row.keeps_prompts,
                ))
                .context(format!(
                    "exec_bound failed to execute or parse for: {}",
                    sql_stmt
                ))
            })
            .await
        }

        /// What a tab was left as.
        pub fn get_agent(
            &self,
            item_id: ItemId,
            workspace_id: WorkspaceId,
        ) -> anyhow::Result<AgentViewRow> {
            let sql_stmt = sql!(
                SELECT agent, mode, name, session_id, session_title, hosted, keeps_prompts FROM agent_views WHERE item_id = ? AND workspace_id = ?
            );
            let row = self.select_row_bound::<(ItemId, WorkspaceId), (
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                bool,
            )>(sql_stmt)?((item_id, workspace_id))?
            .context("no agent tab was recorded under that item")?;
            Ok(AgentViewRow {
                agent: row.0,
                mode: row.1,
                name: row.2,
                session_id: row.3,
                session_title: row.4,
                hosted: row.5,
                keeps_prompts: row.6,
            })
        }

        /// Every session the user has named.
        pub fn session_names(&self) -> anyhow::Result<Vec<(String, String)>> {
            self.select::<(String, String)>(sql!(
                SELECT session_id, name FROM agent_session_names
            ))?()
        }

        /// Names a session, or forgets its name when `name` is `None`.
        pub async fn save_session_name(
            &self,
            session_id: String,
            name: Option<String>,
        ) -> anyhow::Result<()> {
            self.write(move |connection| match name {
                Some(name) => {
                    let sql_stmt = sql!(
                        INSERT OR REPLACE INTO agent_session_names(session_id, name) VALUES (?, ?)
                    );
                    connection.exec_bound::<(String, String)>(sql_stmt)?((session_id, name))
                        .context(format!(
                            "exec_bound failed to execute or parse for: {}",
                            sql_stmt
                        ))
                }
                None => {
                    let sql_stmt = sql!(
                        DELETE FROM agent_session_names WHERE session_id = ?
                    );
                    connection.exec_bound::<String>(sql_stmt)?(session_id).context(format!(
                        "exec_bound failed to execute or parse for: {}",
                        sql_stmt
                    ))
                }
            })
            .await
        }

        /// The permission mode `session_id` was last running in, if one was
        /// written down.
        pub fn session_mode(&self, session_id: String) -> anyhow::Result<Option<StoredMode>> {
            let row = self.select_row_bound::<String, (String, u64, bool)>(sql!(
                SELECT mode, transcript_len, fell_back FROM agent_session_modes WHERE session_id = ?
            ))?(session_id)?;
            Ok(row.map(|(mode, transcript_len, fell_back)| StoredMode {
                mode,
                transcript_len,
                fell_back,
            }))
        }

        pub async fn save_session_mode(
            &self,
            session_id: String,
            record: StoredMode,
        ) -> anyhow::Result<()> {
            self.write(move |connection| {
                let sql_stmt = sql!(
                    INSERT OR REPLACE INTO agent_session_modes(session_id, mode, transcript_len, fell_back)
                    VALUES (?, ?, ?, ?)
                );
                connection.exec_bound::<(String, String, u64, bool)>(sql_stmt)?((
                    session_id,
                    record.mode,
                    record.transcript_len,
                    record.fell_back,
                ))
                .context(format!(
                    "exec_bound failed to execute or parse for: {}",
                    sql_stmt
                ))
            })
            .await
        }

        /// [`Self::save_session_mode`], leaving a mode already written down
        /// for `session_id` as it is.
        pub async fn save_session_mode_if_absent(
            &self,
            session_id: String,
            record: StoredMode,
        ) -> anyhow::Result<()> {
            self.write(move |connection| {
                let sql_stmt = sql!(
                    INSERT OR IGNORE INTO agent_session_modes(session_id, mode, transcript_len, fell_back)
                    VALUES (?, ?, ?, ?)
                );
                connection.exec_bound::<(String, String, u64, bool)>(sql_stmt)?((
                    session_id,
                    record.mode,
                    record.transcript_len,
                    record.fell_back,
                ))
                .context(format!(
                    "exec_bound failed to execute or parse for: {}",
                    sql_stmt
                ))
            })
            .await
        }

        /// Every session on record as started with nobody watching, as its
        /// agent and id.
        pub fn unattended_sessions(&self) -> anyhow::Result<Vec<(String, String)>> {
            self.select::<(String, String)>(sql!(
                SELECT agent, session_id FROM agent_unattended_sessions
            ))?()
        }

        /// Puts a session on that record or takes it off. The write is queued by
        /// the call itself, so that two of them land in the order they were made.
        pub fn set_session_unattended(&self, agent: String, session_id: String, unattended: bool) {
            drop(self.write(move |connection| {
                let sql_stmt = if unattended {
                    sql!(
                        INSERT OR IGNORE INTO agent_unattended_sessions(agent, session_id)
                        VALUES (?, ?)
                    )
                } else {
                    sql!(
                        DELETE FROM agent_unattended_sessions WHERE agent = ? AND session_id = ?
                    )
                };
                connection
                    .exec_bound::<(String, String)>(sql_stmt)
                    .and_then(|mut query| query((agent, session_id)))
                    .context("recording whether a session was started unattended")
                    .log_err();
            }));
        }

        /// Puts sessions on that record, and says whether they are there. Queued
        /// by the call itself, as [`Self::set_session_unattended`] is.
        pub fn save_unattended_sessions(
            &self,
            agent: String,
            session_ids: Vec<String>,
        ) -> impl Future<Output = anyhow::Result<()>> + use<> {
            let (sender, receiver) = oneshot::channel();
            drop(self.write(move |connection| {
                let saved = connection
                    .exec_bound::<(String, String)>(sql!(
                        INSERT OR IGNORE INTO agent_unattended_sessions(agent, session_id)
                        VALUES (?, ?)
                    ))
                    .and_then(|mut insert| {
                        session_ids
                            .into_iter()
                            .try_for_each(|session_id| insert((agent.clone(), session_id)))
                    })
                    .context("saving which sessions were started unattended");
                sender.send(saved).ok();
            }));
            async move { receiver.await.context("the write queue closed")? }
        }

        /// Every launch on record whose sessions are not known yet, as its id
        /// and what is known of it, oldest first.
        pub fn unattended_launches(&self) -> anyhow::Result<Vec<(String, String)>> {
            self.select::<(String, String)>(sql!(
                SELECT id, launch FROM agent_unattended_launches ORDER BY rowid
            ))?()
        }

        pub async fn save_unattended_launch(
            &self,
            id: String,
            launch: String,
        ) -> anyhow::Result<()> {
            self.write(move |connection| {
                let sql_stmt = sql!(
                    INSERT OR REPLACE INTO agent_unattended_launches(id, launch) VALUES (?, ?)
                );
                connection.exec_bound::<(String, String)>(sql_stmt)?((id, launch)).context(format!(
                    "exec_bound failed to execute or parse for: {}",
                    sql_stmt
                ))
            })
            .await
        }

        /// Changes what is known of a launch, if it is still on record. Queued
        /// by the call itself, as [`Self::set_session_unattended`] is.
        pub fn change_unattended_launch(&self, id: String, launch: String) {
            drop(self.write(move |connection| {
                connection
                    .exec_bound::<(String, String)>(sql!(
                        UPDATE agent_unattended_launches SET launch = ? WHERE id = ?
                    ))
                    .and_then(|mut query| query((launch, id)))
                    .context("changing an unattended launch")
                    .log_err();
            }));
        }

        /// Takes a launch off the record. Queued by the call itself, as
        /// [`Self::set_session_unattended`] is.
        pub fn forget_unattended_launch(&self, id: String) {
            drop(self.write(move |connection| {
                connection
                    .exec_bound::<String>(sql!(
                        DELETE FROM agent_unattended_launches WHERE id = ?
                    ))
                    .and_then(|mut query| query(id))
                    .context("forgetting an unattended launch")
                    .log_err();
            }));
        }

        /// Forgets the modes of sessions that were deleted, and that nobody
        /// watched them, in one write.
        pub async fn forget_session_modes(&self, session_ids: Vec<String>) -> anyhow::Result<()> {
            if session_ids.is_empty() {
                return Ok(());
            }
            self.write(move |connection| {
                for sql_stmt in [
                    sql!(
                        DELETE FROM agent_session_modes WHERE session_id = ?
                    ),
                    sql!(
                        DELETE FROM agent_unattended_sessions WHERE session_id = ?
                    ),
                ] {
                    let mut delete = connection.exec_bound::<String>(sql_stmt)?;
                    for session_id in &session_ids {
                        delete(session_id.clone()).context(format!(
                            "exec_bound failed to execute or parse for: {}",
                            sql_stmt
                        ))?;
                    }
                }
                Ok(())
            })
            .await
        }

        /// Drops the rows of tabs the workspace did not bring back.
        pub async fn delete_unloaded(
            &self,
            workspace_id: WorkspaceId,
            alive_items: Vec<ItemId>,
        ) -> anyhow::Result<()> {
            let placeholders = alive_items
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            let query = format!(
                "DELETE FROM agent_views WHERE workspace_id = ? AND item_id NOT IN ({placeholders})"
            );
            self.write(move |connection| {
                let mut statement = db::sqlez::statement::Statement::prepare(connection, query)?;
                let mut next_index = statement.bind(&workspace_id, 1)?;
                for id in alive_items {
                    next_index = statement.bind(&id, next_index)?;
                }
                statement.exec()
            })
            .await
        }

        /// Insert-then-update rather than one upsert: the two writers set different
        /// columns, and `INSERT OR REPLACE` would have each of them blank the
        /// other's value on the way past.
        fn ensure_row(
            connection: &db::sqlez::connection::Connection,
            agent: &str,
        ) -> anyhow::Result<()> {
            let sql_stmt = sql!(
                INSERT OR IGNORE INTO agent_preferences(agent) VALUES (?)
            );
            let mut query = connection.exec_bound::<String>(sql_stmt)?;
            query(agent.to_string()).context(format!(
                "exec_bound failed to execute or parse for: {}",
                sql_stmt
            ))
        }
    }
}
