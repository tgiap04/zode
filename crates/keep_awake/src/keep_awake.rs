//! Keeps the display lit while an agent is producing an answer -- or, on a
//! switch turned on by hand, for as long as a window is open.
//!
//! The question is narrower than it looks, and there are two ways to get it
//! wrong, one behind the other.
//!
//! The first: an agent tab stays open after its CLI exits -- `agent_ui`'s
//! `agent_task` sets `HideStrategy::Never` on purpose, so the transcript
//! survives for reading. "A tab is open" is not "an agent is alive", and a lock
//! keyed on the former would pin the display on for the rest of the session.
//!
//! The second, and the one that survived the first fix: a CLI sitting at its
//! prompt waiting for you to type is alive and doing nothing. Holding the
//! display for it means walking away from an idle agent and coming back to a
//! screen that never slept. So the lock follows output actually arriving, and
//! not merely a live process.
//!
//! That question is [`AgentView::is_answering`](agent_ui::AgentView::is_answering)'s
//! to answer, and this module asks it rather than reassembling it. The
//! distinction matters: the raw
//! [`is_responding`](agent_ui::AgentView::is_responding) beside it counts pty
//! writes only, and an agent that hands its work to subagents goes quiet while
//! they think -- a CLI waiting on one repaints a spinner once or twice a second,
//! under that threshold, so the display used to sleep in the middle of work the
//! user was waiting for. `is_answering` already folds a running subagent in, and
//! already gates it on the CLI being alive so a subagent record stranded by a
//! killed process cannot pin the display on. Reading the settled answer keeps
//! that rule in one place instead of two crates deriving it separately.
//!
//! That answer is sampled rather than announced, so it is polled, and only
//! while some tab has a live CLI. A tab with none costs nothing: no timer, no
//! lock, no wake. The poll is also why [`RESPONDING_GRACE`] exists -- an agent
//! reading a file or waiting on a model writes nothing for seconds at a time,
//! and a lock taken and dropped across every one of those pauses would be worse
//! than no lock at all.
//!
//! Tabs arriving and leaving still come through
//! `workspace::Event::{ItemAdded, ItemRemoved}`, and the power source is re-read
//! on its own timer: pulling the charger raises no event this process can see.
//! That timer is tied to working agents rather than to holding the lock,
//! because on battery there is a working agent and no lock, and something still
//! has to notice the charger going back in.
//!
//! A plain terminal tab -- centre or dock, with no agent behind it -- obeys the
//! same output rule rather than a liveness one, and deliberately has no
//! substitute for "is the foreground process still running". A shell sitting at
//! its prompt has no `TaskStatus` and writes nothing, so it already fails the
//! rate test on its own; adding a foreground-process-group check would cost real
//! complexity for a case the output rule already gets right. Three cases were
//! checked before settling on this:
//!
//! - **Typing echo.** Roughly eight characters a second is a fast typist's
//!   pace, and crossing the threshold while typing changes nothing: the OS
//!   already resets its own idle timer on keystrokes, and the hold still
//!   expires [`RESPONDING_GRACE`] after the last one.
//! - **Idle repaint.** An `RPROMPT` clock, a `tmux` status line, `top`, `htop`
//!   repaint at one or two hertz -- under the threshold, so they rightly decline
//!   to hold. A TUI animating above that rate does hold, and it is genuinely
//!   producing output.
//! - **A process-group liveness check would be stale exactly when it matters.**
//!   The information such a check would read only refreshes when output is
//!   already flowing -- precisely when the rate rule has already answered, and
//!   stale the rest of the time. It would add a second source of truth that
//!   agrees with the first when correct and lies when it disagrees.
//!
//! A later change must not reach for that heuristic to "fix" a case the rate
//! rule already covers.
//!
//! `keep_system_awake` is for the user who wants agents to go on and the screen
//! to turn off: while the display is not being held, a working agent -- not a
//! terminal -- holds off system sleep instead, under the same battery rule.
//!
//! Beside the rate rule sits a manual switch, `keep_display_awake_always`, that
//! holds the display for as long as a window is open. It is the user's word
//! rather than a guess about what needs the screen, so neither output nor
//! battery ends it -- and it is read in the same `sync`, so the lock still has
//! one owner.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use agent_ui::{AgentView, RESPONDING_WINDOW, responding_at};
use gpui::{
    Action as _, Anchor, App, Context, DisplayWakeLock, Entity, EntityId, IntoElement, Render,
    SharedString, Subscription, Task, WeakEntity, Window, actions, div,
};
use i18n::{t, tr};
use settings::{RegisterSetting, Settings, SettingsContent, SettingsStore};
use terminal_view::TerminalView;
use terminal_view::terminal_panel::{TerminalPanel, TerminalPanelEvent};
use ui::prelude::*;
use ui::{ContextMenu, IconPosition, PopoverMenu, Tooltip};
use workspace::{StatusItemView, Workspace};

/// Whether the display may be held awake at all.
///
/// Read through `try_get` with a `true` fallback so a context without a settings
/// store -- a test, or startup before settings load -- behaves like the default
/// rather than silently turning the feature off.
#[derive(RegisterSetting)]
pub struct KeepDisplayAwakeSetting(pub bool);

impl Settings for KeepDisplayAwakeSetting {
    fn from_settings(content: &SettingsContent) -> Self {
        Self(content.keep_display_awake.unwrap())
    }
}

impl KeepDisplayAwakeSetting {
    fn is_enabled(cx: &App) -> bool {
        Self::try_get(cx).map(|setting| setting.0).unwrap_or(true)
    }
}

/// Whether the display is held awake for as long as a window is open, whatever
/// the tabs are doing.
///
/// Read through `try_get` with a `false` fallback. Like
/// [`KeepDisplayAwakeSetting`], the fallback is the shipped default -- here
/// that means a context with no settings store never holds the display on a
/// switch nobody turned on.
#[derive(RegisterSetting)]
pub struct KeepDisplayAwakeAlwaysSetting(pub bool);

impl Settings for KeepDisplayAwakeAlwaysSetting {
    fn from_settings(content: &SettingsContent) -> Self {
        Self(content.keep_display_awake_always.unwrap())
    }
}

impl KeepDisplayAwakeAlwaysSetting {
    fn is_enabled(cx: &App) -> bool {
        Self::try_get(cx).map(|setting| setting.0).unwrap_or(false)
    }
}

/// Whether the computer is kept from sleeping while an agent works, the display
/// being free to turn off.
#[derive(RegisterSetting)]
pub struct KeepSystemAwakeSetting(pub bool);

impl Settings for KeepSystemAwakeSetting {
    fn from_settings(content: &SettingsContent) -> Self {
        Self(content.keep_system_awake.unwrap())
    }
}

impl KeepSystemAwakeSetting {
    fn is_enabled(cx: &App) -> bool {
        Self::try_get(cx).map(|setting| setting.0).unwrap_or(false)
    }
}

actions!(
    keep_awake,
    [
        /// Keeps the display awake for as long as a window is open, whatever
        /// the tabs are doing -- or stops doing so.
        ToggleAlwaysOn,
    ]
);

/// Registers the command-palette action. Only called where the platform can
/// hold the display at all, for the same reason the indicator is only built
/// there: a switch that can never do anything is worse than no switch.
pub fn init(cx: &mut App) {
    cx.on_action(|_: &ToggleAlwaysOn, cx| toggle_always_on(cx));
}

/// Flips the always-on switch in the user's settings file. The setting is the
/// only state: every `KeepAwake` reads it on the change, so one write moves the
/// lock and the icon in every window together.
fn toggle_always_on(cx: &App) {
    // Read inside the update rather than when this is called. Writes are
    // queued and applied in order, so a read taken here would miss one still
    // in the queue -- two presses in quick succession would both write "on".
    settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, |content, cx| {
        content.keep_display_awake_always = Some(!KeepDisplayAwakeAlwaysSetting::is_enabled(cx));
    });
}

/// The OS-visible reason for a hold taken because the always-on switch is on.
const ALWAYS_ON_REASON: &str = "the display is kept awake until turned off";

/// Why the display is, or is not, being held awake.
///
/// One value rather than a handful of booleans on the indicator, because the
/// menu has to say *which* reason: "off" and "on battery" and "this platform
/// cannot" all look identical as a dimmed icon, and a dimmed icon with no
/// explanation is the thing people file bugs about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// A lock is held, for a tab producing output or because the always-on
    /// switch is on.
    Holding,
    /// Only the computer is kept awake, for a working agent; the display may
    /// turn off.
    HoldingSystem,
    /// Nothing is producing output, so there is nothing to hold it for.
    Idle,
    /// Only the computer is to be kept awake, and no agent is working.
    NoAgentWorking,
    /// An agent is working, but the machine is on battery.
    OnBattery,
    /// The user turned every switch off.
    Disabled,
    /// Everything says yes and the request was still refused.
    ///
    /// Not the same as "this platform has no implementation" -- `crates/zode` asks
    /// `App::can_keep_display_awake` first and does not build this entity at all
    /// where the answer is no, so a platform without an actuator has no
    /// indicator rather than a dimmed one. What is left here is a platform that
    /// claimed it could and then failed, which is worth showing rather than
    /// hiding.
    Unsupported,
}

/// How often the power source is re-read while a lock is held.
///
/// A minute is chosen because the worst case of being late is a display that
/// stays lit for up to a minute after the charger comes out, which is a cost
/// nobody can perceive as a bug. Anything shorter buys nothing and wakes the
/// process more often.
const POWER_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// How long to leave a failed acquisition alone before trying again.
///
/// `sync` is reachable from `observe_global::<SettingsStore>`, which fires on
/// *any* settings change anywhere in the app, and from the 60-second
/// `power_check` timer. Without a cooldown, a machine whose session bus never
/// answers (or whose ScreenSaver service refuses) pays the acquisition
/// attempt's up-to-250ms foreground stall on every single one of those --
/// which on an unrelated settings edit is a UI hitch with no connection to
/// anything the user just did. Thirty seconds is long enough that normal
/// editing does not retrigger the stall, short enough that a bus which comes
/// back (e.g. a session started before `dbus` finished starting) is picked up
/// without a restart.
const FAILED_ACQUISITION_COOLDOWN: Duration = Duration::from_secs(30);

/// How often each live tab is asked whether it is answering.
///
/// Matched to the window `is_responding` counts over: sampling slower than the
/// window would step over quiet gaps that never happened, and faster would ask
/// the same question twice about the same second.
const ACTIVITY_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// How long an agent goes on counting as answering after its last output.
///
/// An agent reading a file, running a command or waiting on a model writes
/// nothing for seconds at a time. Releasing the lock into each of those pauses
/// and taking it back afterwards would flap the display's wake state through a
/// single answer -- and each acquisition can cost a foreground stall. A minute
/// covers the pauses that happen inside one answer and still lets the display
/// sleep on time once the answer is finished.
const RESPONDING_GRACE: Duration = Duration::from_secs(60);

/// The glyph on the bar. An open eye for "the display is being kept awake";
/// `BoltOutlined` is the CPU figure's glyph in the footprint item beside it, and
/// two meanings on one glyph is how a status bar stops being readable.
pub(crate) const KEEP_AWAKE_ICON: IconName = IconName::Eye;

/// Holds one display-wake lock for as long as an agent is producing an answer,
/// or the always-on switch is on -- and, where the display is left to turn off,
/// one system-wake lock for as long as an agent works.
pub struct KeepAwake {
    holds: Holds,
    watched: HashMap<EntityId, Watched>,
    _workspace: Subscription,
    /// Bound once `workspace::Event::PanelAdded` names the terminal dock --
    /// `None` until then, since the panel does not exist when `new` runs.
    _terminal_panel: Option<Subscription>,
    _settings: Subscription,
    /// Re-reads the power source while a tab is producing output, and asks
    /// again for an always-on hold the OS refused. Does not exist otherwise --
    /// an idle editor must not wake for this.
    power_check: Option<Task<()>>,
    /// Asks each live tab whether it is answering. Exists only while some tab
    /// has a live CLI, so an editor with no agent running wakes for nothing.
    activity_check: Option<Task<()>>,
}

/// The bookkeeping half, kept apart from the wiring that feeds it.
///
/// Separate because this is where the mistakes live -- taking a lock twice,
/// releasing it while another agent is still working, never releasing it at all
/// -- and because a `Terminal` cannot be driven from a test without spawning a
/// real process. Split this way, every lock-lifetime rule is exercised by a test
/// (see the module's tests), and what stays uncovered is one straight-line read
/// of `TaskStatus` in `reread` below.
#[derive(Default)]
struct Holds {
    display: HeldLock,
    /// Never held together with `display`: a lit display already keeps the
    /// computer awake.
    system: HeldLock,
    /// The agent tabs whose CLI is still running. Keyed by tab because the common
    /// operation is removing one known tab when its CLI exits, and the value is
    /// that tab's label, which is what both the lock's reason and the indicator's
    /// tooltip want.
    ///
    /// Bounded by the number of open agent tabs: every insert is matched either
    /// by the completion task or by `ItemRemoved`.
    running: HashMap<EntityId, SharedString>,
    /// Which of `running` are terminal tabs rather than agents.
    terminals: HashSet<EntityId>,
}

/// One kind of wake lock, and the memory of its last refusal.
#[derive(Default)]
struct HeldLock {
    lock: Option<DisplayWakeLock>,
    /// When the most recent acquisition attempt was refused, so that an
    /// identical call is left alone for `FAILED_ACQUISITION_COOLDOWN` instead
    /// of being retried on every settings change. Cleared as soon as the
    /// situation changes in a way that could plausibly change the outcome.
    last_failed_at: Option<Instant>,
}

impl HeldLock {
    /// Takes or drops the lock to match `wanted`. Returns whether it changed
    /// hands.
    fn follow(
        &mut self,
        wanted: bool,
        now: Instant,
        acquire: impl FnOnce() -> Option<DisplayWakeLock>,
        refusal: impl FnOnce(),
    ) -> bool {
        if !wanted {
            // Clearing the latch here, rather than only on a timeout, is what
            // makes the setting being toggled or the charger coming back count
            // as "something that could plausibly change the outcome": the next
            // time this becomes eligible again it is treated as a fresh
            // attempt, not a retry still in cooldown.
            self.last_failed_at = None;
            return self.lock.take().is_some();
        }
        // Already held. Deliberately not retaken to refresh the reason: the name
        // is fixed when the OS assertion is created, so a second agent starting
        // leaves `pmset` naming the first one. The indicator reads `holders()`
        // and stays correct; churning the assertion to fix a debug string is not
        // worth a release-and-recreate.
        if self.lock.is_some() {
            return false;
        }
        if let Some(last_failed_at) = self.last_failed_at
            && now - last_failed_at < FAILED_ACQUISITION_COOLDOWN
        {
            // Still cooling down from a refusal, and nothing about the
            // situation has changed since. Skip the attempt rather than pay
            // its foreground stall for a call almost certain to fail again.
            return false;
        }
        self.lock = acquire();
        if self.lock.is_none() {
            // Logged on the first refusal only. The always-on hold is retried
            // every minute for as long as it is on, and a machine with nothing
            // answering the request would otherwise log the same line forever.
            if self.last_failed_at.is_none() {
                refusal();
            }
            self.last_failed_at = Some(now);
            return false;
        }
        self.last_failed_at = None;
        true
    }
}

/// What is kept alive per watched tab.
struct Watched {
    /// What kind of tab this is, and what following it takes.
    source: Source,
    /// When this tab was last seen producing output. `None` for a tab that has
    /// not answered since it started -- which is every tab that is merely
    /// sitting at its prompt.
    last_answered: Option<Instant>,
}

/// The two kinds of tab this module holds the display awake for, and what each
/// one takes to follow.
///
/// An agent's CLI can exit out from under an open tab, so that source awaits a
/// completion the way `agent_ui` already tracks it. A terminal has no such
/// signal to await -- see the module doc's note on the foreground-pgid
/// heuristic -- so its source is nothing more than the tab to poll.
enum Source {
    /// An agent tab.
    Agent {
        /// The tab itself, so the activity poll can ask it whether it is
        /// answering. Weak: the workspace owns the tab, and a strong handle
        /// here would keep a closed one alive.
        view: WeakEntity<AgentView>,
        /// Fires when the tab's state changes. An agent begins as
        /// `State::Starting` and only later holds a terminal, so the terminal
        /// has to be picked up on a later notification rather than when the
        /// tab is added.
        _view: Subscription,
        /// Which terminal `completion` is waiting on. Identity, not a flag,
        /// because `AgentView::restart` puts a brand new terminal in the same
        /// tab.
        terminal: Option<EntityId>,
        /// Awaits this tab's CLI exiting. `None` until a running terminal is
        /// seen, so a tab that never starts one costs nothing.
        completion: Option<Task<()>>,
    },
    /// A terminal tab, centre or dock.
    Terminal {
        /// Weak for the same reason as `Agent::view`: the workspace or the
        /// panel owns the tab.
        view: WeakEntity<TerminalView>,
        /// Arms the poll the instant output starts, rather than waiting for a
        /// tick of a poll that does not exist yet. Only starts it -- `settled`
        /// is the one place that decides whether it keeps running.
        _wakeup: Subscription,
    },
}

/// Whether a tab needs to be looked at again, given what is being awaited.
///
/// A free function so the rule can be tested without a terminal. The rule exists
/// because of `AgentView::restart` (reached from a mode switch, and from the
/// screen shown once a missing CLI is installed): it drops the old terminal and
/// starts a new one in the same tab. Asking merely "is a completion task
/// running" answers yes for the *dead* terminal's task, so the restarted agent
/// would be skipped and never hold the display again for the life of that tab.
/// Whether a tab still counts as answering, given when it last was.
///
/// A free function so the grace can be asserted without a terminal, a poll or
/// a clock: the rule is the whole difference between a lock that follows one
/// answer and a lock that flaps through it.
fn still_answering(last_answered: Option<Instant>, now: Instant) -> bool {
    last_answered.is_some_and(|at| now.duration_since(at) < RESPONDING_GRACE)
}

fn needs_rereading(awaited: Option<EntityId>, current: Option<EntityId>) -> bool {
    awaited != current
}

impl Holds {
    /// Records that `id` is working. Returns whether the lock changed hands.
    fn set(&mut self, id: EntityId, label: SharedString, cx: &App) -> bool {
        self.running.insert(id, label);
        self.sync(cx)
    }

    /// [`Self::set`] for a terminal tab, which is not an agent working.
    fn set_terminal(&mut self, id: EntityId, label: SharedString, cx: &App) -> bool {
        self.terminals.insert(id);
        self.set(id, label, cx)
    }

    /// Records that `id` is no longer working. Returns whether the lock changed.
    fn clear(&mut self, id: EntityId, cx: &App) -> bool {
        self.terminals.remove(&id);
        if self.running.remove(&id).is_none() {
            return false;
        }
        self.sync(cx)
    }

    /// The labels of the agents among `running`.
    fn working_agents(&self) -> impl Iterator<Item = &SharedString> {
        self.running
            .iter()
            .filter(|(id, _)| !self.terminals.contains(id))
            .map(|(_, label)| label)
    }

    /// Brings the locks in line with `running` and the switches. The only place
    /// a lock is taken or dropped, so there is exactly one answer to "why is the
    /// machine awake".
    fn sync(&mut self, cx: &App) -> bool {
        // The always-on switch is read first because it overrides everything
        // after it, battery included: it was turned on by hand. Below it, the
        // cheapest test comes first and is the one true most of the time -- with
        // nothing producing output there is nothing to ask the OS -- and
        // `on_battery` is only consulted when a lock would otherwise be held.
        let always = KeepDisplayAwakeAlwaysSetting::is_enabled(cx);
        let display_wanted = always
            || (!self.running.is_empty()
                && KeepDisplayAwakeSetting::is_enabled(cx)
                && cx.on_battery() != Some(true));
        let system_wanted = !display_wanted
            && self.working_agents().next().is_some()
            && KeepSystemAwakeSetting::is_enabled(cx)
            && cx.can_keep_system_awake()
            && cx.on_battery() != Some(true);

        let now = cx.background_executor().now();
        let display_reason = if always {
            ALWAYS_ON_REASON.to_string()
        } else {
            self.reason()
        };
        let display_changed = self.display.follow(
            display_wanted,
            now,
            || cx.keep_display_awake(&display_reason),
            || log::warn!("this platform refused to keep the display awake ({display_reason})"),
        );
        let system_reason = self.system_reason();
        let system_changed = self.system.follow(
            system_wanted,
            now,
            || cx.keep_system_awake(&system_reason),
            || log::warn!("this platform refused to keep the computer awake ({system_reason})"),
        );
        display_changed || system_changed
    }

    /// Why the display is or is not held. Read by the indicator and its menu.
    ///
    /// **The lock is asked first, and that ordering is the whole point.** A held
    /// lock is ground truth: the OS assertion exists and the screen will not
    /// sleep, whatever the other conditions say. Everything below it only
    /// explains an *absence*.
    ///
    /// Reading `on_battery()` before the lock is the tempting order and it lies.
    /// `sync` re-reads the power source on events and on a 60-second timer, while
    /// this runs on every frame, so for up to a minute after the charger comes out
    /// the lock is still held and a live battery read is already `true`. In that
    /// window the earlier order reported "paused on battery" over a display that
    /// was demonstrably still being held awake -- an explanation contradicting
    /// what `pmset -g assertions` would show.
    ///
    /// Below the lock, the order is the order the reasons matter in: the
    /// switches are the user's own answer, and `Unsupported` is what is left
    /// when every reason to hold is true and there is still no lock. The
    /// always-on switch is every reason to hold on its own -- it outranks
    /// output, battery and the automatic switch in `sync` -- so with it on and
    /// no lock, the only explanation is a refusal.
    fn status(&self, cx: &App) -> Status {
        if self.display.lock.is_some() {
            return Status::Holding;
        }
        if self.system.lock.is_some() {
            return Status::HoldingSystem;
        }
        let always = KeepDisplayAwakeAlwaysSetting::is_enabled(cx);
        let display = KeepDisplayAwakeSetting::is_enabled(cx);
        let system = KeepSystemAwakeSetting::is_enabled(cx) && cx.can_keep_system_awake();
        if !always && !display && !system {
            return Status::Disabled;
        }
        if always {
            return Status::Unsupported;
        }
        if display && self.running.is_empty() {
            return Status::Idle;
        }
        if !display && self.working_agents().next().is_none() {
            return Status::NoAgentWorking;
        }
        if cx.on_battery() == Some(true) {
            Status::OnBattery
        } else {
            Status::Unsupported
        }
    }

    fn system_reason(&self) -> String {
        let mut agents = self.working_agents();
        match (agents.next(), agents.count()) {
            (Some(name), 0) => format!("{name} is working"),
            (Some(_), others) => format!("{} agents are working", others + 1),
            (None, _) => "an agent is working".to_string(),
        }
    }

    fn reason(&self) -> String {
        let count = self.running.len();
        match (self.running.values().next(), count) {
            (Some(name), 1) => format!("{name} is producing output"),
            (Some(_), count) => format!("{count} tabs are producing output"),
            (None, _) => "a tab is producing output".to_string(),
        }
    }
}

impl KeepAwake {
    /// `workspace` and `handle` are the same workspace twice over, deliberately.
    /// This runs from `initialize_workspace`, which is inside an `observe_new` on
    /// `Workspace` -- so the entity is mid-update and `handle.read(cx)` would
    /// panic with "cannot read workspace::Workspace while it is already being
    /// updated", taking about thirty of the editor's own tests with it. The
    /// borrow already in hand is the only way to look at the existing tabs; the
    /// handle is for subscribing, which does not read.
    pub fn new(workspace: &Workspace, handle: &Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(handle, |this, workspace, event, cx| match event {
            workspace::Event::ItemAdded { item } => {
                if let Some(view) = item.act_as::<AgentView>(cx) {
                    this.watch(view, cx);
                }
                // A terminal landing in a centre pane comes through here too --
                // `TerminalPanel` keeps its own panes and never reaches this
                // event, but the workspace's own panes do. Re-scanning rather
                // than reading `item` again also picks up any tab this event
                // does not itself describe.
                this.rescan(&workspace, cx);
            }
            workspace::Event::ItemRemoved { item_id } => {
                this.forget(*item_id, cx);
                this.rescan(&workspace, cx);
            }
            workspace::Event::PanelAdded(panel) => {
                // The dock's own terminals have no other way to reach this
                // module -- see the module doc on `TerminalPanelEvent`. The
                // panel does not exist yet when `new` runs, so this is the
                // only place its own subscription can be taken.
                if let Ok(panel) = panel.clone().downcast::<TerminalPanel>() {
                    let workspace = workspace.downgrade();
                    this._terminal_panel = Some(cx.subscribe(&panel, move |this, _, event, cx| {
                        let TerminalPanelEvent::TerminalsChanged = event;
                        if let Some(workspace) = workspace.upgrade() {
                            this.rescan(&workspace, cx);
                        }
                    }));
                }
                this.rescan(&workspace, cx);
            }
            _ => {}
        });

        // Turning the setting off has to let go of a lock already held, not merely
        // stop the next one from being taken.
        let settings = cx.observe_global::<SettingsStore>(|this, cx| {
            let changed = this.holds.sync(cx);
            this.settled(changed, cx);
        });

        let mut this = Self {
            holds: Holds::default(),
            watched: HashMap::default(),
            _workspace: subscription,
            _terminal_panel: None,
            _settings: settings,
            power_check: None,
            activity_check: None,
        };
        // Tabs restored from the last session exist before this entity does, so
        // the subscription above would never hear about them. The dock's own
        // panel is not one of them -- it is registered after this runs, and its
        // own `PanelAdded` arm picks it up once it exists.
        let existing: Vec<_> = workspace.items_of_type::<AgentView>(cx).collect();
        for view in existing {
            this.watch(view, cx);
        }
        let terminals: Vec<_> = workspace.items_of_type::<TerminalView>(cx).collect();
        for view in terminals {
            this.watch_terminal(view, cx);
        }
        // A saved always-on switch has no later settings change to take the lock
        // on, and neither does one turned on while the icon was hidden: the
        // status bar builds this entity afresh each time the row is shown again.
        // `settled` then arms the retry if the OS refused it -- at login the
        // session bus may not be answering yet.
        this.holds.sync(cx);
        this.settled(false, cx);
        this
    }

    /// Whether the display is being held awake. The indicator reads this.
    pub fn is_holding(&self) -> bool {
        self.holds.display.lock.is_some()
    }

    /// The tabs currently keeping the display awake, for the tooltip.
    pub fn holders(&self) -> impl Iterator<Item = &SharedString> {
        self.holds.running.values()
    }

    /// Why the display is or is not held, for the indicator and its menu.
    pub fn status(&self, cx: &App) -> Status {
        self.holds.status(cx)
    }

    /// Asks every live tab whether it is answering, and moves the lock to match.
    ///
    /// Deliberately not through `settled`: this runs from the activity timer,
    /// and `settled` may drop that very timer from inside itself. Only `sync`
    /// runs here -- the paths that end a tab's CLI cancel the timer on their
    /// own.
    fn sample_activity(&mut self, cx: &mut Context<Self>) {
        // The executor's clock, not the wall clock: `settled`'s eligibility and
        // this grace both have to move together under `advance_clock`, or a
        // test can expire one and not the other.
        let now = cx.background_executor().now();
        let mut answering: Vec<(EntityId, SharedString)> = Vec::new();
        let mut quiet: Vec<EntityId> = Vec::new();
        let mut terminals: HashSet<EntityId> = HashSet::new();

        for (id, watched) in &mut self.watched {
            let label = match &watched.source {
                Source::Agent { view, .. } => {
                    let Some(view) = view.upgrade() else {
                        quiet.push(*id);
                        continue;
                    };
                    let agent = view.read(cx);
                    if agent.is_answering() {
                        watched.last_answered = Some(now);
                    }
                    agent.tab_label()
                }
                Source::Terminal { view, .. } => {
                    let Some(view) = view.upgrade() else {
                        quiet.push(*id);
                        continue;
                    };
                    let terminal = view.read(cx).terminal().read(cx);
                    if responding_at(terminal.pty_writes_within(RESPONDING_WINDOW)) {
                        watched.last_answered = Some(now);
                    }
                    terminals.insert(*id);
                    terminal.title(true).into()
                }
            };
            if still_answering(watched.last_answered, now) {
                answering.push((*id, label));
            } else {
                quiet.push(*id);
            }
        }

        // Applied after the walk rather than inside it: `set` and `clear` reach
        // the settings store and the platform, and neither can be called while
        // `watched` is still borrowed.
        let mut changed = false;
        for (id, label) in answering {
            changed |= if terminals.contains(&id) {
                self.holds.set_terminal(id, label, cx)
            } else {
                self.holds.set(id, label, cx)
            };
        }
        for id in quiet {
            changed |= self.holds.clear(id, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Whether some watched tab still has something that could start producing
    /// output, which is what keeps the activity poll running.
    ///
    /// A tab that is alive and quiet holds nothing, and it is exactly the one
    /// the poll has to keep asking about, so this is not "is a tab holding" --
    /// that question is `holds.running`. An agent's surrogate is its CLI being
    /// alive; a terminal has no such signal (see the module doc), so its
    /// surrogate is recent output, which falls to zero on its own once
    /// [`RESPONDING_GRACE`] elapses -- the same clock the lock's own grace
    /// uses, so the poll and the lock expire together rather than one outliving
    /// the other.
    fn any_live(&self, cx: &App) -> bool {
        self.watched.values().any(|w| match &w.source {
            Source::Agent { completion, .. } => completion.is_some(),
            Source::Terminal { view, .. } => view.upgrade().is_some_and(|view| {
                view.read(cx)
                    .terminal()
                    .read(cx)
                    .pty_writes_within(RESPONDING_GRACE)
                    > 0
            }),
        })
    }

    /// Applies a change in `holds`, keeping the power-check timer's existence tied
    /// to `power_check_wanted`: whether any agent is working, or an always-on
    /// hold is waiting on a refusal. Every caller that touches `holds` goes
    /// through here, so there is one place where the timer can leak or go missing.
    ///
    /// Tied to *working agents* and not to *holding the lock*, which is the
    /// tempting version and is wrong: on battery there is an agent working and no
    /// lock, and something still has to notice the charger going back in. Keyed
    /// on the lock, the watcher would die with the release it performed and the
    /// hold would never come back.
    fn settled(&mut self, changed: bool, cx: &mut Context<Self>) {
        if !self.any_live(cx) {
            self.activity_check = None;
        } else if self.activity_check.is_none() {
            self.activity_check = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(ACTIVITY_CHECK_INTERVAL)
                        .await;
                    let live = this.update(cx, |this, cx| {
                        this.sample_activity(cx);
                        let live = this.any_live(cx);
                        // Cleared here, on the loop's own way out, rather than
                        // left for a later `settled` to notice: a `Task` still
                        // sitting in this field after its loop already
                        // returned would read as "still polling" to
                        // `is_polling`, and would stop `settled` from ever
                        // spawning a replacement once something worth polling
                        // shows up again.
                        if !live {
                            this.activity_check = None;
                        }
                        live
                    });
                    if !matches!(live, Ok(true)) {
                        break;
                    }
                }
            }));
        }

        if !self.power_check_wanted(cx) {
            // Dropping the task cancels it. Safe from here because every path
            // that reaches this is a different task from the timer's own.
            self.power_check = None;
        } else if self.power_check.is_none() {
            self.power_check = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(POWER_CHECK_INTERVAL).await;
                    // Deliberately not `settled`: that could drop this very task
                    // from inside itself. Only `sync` runs here.
                    let wanted = this.update(cx, |this, cx| {
                        if this.holds.sync(cx) {
                            cx.notify();
                        }
                        let wanted = this.power_check_wanted(cx);
                        // Cleared on the loop's own way out, for the same reason
                        // `activity_check` is: a retried always-on hold that
                        // succeeds ends this loop with no other path to notice,
                        // and a finished task left in the field would stop
                        // `settled` from ever arming a new one.
                        if !wanted {
                            this.power_check = None;
                        }
                        wanted
                    });
                    if !matches!(wanted, Ok(true)) {
                        break;
                    }
                }
            }));
        }
        if changed {
            cx.notify();
        }
    }

    /// Whether the power-check timer has anything to do. A tab producing
    /// output needs it because the charger can come and go under it. An
    /// always-on hold the OS refused needs it because nothing else would ask
    /// again: no tab is driving `sync`, and a settings change may never come.
    fn power_check_wanted(&self, cx: &App) -> bool {
        !self.holds.running.is_empty()
            || (self.holds.display.lock.is_none() && KeepDisplayAwakeAlwaysSetting::is_enabled(cx))
    }

    fn watch(&mut self, view: Entity<AgentView>, cx: &mut Context<Self>) {
        let id = view.entity_id();
        if self.watched.contains_key(&id) {
            return;
        }
        let subscription = cx.observe(&view, |this, view, cx| this.reread(view, cx));
        self.watched.insert(
            id,
            Watched {
                source: Source::Agent {
                    view: view.downgrade(),
                    _view: subscription,
                    terminal: None,
                    completion: None,
                },
                last_answered: None,
            },
        );
        self.reread(view, cx);
    }

    /// Picks up one terminal tab, centre or dock. Unlike an agent tab, there is
    /// nothing to await here -- see the module doc on why a terminal has no
    /// liveness signal beyond its own output -- so this only arms the poll the
    /// moment output starts.
    fn watch_terminal(&mut self, view: Entity<TerminalView>, cx: &mut Context<Self>) {
        let id = view.entity_id();
        if self.watched.contains_key(&id) {
            return;
        }
        let terminal = view.read(cx).terminal().clone();
        let wakeup = cx.subscribe(&terminal, |this, _terminal, event, cx| {
            if matches!(event, terminal::Event::Wakeup) && this.activity_check.is_none() {
                this.settled(false, cx);
            }
        });
        self.watched.insert(
            id,
            Watched {
                source: Source::Terminal {
                    view: view.downgrade(),
                    _wakeup: wakeup,
                },
                last_answered: None,
            },
        );
    }

    /// Re-enumerates every terminal tab, centre and dock, adding any new one and
    /// dropping any that no longer exists.
    ///
    /// A full sweep rather than reading the triggering event's own payload: the
    /// dock's `TerminalsChanged` carries none on purpose (see its own doc), and
    /// re-enumerating both sides from scratch is simpler than two bespoke paths
    /// that have to agree.
    fn rescan(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        let mut views: Vec<Entity<TerminalView>> = workspace
            .read(cx)
            .items_of_type::<TerminalView>(cx)
            .collect();
        if let Some(panel) = workspace.read(cx).panel::<TerminalPanel>(cx) {
            for pane in panel.read(cx).panes() {
                views.extend(pane.read(cx).items_of_type::<TerminalView>());
            }
        }

        let live: HashSet<EntityId> = views.iter().map(Entity::entity_id).collect();
        for view in views {
            self.watch_terminal(view, cx);
        }

        let stale: Vec<EntityId> = self
            .watched
            .iter()
            .filter(|(id, watched)| {
                matches!(watched.source, Source::Terminal { .. }) && !live.contains(id)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.forget(id, cx);
        }
    }

    fn forget(&mut self, id: EntityId, cx: &mut Context<Self>) {
        // Dropping `Watched` cancels the completion task, which is what stops a
        // closed tab from reporting back into a map it has left.
        self.watched.remove(&id);
        let changed = self.holds.clear(id, cx);
        self.settled(changed, cx);
    }

    /// Reads one tab's terminal and starts awaiting its exit if it is working.
    fn reread(&mut self, view: Entity<AgentView>, cx: &mut Context<Self>) {
        let id = view.entity_id();
        if !self.watched.contains_key(&id) {
            return;
        }

        let agent = view.read(cx);
        let terminal = agent
            .terminal()
            .map(|terminal_view| terminal_view.read(cx).terminal().clone());
        let terminal_id = terminal.as_ref().map(|terminal| terminal.entity_id());

        let awaited = self
            .watched
            .get(&id)
            .and_then(|watched| match &watched.source {
                Source::Agent { terminal, .. } => *terminal,
                Source::Terminal { .. } => None,
            });
        if !needs_rereading(awaited, terminal_id) {
            return;
        }

        // `Unknown` means the terminal went away without reporting an exit code.
        // Counted as not working: releasing a moment early costs a display that
        // sleeps on time, while holding on a status nobody will ever update pins
        // the display on until the window closes. The rule lives on `AgentView`
        // so the sidebar's "which agents are running here" asks the same
        // question this does, and gets the same answer.
        let working = agent.is_working(cx);

        // Dropping any previous completion cancels the waiter on the terminal that
        // has just been replaced.
        if let Some(Watched {
            source:
                Source::Agent {
                    completion,
                    terminal,
                    ..
                },
            ..
        }) = self.watched.get_mut(&id)
        {
            *completion = None;
            *terminal = terminal_id;
        }

        let Some(terminal) = terminal.filter(|_| working) else {
            let changed = self.holds.clear(id, cx);
            self.settled(changed, cx);
            return;
        };

        let completion = terminal.read(cx).wait_for_completed_task(cx);
        let task = cx.spawn(async move |this, cx| {
            completion.await;
            this.update(cx, |this, cx| {
                // Cleared so a later restart in this same tab is picked up rather
                // than mistaken for the terminal already being awaited.
                if let Some(Watched {
                    source:
                        Source::Agent {
                            completion,
                            terminal,
                            ..
                        },
                    last_answered,
                }) = this.watched.get_mut(&id)
                {
                    *completion = None;
                    *terminal = None;
                    *last_answered = None;
                }
                let changed = this.holds.clear(id, cx);
                this.settled(changed, cx);
            })
            .ok();
        });
        if let Some(Watched {
            source: Source::Agent { completion, .. },
            ..
        }) = self.watched.get_mut(&id)
        {
            *completion = Some(task);
        }
        // A live CLI makes this tab eligible, and nothing more. Whether it is
        // *answering* is what the lock follows, and only the poll can see that:
        // an agent waiting at its prompt is alive and doing nothing.
        let changed = false;
        self.settled(changed, cx);
    }
}

#[cfg(test)]
impl KeepAwake {
    /// Whether the activity poll is currently running. An accessor rather than
    /// a `pub(crate)` field, so a test proves the poll stopped through the same
    /// question `settled` itself asks rather than reaching past it.
    fn is_polling(&self) -> bool {
        self.activity_check.is_some()
    }
}

impl Status {
    /// The one line the menu shows under the toggle.
    fn explanation(self) -> &'static str {
        match self {
            Status::Holding => t("The display is being held awake"),
            Status::HoldingSystem => t("The computer is kept awake; the display may turn off"),
            Status::Idle => t("Nothing is producing output"),
            Status::NoAgentWorking => t("No agent is working"),
            Status::OnBattery => t("Paused - running on battery"),
            Status::Disabled => t("Turned off in settings"),
            Status::Unsupported => t("The system refused the request"),
        }
    }

    fn icon_color(self) -> Color {
        match self {
            Status::Holding | Status::HoldingSystem => Color::Accent,
            // Every other state means "not holding". Worth telling apart in the
            // menu, not on the bar: one dimmed glyph, one meaning.
            _ => Color::Muted,
        }
    }
}

impl Render for KeepAwake {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.holds.status(cx);
        let holders: Vec<SharedString> = self.holders().cloned().collect();
        let always = KeepDisplayAwakeAlwaysSetting::is_enabled(cx);
        let tooltip: SharedString = match (status, holders.as_slice()) {
            // Named first: with the switch on, closing every tab would not end
            // the hold, so naming a tab would point at the wrong thing to stop.
            (Status::Holding, _) if always => {
                t("Keeping the display awake until turned off").into()
            }
            (Status::Holding, [one]) => {
                tr!("Keeping the display awake while {one} works", one).into()
            }
            (Status::Holding, several) => tr!(
                "Keeping the display awake while {count} tabs work",
                count = several.len()
            )
            .into(),
            (status, _) => status.explanation().into(),
        };

        div().child(
            PopoverMenu::new("keep-awake")
                .menu(move |window, cx| Some(Self::build_menu(status, window, cx)))
                // The item sits on a bar at the bottom of the window, so anywhere
                // below it is off-screen. `attach` is left unset on purpose:
                // `PopoverMenu` defaults it to the opposite corner of `anchor`,
                // which is already what this wants. (`right_click_menu` does not,
                // which is why the one in `agent_usage` states it.)
                .anchor(Anchor::BottomLeft)
                .trigger_with_tooltip(
                    IconButton::new("keep-awake-trigger", KEEP_AWAKE_ICON)
                        .size(ButtonSize::None)
                        .icon_size(IconSize::Small)
                        .icon_color(status.icon_color())
                        // `PopoverMenu` sets the toggle state while the menu is
                        // open, and a selected `IconButton` draws
                        // `Color::Selected` unless told otherwise.
                        .selected_icon_color(status.icon_color()),
                    Tooltip::text(tooltip),
                ),
        )
    }
}

impl KeepAwake {
    /// The click menu: the switches, and one line saying what is actually going
    /// on.
    ///
    /// Built fresh on every open so the ticks reflect the settings at that
    /// moment. A menu kept between opens would show the previous answer.
    fn build_menu(status: Status, window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        ContextMenu::build(window, cx, move |menu, _window, cx| {
            let enabled = KeepDisplayAwakeSetting::is_enabled(cx);
            let always = KeepDisplayAwakeAlwaysSetting::is_enabled(cx);
            // The fourth argument is an action, drawn only as its key binding;
            // the tick comes from `toggled`. The automatic switch has no action,
            // so it passes `None`.
            let system = KeepSystemAwakeSetting::is_enabled(cx);
            let can_keep_system_awake = cx.can_keep_system_awake();
            menu.min_width(rems_from_px(320.).into())
                .row_height(28.)
                .reserve_check_column(true)
                .toggleable_entry(
                    t("Keep Display Awake While a Tab Is Producing Output"),
                    enabled,
                    IconPosition::Start,
                    None,
                    move |_window, cx| {
                        // Re-read rather than invert the value captured when the menu
                        // was built: that reading is as old as the menu, and a handler
                        // flipping it would write the state from two changes ago.
                        let now_enabled = KeepDisplayAwakeSetting::is_enabled(cx);
                        settings::update_settings_file(
                            <dyn fs::Fs>::global(cx),
                            cx,
                            move |content, _| {
                                content.keep_display_awake = Some(!now_enabled);
                            },
                        );
                    },
                )
                .toggleable_entry(
                    t("Always Keep Display Awake"),
                    always,
                    IconPosition::Start,
                    Some(ToggleAlwaysOn.boxed_clone()),
                    |_window, cx| toggle_always_on(cx),
                )
                .when(can_keep_system_awake, |menu| {
                    menu.toggleable_entry(
                        t("Keep Computer Awake While an Agent Works, Display Off"),
                        system,
                        IconPosition::Start,
                        None,
                        |_window, cx| {
                            let now_enabled = KeepSystemAwakeSetting::is_enabled(cx);
                            settings::update_settings_file(
                                <dyn fs::Fs>::global(cx),
                                cx,
                                move |content, _| {
                                    content.keep_system_awake = Some(!now_enabled);
                                },
                            );
                        },
                    )
                })
                // A note, not an entry: there is nothing to click. It exists because
                // most states are the same dimmed glyph on the bar, and have to be
                // told apart somewhere. Only holding gets the green.
                .note(
                    status.explanation(),
                    if matches!(status, Status::Holding | Status::HoldingSystem) {
                        Color::Success
                    } else {
                        Color::Muted
                    },
                )
        })
    }
}

impl StatusItemView for KeepAwake {
    /// Nothing to do. What holds the display awake is which agents are working,
    /// which is the same answer whichever tab is in front.
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn workspace::ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

#[cfg(test)]
mod keep_awake_tests;
