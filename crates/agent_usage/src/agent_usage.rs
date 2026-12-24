//! Agent subscription quota on the status bar.
//!
//! Shows how much of each agent's plan has been used and when the window resets,
//! in the shape the agents report it themselves:
//!
//! ```text
//! ✳ 53% used 1h 17m · 10% used 6d 12h · 0% used Fable
//! ```
//!
//! The two agents answer this question in completely different ways -- Claude
//! over HTTP against an OAuth endpoint, Codex over JSON-RPC to a subprocess that
//! holds its own credentials -- so they meet at [`UsageWindow`], a shape this
//! crate owns rather than either vendor's.

mod account_switch;
pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod cursor;
pub mod gemini;
mod live_claude;
#[cfg(test)]
mod live_claude_tests;
pub mod opencode_go;
mod status_bar_items;
mod usage_bar_marks;
mod usage_bar_slide;
mod usage_cache;
#[cfg(test)]
mod usage_cache_tests;
mod usage_keychain;
mod usage_local_reads;
pub mod usage_panel;
mod usage_parts;
mod usage_sign_in;
mod usage_store;
mod usage_window_ages;

use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{Anchor, App, Context, Entity, Hsla, IntoElement, Render, Subscription, Window, div};
use project::AgentId;

pub use crate::account_switch::AccountWithRoom;
pub use crate::live_claude::MAX_STATUS_LINE_BYTES;
pub use crate::usage_sign_in::SignIn;
use crate::usage_store::AgentUsageStore;
#[cfg(any(test, feature = "test-support"))]
pub use crate::usage_store::install_unread_store;
pub use crate::usage_store::{
    account_changed, account_with_room, claude_sign_in, claude_status_line,
};
use settings::AgentUsageDisplay;
use ui::design_metrics::overlay;
use ui::prelude::*;
use ui::{
    ButtonLike, CommonAnimationExt as _, ContextMenu, IconPosition, PopoverMenu, PopoverMenuHandle,
    right_click_menu,
};
use workspace::{ItemHandle, StatusBarSettings, StatusItemView, item::Settings as _};

use crate::usage_bar_marks::{awaiting_first_answer, render_placeholder, render_stale_mark};
use crate::usage_bar_slide::{BarKey, BarSlides, render_bar};
use crate::usage_panel::UsagePanel;

gpui::actions!(
    agent_usage,
    [
        /// Toggles the agent usage panel on the status bar.
        ToggleUsagePanel
    ]
);

/// What kind of window a window is.
///
/// The two sources answer this in incompatible ways, which is the whole reason
/// this is an enum rather than a string. Claude names the kind outright
/// (`limits[].kind`); Codex names nothing at all but states the window's length,
/// so `Span` carries the length and the name is derived from it.
///
/// `Unknown` exists so an unrecognised kind costs a *label* and never a row: the
/// percentage is still true, and dropping the window would under-report the quota
/// silently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowKind {
    /// Claude's `kind: "session"` — the rolling window that fills up fastest.
    Session,
    /// Claude's `weekly_all` and `weekly_scoped` — the weekly allowance.
    Weekly,
    /// A window that reports its length instead of a name. Codex does this.
    Span(Duration),
    /// A quota that is about *what* is spent rather than over how long: Copilot
    /// reports premium requests, chat and completions on one shared monthly
    /// reset, so a length would tag all three `30d`.
    Named {
        tag: &'static str,
        name: &'static str,
    },
    /// The source named a kind this build does not recognise, or named none.
    Unknown,
}

impl WindowKind {
    /// The two-or-three character tag that fits on the status bar: `5h`, `wk`,
    /// `30d`.
    ///
    /// Empty for `Unknown`, so an unrecognised window renders as a bare
    /// percentage rather than as a guess.
    pub fn short_tag(&self) -> String {
        match self {
            // Five hours is an assumption, and this is the line that would be
            // wrong first if it ever changed. It has two pieces of evidence
            // behind it: the same response carries a sibling field named
            // literally `five_hour` for this window, and the reference display
            // labels it `5h`.
            Self::Session => "5h".into(),
            Self::Weekly => "wk".into(),
            Self::Span(length) => Self::span_tag(*length),
            Self::Named { tag, .. } => (*tag).to_string(),
            Self::Unknown => String::new(),
        }
    }

    /// The name with room to breathe, for the per-window detail.
    pub fn long_name(&self) -> String {
        match self {
            Self::Session => "Session (5h)".into(),
            Self::Weekly => "Weekly".into(),
            Self::Span(length) => format!("{} window", Self::span_tag(*length)),
            Self::Named { name, .. } => (*name).to_string(),
            Self::Unknown => "Window".into(),
        }
    }

    /// A length as a tag, rounded to the unit that describes it.
    ///
    /// Derived rather than looked up in a table of known lengths: the one payload
    /// recorded from a real Codex account reports 43 200 minutes — thirty days —
    /// which is neither of the two lengths a table would have held.
    fn span_tag(length: Duration) -> String {
        let minutes = length.as_secs() / 60;
        if minutes >= 1_440 {
            format!("{}d", minutes / 1_440)
        } else if minutes >= 60 {
            format!("{}h", minutes / 60)
        } else {
            format!("{minutes}m")
        }
    }
}

/// One quota window, normalised away from whatever reported it.
///
/// A window is "50% used, resets in 1h 17m" or "0% used, for the Fable model" --
/// the second kind has no reset instant at all, which is why `resets_at` is an
/// `Option` rather than a sentinel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageWindow {
    /// Percent consumed, 0..=100.
    ///
    /// An integer because both sources already report one, and because the float
    /// alternative is ambiguous: Anthropic's `utilization` field can read as
    /// either a fraction or a percentage, and code that consumes it has to guess
    /// which. `limits[].percent` needs no guessing, so nothing here does either.
    pub percent: u8,
    /// When this window resets, for the windows that have a reset instant.
    ///
    /// `None` is a real answer, not missing data: a model-scoped weekly window
    /// reports no reset time, and the reference display shows the model's name
    /// where the countdown would otherwise go.
    pub resets_at: Option<DateTime<Utc>>,
    /// What this window is *about*, when a countdown cannot say it — the model
    /// name for a model-scoped window.
    pub label: Option<SharedString>,
    /// Which of the account's windows this is.
    ///
    /// Carried rather than inferred from position in the list: the order the
    /// sources happen to return their windows in is not a contract, and a display
    /// that labels rows by index is right until the day the order changes.
    pub kind: WindowKind,
}

/// What a source's answer means for what is on screen.
///
/// The two sources fail in different vocabularies — an HTTP status on one side, a
/// missing binary on the other — but the display only cares about three
/// outcomes, so each source maps its own errors onto these and the indicator
/// never learns either vocabulary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Fresh windows.
    Windows(Vec<UsageWindow>),
    /// Something went wrong, but the numbers already on screen are still the best
    /// available answer — a network blink, a timeout. Emptying the bar for these
    /// would make it flicker for no gain.
    Keep(SharedString),
    /// The numbers must go: the user is not entitled to them, or they describe a
    /// state that no longer exists. A stale figure here would be a wrong one.
    Clear(SharedString),
    /// The agent is not set up here -- not installed, never signed in, or on a
    /// plan with no quota -- so it gets no item and no panel row at all.
    ///
    /// Distinct from `Clear` because a reason would be noise: most installs
    /// have none of Copilot, Antigravity and OpenCode Go signed in, and a row
    /// per absent agent would bury the ones that are.
    Absent,
}

/// What a source says when the remote host a project lives on could not be
/// asked, or is one this app cannot run anything on.
pub(crate) const UNAVAILABLE_FOR_CONNECTION: &str = "usage unavailable for this connection";

impl Outcome {
    /// Claude's answer from the machine named `host`, `None` for this one.
    pub(crate) fn from_claude(
        result: Result<Vec<UsageWindow>, claude::Unavailable>,
        host: Option<&str>,
    ) -> Self {
        match result {
            Ok(windows) => Outcome::Windows(windows),
            // A failed request keeps what is there; anything else means the
            // display is no longer warranted at all.
            Err(claude::Unavailable::Request(reason)) => Outcome::Keep(reason),
            // Keep, not Clear: being asked too often says nothing about whether
            // the numbers already on screen are still true.
            //
            // It no longer says "retrying", because it no longer does: this
            // endpoint refuses bursts, so asking again a second later was the
            // burst. The next poll comes round on its own.
            //
            // Short on purpose. This lands in a 340px panel row beside the agent's
            // name, and beside a countdown when there are stale numbers to report:
            // "Resets in 27d 2h · <this>". A sentence there is a sentence nobody
            // finishes reading — see `fixed_reasons_fit_the_panel_row`.
            Err(claude::Unavailable::RateLimited { .. }) => Outcome::Keep("asked too often".into()),
            // Keep: the numbers were true when last read. The reads stop until
            // Claude Code signs in again or someone presses refresh, so the
            // reason says what to do.
            Err(claude::Unavailable::Unauthorized(_)) => {
                Outcome::Keep("sign-in refused; refresh to retry".into())
            }
            // Also short. This one was 84 characters and would have overflowed
            // the panel row on its own, which nobody had noticed because it only
            // shows for a user who has set an ANTHROPIC_* variable.
            Err(claude::Unavailable::RuntimeOverride) => {
                Outcome::Clear("an ANTHROPIC_* override is set".into())
            }
            Err(claude::Unavailable::NoCredentials) => Outcome::Clear(match host {
                // The panel row already names the agent, and a host name can
                // take twenty characters of it.
                Some(host) => format!("not signed in on {host}").into(),
                None => "no Claude Code sign-in was found on this machine".into(),
            }),
            Err(claude::Unavailable::UnsupportedPlan) => {
                Outcome::Clear("this plan reports no quota windows".into())
            }
            // Keep: a connection that drops for a moment says nothing about the
            // numbers it last gave.
            Err(claude::Unavailable::HostUnavailable) => {
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())
            }
            Err(claude::Unavailable::CredentialsUnanswered) => {
                Outcome::Keep("sign-in not read; refresh to retry".into())
            }
            Err(claude::Unavailable::CredentialsUnreadable) => Outcome::Clear(match host {
                Some(host) => format!("sign-in on {host} is unreadable").into(),
                None => "the sign-in is unreadable".into(),
            }),
        }
    }

    /// Codex's answer from the machine named `host`, `None` for this one.
    pub(crate) fn from_codex(
        result: Result<Vec<UsageWindow>, codex::Unavailable>,
        host: Option<&str>,
    ) -> Self {
        match result {
            Ok(windows) => Outcome::Windows(windows),
            // Starting or reaching the app-server can fail transiently, so this
            // keeps; a missing CLI or a payload this build cannot read will not
            // fix itself between ticks, so those clear.
            Err(codex::Unavailable::Failed(reason)) => Outcome::Keep(reason),
            Err(codex::Unavailable::NotInstalled) => Outcome::Clear(match host {
                Some(host) => format!("codex CLI not installed on {host}").into(),
                None => "the codex CLI is not installed".into(),
            }),
            Err(codex::Unavailable::Unreadable(reason)) => Outcome::Clear(reason),
            Err(codex::Unavailable::HostUnavailable) => {
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into())
            }
        }
    }
}

impl From<Result<Vec<UsageWindow>, claude::Unavailable>> for Outcome {
    fn from(result: Result<Vec<UsageWindow>, claude::Unavailable>) -> Self {
        Self::from_claude(result, None)
    }
}

impl From<Result<Vec<UsageWindow>, codex::Unavailable>> for Outcome {
    fn from(result: Result<Vec<UsageWindow>, codex::Unavailable>) -> Self {
        Self::from_codex(result, None)
    }
}

/// One agent's corner of the indicator.
///
/// Readable across the crate rather than private to the indicator, because the
/// panel renders the same state and must render *the same* state -- a second copy
/// kept in the panel would disagree with the bar the moment a refresh landed
/// between the two.
#[derive(Clone)]
pub(crate) struct SourceState {
    pub(crate) agent: AgentId,
    pub(crate) windows: Vec<UsageWindow>,
    pub(crate) fetched_at: Option<DateTime<Utc>>,
    /// Why there is nothing, or why what is there is not fresh.
    pub(crate) reason: Option<SharedString>,
    /// Nothing to show and nothing to say: see [`Outcome::Absent`].
    pub(crate) absent: bool,
}

impl SourceState {
    pub(crate) fn new(agent: AgentId) -> Self {
        Self {
            agent,
            windows: Vec::new(),
            fetched_at: None,
            reason: None,
            absent: false,
        }
    }

    /// A source for an agent that stays out of sight until it answers.
    pub(crate) fn new_absent(agent: AgentId) -> Self {
        Self {
            absent: true,
            ..Self::new(agent)
        }
    }

    pub(crate) fn apply(&mut self, outcome: Outcome, now: DateTime<Utc>) {
        self.absent = matches!(outcome, Outcome::Absent);
        match outcome {
            Outcome::Windows(windows) => {
                self.windows = windows;
                self.reason = None;
                self.fetched_at = Some(now);
            }
            Outcome::Keep(reason) => {
                self.reason = Some(reason);
            }
            Outcome::Clear(reason) => {
                self.windows.clear();
                self.fetched_at = None;
                self.reason = Some(reason);
            }
            Outcome::Absent => {
                self.windows.clear();
                self.fetched_at = None;
                self.reason = None;
            }
        }
    }
}

/// What the indicator draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drawing {
    /// Nothing at all, not even an empty box.
    Nothing,
    /// The numbers of every source that has some.
    Numbers,
    /// No numbers yet: a place held for each agent whose first answer is on its
    /// way.
    Loading,
    /// The agents' marks alone, muted: every source the user wants has only a
    /// reason, and the panel behind the click says it.
    Reasons,
}

/// The status-bar indicator.
///
/// A view over [`AgentUsageStore`] and nothing more. It holds no numbers of its
/// own: the status bar builds one of these per `Workspace`, and this fork keeps a
/// workspace per project inside one window, so state kept here would be state
/// kept N times — and, when it was, N poll loops against one endpoint on one
/// token.
///
/// Rendering nothing at all while there is nothing to say is the point rather
/// than a placeholder — a status bar that reserves space for absent data is worse
/// than one that does not mention it.
pub struct AgentUsageIndicator {
    store: Entity<AgentUsageStore>,
    /// Redraws this indicator when the shared numbers change.
    _observe: Subscription,
    _activation: Option<Subscription>,
    /// The panel's open/closed state, held here so an action can toggle it from
    /// outside the render.
    panel_handle: PopoverMenuHandle<UsagePanel>,
    /// What each usage bar last showed, to slide from.
    bar_slides: BarSlides,
    #[cfg(test)]
    frames_requested: usize,
}

impl AgentUsageIndicator {
    /// An indicator for this machine's account.
    ///
    /// Test-only, so no call site can show this machine's account for a
    /// project that lives elsewhere: the app builds every indicator through
    /// [`Self::for_project`].
    #[cfg(test)]
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = AgentUsageStore::global(cx);
        Self::with_store(store, window, cx)
    }

    /// An indicator for the account `project`'s agents spend: its host's, for
    /// a project on a WSL distro, an SSH host or a dev container.
    ///
    /// Bound to the project of the workspace whose status bar holds it, not to
    /// whichever window or workspace has focus: a window keeps several
    /// workspaces, and each one's bar must speak for its own project.
    pub fn for_project(
        project: &Entity<project::Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = AgentUsageStore::for_project(project, cx);
        Self::with_store(store, window, cx)
    }

    fn with_store(
        store: Entity<AgentUsageStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            _observe: cx.observe(&store, |_, _, cx| cx.notify()),
            store: store.clone(),
            _activation: None,
            panel_handle: PopoverMenuHandle::default(),
            bar_slides: BarSlides::default(),
            #[cfg(test)]
            frames_requested: 0,
        };

        // Polling follows the application's attention. Nothing about quota is
        // urgent enough to justify a request every minute at a machine nobody is
        // sitting at -- and coming back to a stale number would be worse than the
        // request, which is why regaining focus asks at once rather than waiting
        // for the next tick.
        //
        // Every indicator in a window reports that one window's activation, so
        // the store is called once per indicator for one event and throttles
        // them back down to a single request.
        this._activation = Some(cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.store.update(cx, |store, cx| {
                if active {
                    store.window_activated(cx);
                } else {
                    store.window_deactivated(cx);
                }
            });
        }));

        // This window's own flag, deliberately not the store's
        // `should_keep_polling` -- the two answer different questions. "Is my
        // window active" is what decides whether this indicator opens the first
        // read; "is any window active" is what decides whether the shared loop
        // keeps running. Asking the second one here would let a window built
        // while a *different* window has focus claim that focus as its own.
        if window.is_window_active() {
            store.update(cx, |store, cx| store.window_activated(cx));
        }
        this
    }

    /// Whether an agent is one the user has asked to see.
    fn agent_is_enabled(agent: &AgentId, settings: &StatusBarSettings) -> bool {
        usage_is_shown(agent.as_ref(), settings)
    }

    /// The sources with both something to say and permission to say it.
    ///
    /// A free function over a slice rather than a method: the numbers live in the
    /// store now, and the indicator reads a snapshot of them per draw.
    fn visible_sources<'a>(
        sources: &'a [SourceState],
        settings: &'a StatusBarSettings,
    ) -> impl Iterator<Item = &'a SourceState> {
        sources.iter().filter(move |source| {
            !source.windows.is_empty() && Self::agent_is_enabled(&source.agent, settings)
        })
    }

    /// Whether there is anything to draw.
    ///
    /// A source that answered but reported no windows counts as nothing: there is
    /// no number to show, and an icon on its own would read as "0%". A source the
    /// user has switched off counts as nothing for the same reason.
    fn has_anything_to_show(sources: &[SourceState], settings: &StatusBarSettings) -> bool {
        Self::visible_sources(sources, settings).next().is_some()
    }

    /// What the bar draws for `sources`.
    ///
    /// Silence is right for this machine: no sign-in here is most installs,
    /// and the bar has never mentioned it. For another machine it hides why a
    /// window that runs its agents there shows no numbers, and the reason --
    /// which host, signed out or unreachable -- is the one thing to say.
    /// `says_why` is the store's word on which of the two holds.
    fn drawing(
        sources: &[SourceState],
        settings: &StatusBarSettings,
        says_why: bool,
        fetching: bool,
    ) -> Drawing {
        if Self::has_anything_to_show(sources, settings) {
            return Drawing::Numbers;
        }
        if fetching && awaiting_first_answer(sources, settings).next().is_some() {
            return Drawing::Loading;
        }
        let mut wanted = sources
            .iter()
            .filter(|source| !source.absent && Self::agent_is_enabled(&source.agent, settings))
            .peekable();
        if says_why && wanted.peek().is_some() && wanted.all(|source| source.reason.is_some()) {
            Drawing::Reasons
        } else {
            Drawing::Nothing
        }
    }

    /// Whether this indicator reads this machine's account, for a test in the
    /// crate that builds the status bar.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reads_this_machine_s_account(&self, cx: &mut App) -> bool {
        self.store.entity_id() == AgentUsageStore::global(cx).entity_id()
    }

    /// The panel's handle, for an action registered outside this crate.
    pub fn panel_handle(&self) -> PopoverMenuHandle<UsagePanel> {
        self.panel_handle.clone()
    }

    /// Whether to show a read as under way, for the panel's refresh glyph.
    pub(crate) fn is_spinning(&self, cx: &App) -> bool {
        self.store.read(cx).is_spinning()
    }

    /// The state as it stands, for the panel to render.
    ///
    /// A clone taken in one read rather than a borrow held across a render: the
    /// panel is a separate entity, and reaching back into this one while it is
    /// being drawn is the mistake this crate's neighbours have paid for more than
    /// once.
    pub(crate) fn source_snapshot(&self, cx: &App) -> Vec<SourceState> {
        self.store.read(cx).source_states()
    }

    /// Re-reads both agents now, at the panel's request.
    ///
    /// Restarts the loop rather than firing a bare fetch, so the next automatic
    /// read is a full interval after this one instead of arriving moments later.
    pub(crate) fn refresh_now(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.refresh_now(cx));
    }
}

impl Render for AgentUsageIndicator {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.bar_slides.next_draw();
        // An empty `div()` and not `h_flex()`: the latter is still a flex box
        // that the status bar's own gap applies to, so an "empty" item would
        // still push its neighbours over by one gap.
        let settings = StatusBarSettings::get_global(cx);
        // One read of the shared state per draw, rather than a borrow held while
        // the element tree is built.
        let store = self.store.read(cx);
        let sources = store.source_states();
        let drawing = Self::drawing(
            &sources,
            settings,
            store.says_why_nothing_is_shown(),
            store.is_fetching(),
        );
        if drawing == Drawing::Nothing {
            return div();
        }

        let now = Utc::now();
        let spinning = store.is_spinning();
        let frame_at = cx.background_executor().now();
        let mut sliding = false;
        let compact = settings.agent_usage_display == AgentUsageDisplay::Compact;
        let groups = if drawing == Drawing::Loading {
            awaiting_first_answer(&sources, settings)
                .map(|source| render_placeholder(&source.agent))
                .collect::<Vec<_>>()
        } else if drawing == Drawing::Reasons {
            sources
                .iter()
                .filter(|source| !source.absent && Self::agent_is_enabled(&source.agent, settings))
                .map(|source| {
                    h_flex().child(
                        Icon::new(agent_icon(&source.agent))
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            let mut position = 0;
            Self::visible_sources(&sources, settings)
                .map(|source| {
                    // Compact keeps one window per agent rather than one window
                    // overall: which agent a number belongs to is the thing the icon
                    // is there to say, and dropping an agent entirely would make its
                    // icon disappear rather than its detail.
                    let windows: Vec<&UsageWindow> = if compact {
                        most_constrained(&source.windows, now).into_iter().collect()
                    } else {
                        source.windows.iter().collect()
                    };
                    let mut row = h_flex().gap_1().child(
                        Icon::new(agent_icon(&source.agent))
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    );
                    for (index, window) in windows.iter().copied().enumerate() {
                        if index > 0 {
                            row = row.child(
                                Label::new("·").size(LabelSize::Caption).color(Color::Muted),
                            );
                        }
                        let key = BarKey {
                            agent: source.agent.clone(),
                            kind: window.kind,
                            label: window.label.clone(),
                            nth: windows[..index]
                                .iter()
                                .filter(|earlier| {
                                    earlier.kind == window.kind && earlier.label == window.label
                                })
                                .count(),
                        };
                        let (percent, moving) = self.bar_slides.percent(
                            &key,
                            f32::from(window.percent.min(100)),
                            frame_at,
                        );
                        sliding |= moving;
                        let fill = format!("agent-usage-fill-{}-{index}", source.agent.as_ref());
                        row =
                            row.child(render_window_item(window, now, percent, position, fill, cx));
                        position += 1;
                    }
                    // A reason beside numbers means they are kept from before
                    // a read that failed.
                    if source.reason.is_some() {
                        row = row.child(render_stale_mark(&source.agent));
                    }
                    row
                })
                .collect::<Vec<_>>()
        };

        // Asked only while a fill is on its way, so that nothing is drawn
        // again for bars that stand still.
        if sliding {
            window.request_animation_frame();
            #[cfg(test)]
            {
                self.frames_requested += 1;
            }
        }

        let indicator = cx.weak_entity();
        let panel_handle = self.panel_handle.clone();
        // The toggle menu wraps the popover rather than the other way round: the
        // popover owns the left click, and `right_click_menu` only claims the
        // secondary button, so the two do not compete for the same gesture.
        div().child(
            right_click_menu::<ContextMenu>("agent-usage-toggles")
                .menu(|window, cx| Self::build_toggle_menu(window, cx))
                // Stated rather than left to the overflow clamp. Without this the
                // menu's own corner defaults to `TopLeft` and it opens downward off
                // the bottom of the window, then gets pushed back up by
                // `snap_to_window_with_margin` -- which lands in roughly the right
                // place today and stops doing so the moment the menu grows taller.
                .anchor(Anchor::BottomLeft)
                .attach(Anchor::TopLeft)
                .trigger(move |_open, _window, _cx| {
                    Self::render_trigger(indicator, groups, spinning, panel_handle)
                }),
        )
    }
}

/// Which glyph the refresh affordance draws while a read is or is not shown as
/// running.
///
/// Pulled out of the render so the choice has somewhere to be tested. It has to
/// agree with what `IconButton::loading` picks for the panel's own refresh
/// button -- the status bar and the panel are two views of one fact, and a
/// glyph that drifts on one of them is how that stops being true.
fn refresh_glyph(spinning: bool) -> IconName {
    if spinning {
        IconName::LoadCircle
    } else {
        REFRESH_ICON
    }
}

/// The glyph for "read again", on the bar and on the panel's button. `RotateCw`
/// is what every other refresh in the app draws; `ArrowCircle` is reserved for
/// sync.
pub(crate) const REFRESH_ICON: IconName = IconName::RotateCw;

impl AgentUsageIndicator {
    /// The numbers, wrapped in the popover that opens the panel.
    fn render_trigger(
        indicator: gpui::WeakEntity<Self>,
        groups: Vec<impl IntoElement + 'static>,
        spinning: bool,
        panel_handle: PopoverMenuHandle<UsagePanel>,
    ) -> impl IntoElement {
        // Read before the handle is moved into the menu closure below.
        let indicator_id = indicator.entity_id();
        PopoverMenu::new("agent-usage")
            .menu(move |window, cx| {
                let indicator = indicator.clone();
                Some(cx.new(|cx| UsagePanel::new(indicator, window, cx)))
            })
            // Above and left-aligned: the item lives on a bar at the bottom of
            // the window, so anywhere below it is off-screen.
            .anchor(Anchor::BottomLeft)
            .with_handle(panel_handle)
            // A `ButtonLike` and not the bare row, because a popover trigger
            // has to be able to show itself pressed while the panel is open --
            // and it is the only button in this repo that takes arbitrary
            // children, which is what a row of numbers is.
            // `trigger`, not `trigger_with_tooltip`: the panel behind this click
            // already says every one of the things a tooltip could -- which agent,
            // when it was read, and why one is silent -- so a tooltip would be a
            // second copy of the panel that appears whether you asked for it or not.
            .trigger(
                ButtonLike::new("agent-usage-trigger")
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::None)
                    .child(
                        h_flex()
                            .gap(rems_from_px(overlay::STATUS_BAR_GAP))
                            .children(groups)
                            // The refresh glyph is part of the same target
                            // rather than a button beside it -- the whole group
                            // reads as one control, which is what the reference
                            // shows.
                            .child({
                                // The same two states the panel's own refresh
                                // button draws, in the same vocabulary: the
                                // glyph becomes `LoadCircle` and turns while a
                                // read is shown as running. Colour alone said
                                // "working" only to someone who already knew
                                // what the two colours meant, and saying it
                                // one way here and another way there is how a
                                // mark stops carrying information.
                                let icon = Icon::new(refresh_glyph(spinning))
                                    .size(IconSize::Small)
                                    .color(if spinning {
                                        Color::Accent
                                    } else {
                                        Color::Muted
                                    });
                                if spinning {
                                    // Keyed by the entity rather than by this
                                    // call site's location. A window keeps its
                                    // own element state, so two windows would
                                    // not collide -- but this fork retains a
                                    // workspace per project inside one window,
                                    // and a caller-located id is one animation
                                    // state for every indicator that ever draws
                                    // under that roof.
                                    icon.with_keyed_rotate_animation(
                                        ("agent-usage-status-spinner", indicator_id),
                                        2,
                                    )
                                    .into_any_element()
                                } else {
                                    icon.into_any_element()
                                }
                            }),
                    ),
            )
    }

    /// The right-click menu: which agents' usage is shown.
    ///
    /// Built fresh on every open rather than kept around, so the ticks are read
    /// from the settings in force at that moment. A menu cached across opens would
    /// show yesterday's answer.
    ///
    /// `toggleable_entry` and no icon, deliberately: `ContextMenu` draws a toggled
    /// row as `Icon::new(icon.unwrap_or(IconName::Check))`, so an icon *replaces*
    /// the checkmark rather than joining it. Passing both shipped a menu where
    /// every row showed its own glyph twice and no row showed whether it was on.
    fn build_toggle_menu(window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        ContextMenu::build(window, cx, |mut menu, _window, cx| {
            let settings = StatusBarSettings::get_global(cx);
            for item in status_bar_items::TOGGLEABLE_ITEMS {
                let read = item.read;
                let write = item.write;
                menu = menu.toggleable_entry(
                    item.label,
                    (item.read)(settings),
                    IconPosition::Start,
                    None,
                    move |_window, cx| {
                        // Re-read rather than invert a value captured when the menu
                        // was built: that reading is as old as the menu, and a
                        // handler that flipped it would write the setting the user
                        // had two states ago.
                        let now_showing = read(StatusBarSettings::get_global(cx));
                        settings::update_settings_file(
                            <dyn fs::Fs>::global(cx),
                            cx,
                            move |content, _| {
                                write(content.status_bar.get_or_insert_default(), !now_showing);
                            },
                        );
                    },
                );
            }
            menu
        })
    }
}

/// Whether the user has asked to see `agent`'s usage.
///
/// Named per agent rather than by index because that is how the settings name
/// them, and because an agent this build gains later should be visible by
/// default rather than silently off.
pub(crate) fn usage_is_shown(agent: &str, settings: &StatusBarSettings) -> bool {
    match agent {
        project::CLAUDE_CODE_AGENT_ID => settings.claude_usage_button,
        project::CODEX_AGENT_ID => settings.codex_usage_button,
        project::COPILOT_AGENT_ID => settings.copilot_usage_button,
        project::ANTIGRAVITY_AGENT_ID => settings.antigravity_usage_button,
        project::OPENCODE_AGENT_ID => settings.opencode_go_usage_button,
        project::GEMINI_AGENT_ID => settings.gemini_usage_button,
        project::CURSOR_AGENT_ID => settings.cursor_usage_button,
        _ => true,
    }
}

/// The name an agent goes by in a tooltip.
///
/// A second copy of what `project::BUILTIN_AGENTS` carries, reached through it
/// rather than duplicated: an id this build does not know still needs something
/// readable, and the id itself is the honest fallback.
fn agent_display_name(agent: &AgentId) -> String {
    // The quota read for opencode is the Go plan's, which is not what the
    // agent itself is called.
    if agent.as_ref() == project::OPENCODE_AGENT_ID {
        return OPENCODE_GO_NAME.to_string();
    }
    project::builtin_agent(agent.as_ref())
        .map(|builtin| builtin.display_name.to_string())
        .unwrap_or_else(|| agent.as_ref().to_string())
}

const OPENCODE_GO_NAME: &str = "OpenCode Go";

/// The name an agent goes by where room is short, as in the panel header.
fn agent_short_name(agent: &AgentId) -> String {
    match agent.as_ref() {
        project::CLAUDE_CODE_AGENT_ID => "Claude".to_string(),
        project::OPENCODE_AGENT_ID => OPENCODE_GO_NAME.to_string(),
        _ => agent_display_name(agent),
    }
}

/// The glyph for an agent.
///
/// One arm per built-in, and deliberately a second copy of the table in
/// `agent_ui`: an agent's glyph is its vendor's mark, so a new agent is a choice
/// someone makes in both places rather than something to be derived. A
/// dependency on the whole conversation stack to share a handful of lines would
/// cost more than it saves.
fn agent_icon(agent: &AgentId) -> IconName {
    match agent.as_ref() {
        project::CLAUDE_CODE_AGENT_ID => IconName::AiClaude,
        project::CODEX_AGENT_ID => IconName::AiOpenAi,
        project::ANTIGRAVITY_AGENT_ID => IconName::AiAntigravity,
        project::COPILOT_AGENT_ID => IconName::AiCopilot,
        project::OPENCODE_AGENT_ID => IconName::AiOpencode,
        project::DROID_AGENT_ID => IconName::AiDroid,
        project::PI_AGENT_ID => IconName::AiPi,
        project::GEMINI_AGENT_ID => IconName::AiGemini,
        project::CURSOR_AGENT_ID => IconName::AiCursor,
        project::AMP_AGENT_ID => IconName::AiAmp,
        project::GOOSE_AGENT_ID => IconName::AiGoose,
        project::QWEN_CODE_AGENT_ID => IconName::AiQwen,
        _ => IconName::Sparkle,
    }
}

/// One window, in the shape the agents report it.
///
/// `now` is a parameter and not `Utc::now()` because a countdown read from the
/// wall clock cannot be asserted — every test of this would be a test of what
/// time it happened to be.
pub fn render_window(window: &UsageWindow, now: DateTime<Utc>) -> String {
    let mut rendered = format!("{}% used", window.percent);

    // A reset instant beats a label when both are present: the countdown is the
    // more useful of the two, and no real row carries both anyway.
    if let Some(resets_at) = window.resets_at {
        // `to_std` fails on a negative span, which is exactly the stale-data case
        // — the countdown then disappears rather than claiming `0m`.
        if let Some(countdown) = (resets_at - now).to_std().ok().and_then(format_countdown) {
            rendered.push(' ');
            rendered.push_str(&countdown);
        }
    } else if let Some(label) = &window.label {
        rendered.push(' ');
        rendered.push_str(label);
    }

    rendered
}

/// How full a window is, for the colour of its bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageLevel {
    Normal,
    Warning,
    Critical,
}

/// Warning from three quarters, critical from nine tenths: late enough that a
/// normal day stays calm, early enough to change plans before the window stops.
pub(crate) fn usage_level(percent: u8) -> UsageLevel {
    match percent {
        90.. => UsageLevel::Critical,
        75.. => UsageLevel::Warning,
        _ => UsageLevel::Normal,
    }
}

/// What a usage bar draws: the track it sits on and the fill by how full it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct UsageBarColors {
    pub track: Hsla,
    pub fill: Hsla,
}

pub(crate) fn usage_bar_colors(level: UsageLevel, cx: &App) -> UsageBarColors {
    let status = cx.theme().status();
    UsageBarColors {
        track: cx.theme().colors().border,
        fill: match level {
            UsageLevel::Normal => status.success,
            UsageLevel::Warning => status.warning,
            UsageLevel::Critical => status.error,
        },
    }
}

/// One window on the status bar: a short bar of how full it is, then its words.
///
/// The bar says at a glance what the number says on reading -- and, by its
/// colour, how close the window is to stopping you.
fn render_window_item(
    window: &UsageWindow,
    now: DateTime<Utc>,
    shown_percent: f32,
    position: usize,
    fill_selector: String,
    cx: &App,
) -> impl IntoElement + use<> {
    let colors = usage_bar_colors(usage_level(window.percent), cx);
    h_flex()
        .gap(rems_from_px(overlay::STATUS_BAR_ITEM_GAP))
        .child(
            div()
                .debug_selector(move || format!("agent-usage-bar-{position}"))
                .w(px(overlay::USAGE_BAR_WIDTH))
                .child(render_bar(shown_percent, colors, fill_selector)),
        )
        .child(
            Label::new(render_window(window, now))
                .size(LabelSize::Caption)
                .color(Color::Muted),
        )
}

/// Every window of one agent, joined the way the reference display joins them.
pub fn render_windows(windows: &[UsageWindow], now: DateTime<Utc>) -> String {
    windows
        .iter()
        .map(|window| render_window(window, now))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The window closest to actually stopping you.
///
/// Highest percentage first, because that is the one that runs out. Ties break on
/// the nearer reset — of two windows equally full, the one that frees up sooner is
/// the less pressing of the two, so the *later* reset is the more constrained.
/// A window with no reset instant at all sorts last on that tiebreak: it is not
/// urgent in the way a countdown is.
///
/// Takes `now` so the comparison is against a fixed instant rather than the clock
/// moving under it mid-sort.
///
/// Two windows tied on *both* keys resolve to the later of the two, because
/// `max_by_key` returns the last maximum. Their percentages and countdowns are
/// identical by definition, so only the name shown differs — worth knowing, not
/// worth a tiebreak.
pub fn most_constrained(windows: &[UsageWindow], now: DateTime<Utc>) -> Option<&UsageWindow> {
    windows.iter().max_by_key(|window| {
        let until_reset = window
            .resets_at
            .map(|at| (at - now).num_seconds())
            // No reset instant means no deadline pressing, so it loses the
            // tiebreak rather than winning it by default.
            .unwrap_or(i64::MIN);
        (window.percent, until_reset)
    })
}

impl StatusItemView for AgentUsageIndicator {
    /// Nothing to do — and that is worth saying, because every other status item
    /// in this repo does something here.
    ///
    /// Quota belongs to the account, not to the buffer in front of you. The
    /// numbers are the same whichever tab is active, so following the active item
    /// would be work that could only produce the same answer.
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

/// Two units, never three: `6d 12h`, `1h 17m`, `17m`.
///
/// `None` once the instant has passed. A window whose reset time is in the past
/// means the data is stale, and rendering `0m` would state something the data
/// does not support — the countdown disappears and the percentage stands alone.
pub fn format_countdown(remaining: Duration) -> Option<String> {
    let total = remaining.as_secs();
    if total == 0 {
        return None;
    }

    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let minutes = (total % 3_600) / 60;

    Some(if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_parts::Part;
    use crate::usage_store::{AgentUsageStore, PollReason};

    /// The countdown thresholds, including the one that produces nothing.
    ///
    /// `Duration` rather than a wall clock so this is deterministic — the same
    /// reason `render_window` will take `now` as an argument rather than reading
    /// it.
    /// The glyph, not just the tint, says whether a read is running.
    ///
    /// Colour alone carried this once, and it told a user who already knew what
    /// the two colours meant and nobody else. Reverting to a single glyph would
    /// still compile and still pass every other test here, which is the whole
    /// reason this one exists.
    #[test]
    fn the_refresh_glyph_changes_while_a_read_is_running() {
        assert_eq!(refresh_glyph(false), IconName::RotateCw);
        // Must stay the glyph `IconButton::loading` draws for the panel's own
        // refresh button, or the two surfaces say the same thing differently.
        assert_eq!(refresh_glyph(true), IconName::LoadCircle);
    }

    #[test]
    fn a_countdown_shows_the_two_largest_units() {
        assert_eq!(
            format_countdown(Duration::from_secs(6 * 86_400 + 12 * 3_600)).as_deref(),
            Some("6d 12h"),
            "the weekly window in the reference display"
        );
        assert_eq!(
            format_countdown(Duration::from_secs(3_600 + 17 * 60)).as_deref(),
            Some("1h 17m"),
            "the session window in the reference display"
        );
        assert_eq!(
            format_countdown(Duration::from_secs(17 * 60)).as_deref(),
            Some("17m"),
            "under an hour, minutes carry it alone"
        );
        assert_eq!(
            format_countdown(Duration::from_secs(0)),
            None,
            "a window already past its reset says nothing rather than `0m`"
        );
    }

    /// Days are shown with hours, never with minutes — `6d 12h`, not `6d 12h 30m`.
    #[test]
    fn a_countdown_never_shows_three_units() {
        let rendered = format_countdown(Duration::from_secs(6 * 86_400 + 12 * 3_600 + 30 * 60))
            .expect("well inside the window");
        assert_eq!(rendered, "6d 12h");
        assert!(
            !rendered.contains('m'),
            "minutes alongside days is noise at that scale"
        );
    }

    /// The three real rows, rendered exactly as the reference display shows them.
    ///
    /// `now` is pinned to the instant the payload was recorded, so this asserts
    /// the formatting rather than the clock.
    #[test]
    fn the_reference_display_is_reproduced() {
        let now: DateTime<Utc> = "2026-08-21T11:12:59.983789+00:00".parse().unwrap();

        let session = UsageWindow {
            percent: 53,
            resets_at: Some("2026-08-21T12:29:59.983789+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Session,
        };
        let weekly = UsageWindow {
            percent: 10,
            resets_at: Some("2026-08-27T23:59:59.983816+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Weekly,
        };
        let scoped = UsageWindow {
            percent: 0,
            resets_at: None,
            label: Some("Fable".into()),
            kind: WindowKind::Weekly,
        };

        assert_eq!(render_window(&session, now), "53% used 1h 17m");
        assert_eq!(render_window(&weekly, now), "10% used 6d 12h");
        assert_eq!(render_window(&scoped, now), "0% used Fable");

        assert_eq!(
            render_windows(&[session, weekly, scoped], now),
            "53% used 1h 17m · 10% used 6d 12h · 0% used Fable",
            "the whole line, joined the way the reference joins it"
        );
    }

    /// A reset time already past means the data is stale. The percentage stands
    /// alone rather than claiming the window resets in `0m`.
    #[test]
    fn a_window_past_its_reset_drops_the_countdown() {
        let now: DateTime<Utc> = "2026-08-21T13:00:00+00:00".parse().unwrap();
        let stale = UsageWindow {
            percent: 53,
            resets_at: Some("2026-08-21T12:29:59+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Session,
        };

        assert_eq!(
            render_window(&stale, now),
            "53% used",
            "a negative countdown is not rendered at all"
        );
    }

    /// The bar beside each number turns as the window fills: the colour has to
    /// change before the number is the only thing that says you are nearly out.
    #[test]
    fn the_bar_warns_from_three_quarters_and_alarms_from_nine_tenths() {
        assert_eq!(usage_level(0), UsageLevel::Normal);
        assert_eq!(usage_level(74), UsageLevel::Normal);
        assert_eq!(usage_level(75), UsageLevel::Warning);
        assert_eq!(usage_level(89), UsageLevel::Warning);
        assert_eq!(usage_level(90), UsageLevel::Critical);
        assert_eq!(usage_level(100), UsageLevel::Critical);
    }

    /// A window with neither a reset time nor a name is just its percentage.
    #[test]
    fn a_window_with_nothing_to_qualify_it_is_just_a_percentage() {
        let now = Utc::now();
        let bare = UsageWindow {
            percent: 42,
            resets_at: None,
            label: None,
            kind: WindowKind::Unknown,
        };
        assert_eq!(render_window(&bare, now), "42% used");
    }

    /// Each agent keeps its own glyph, and an unknown one still gets something.
    #[test]
    fn every_agent_has_its_own_glyph() {
        let claude = agent_icon(&AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()));
        let codex = agent_icon(&AgentId::new(project::CODEX_AGENT_ID.to_string()));

        assert_ne!(
            claude, codex,
            "with two agents on one bar the glyph is what says which numbers are whose"
        );
        assert_eq!(
            agent_icon(&AgentId::new("something-else".to_string())),
            IconName::Sparkle,
            "an agent this build does not know still gets a mark"
        );
    }

    fn a_window() -> UsageWindow {
        UsageWindow {
            percent: 53,
            resets_at: None,
            label: None,
            kind: WindowKind::Session,
        }
    }

    fn nothing() -> Outcome {
        Outcome::Clear("nothing here".into())
    }

    /// Compact keeps the fullest window, not the first one.
    ///
    /// The reference payload happens to list the fullest window first, so a
    /// `.first()` would pass on it and be wrong the moment the weekly window
    /// overtakes the session one — which is the ordinary case late in a week.
    #[test]
    fn compact_keeps_the_window_closest_to_running_out() {
        let now: DateTime<Utc> = "2026-08-21T11:12:59+00:00".parse().unwrap();
        let windows = vec![
            UsageWindow {
                percent: 12,
                resets_at: Some("2026-08-21T12:29:59+00:00".parse().unwrap()),
                label: None,
                kind: WindowKind::Session,
            },
            UsageWindow {
                percent: 88,
                resets_at: Some("2026-08-27T23:59:59+00:00".parse().unwrap()),
                label: None,
                kind: WindowKind::Weekly,
            },
        ];

        let chosen = most_constrained(&windows, now).expect("two windows to choose from");
        assert_eq!(
            chosen.percent, 88,
            "the weekly window is the one that will stop you, even listed second"
        );
    }

    /// Equal percentages break on the reset that is further away.
    ///
    /// Of two windows equally full, the one that frees up sooner is the *less*
    /// pressing — so the later reset wins, not the nearer one.
    #[test]
    fn a_tie_on_percent_breaks_on_the_later_reset() {
        let now: DateTime<Utc> = "2026-08-21T11:12:59+00:00".parse().unwrap();
        let soon = UsageWindow {
            percent: 40,
            resets_at: Some("2026-08-21T12:00:00+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Session,
        };
        let later = UsageWindow {
            percent: 40,
            resets_at: Some("2026-08-27T12:00:00+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Weekly,
        };

        assert_eq!(
            most_constrained(&[soon.clone(), later.clone()], now)
                .unwrap()
                .kind,
            WindowKind::Weekly
        );
        assert_eq!(
            most_constrained(&[later, soon], now).unwrap().kind,
            WindowKind::Weekly,
            "and the answer does not depend on the order they arrived in"
        );
    }

    /// A window with no reset instant loses the tiebreak rather than winning it.
    ///
    /// `None` here is a model-scoped window, which has no deadline at all — it
    /// must not outrank a genuine countdown by accident.
    #[test]
    fn a_window_with_no_deadline_does_not_win_the_tiebreak() {
        let now = Utc::now();
        let scoped = UsageWindow {
            percent: 40,
            resets_at: None,
            label: Some("Fable".into()),
            kind: WindowKind::Weekly,
        };
        let counting = UsageWindow {
            percent: 40,
            resets_at: Some(now + chrono::Duration::hours(1)),
            label: None,
            kind: WindowKind::Session,
        };

        assert_eq!(
            most_constrained(&[scoped, counting], now).unwrap().kind,
            WindowKind::Session
        );
    }

    /// Nothing to choose from is `None`, not a panic and not a placeholder.
    #[test]
    fn no_windows_means_no_choice() {
        assert!(most_constrained(&[], Utc::now()).is_none());
    }

    /// Switching an agent off hides that agent and only that agent.
    #[test]
    fn switching_one_agent_off_leaves_the_other_alone() {
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![a_window()]),
            Outcome::Windows(vec![a_window()]),
            Utc::now(),
        );

        let mut settings = all_agents_shown();
        settings.codex_usage_button = false;

        let sources = store.source_states();
        let visible: Vec<_> = AgentUsageIndicator::visible_sources(&sources, &settings)
            .map(|source| source.agent.as_ref().to_string())
            .collect();
        assert_eq!(
            visible,
            vec![project::CLAUDE_CODE_AGENT_ID.to_string()],
            "Codex is switched off; Claude is untouched"
        );
        assert!(AgentUsageIndicator::has_anything_to_show(
            &store.source_states(),
            &settings
        ));
    }

    /// Switching both off leaves nothing to draw — and nothing to right-click.
    ///
    /// The second half is the known cost of putting the toggle menu on this item:
    /// with both agents hidden there is no target left, so the way back is the
    /// settings file. Asserted here so the hole is recorded rather than discovered.
    #[test]
    fn switching_both_agents_off_leaves_nothing_at_all() {
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![a_window()]),
            Outcome::Windows(vec![a_window()]),
            Utc::now(),
        );

        let mut settings = all_agents_shown();
        settings.claude_usage_button = false;
        settings.codex_usage_button = false;

        assert!(
            !AgentUsageIndicator::has_anything_to_show(&store.source_states(), &settings),
            "no numbers, no icons, and no right-click target"
        );
    }

    /// The settings a fresh install has: both agents on, every window shown.
    ///
    /// Built rather than read from the global store, because `Settings::get_global`
    /// needs a settings store initialised in the test app and these are tests of
    /// the display rules, not of settings loading.
    fn all_agents_shown() -> StatusBarSettings {
        StatusBarSettings {
            show: true,
            show_active_file: false,
            active_language_button: true,
            cursor_position_button: true,
            line_endings_button: false,
            active_encoding_button: settings::EncodingDisplayOptions::NonUtf8,
            claude_usage_button: true,
            codex_usage_button: true,
            copilot_usage_button: true,
            antigravity_usage_button: true,
            opencode_go_usage_button: true,
            gemini_usage_button: true,
            cursor_usage_button: true,
            cursor_usage_from_keychain: false,
            agent_usage_display: AgentUsageDisplay::Detailed,
            activity_indicator: true,
            active_toolchain_button: true,
            vim_mode_button: true,
            image_info_button: true,
            app_version_button: true,
        }
    }

    /// The seam `refresh` leans on to decide which agents to ask.
    ///
    /// `may_read_usage()` disables all real I/O under `test-support`, so no test
    /// here can observe an HTTP request or a subprocess spawn actually being
    /// skipped -- this is what can be proven instead: the decision is read
    /// straight off the settings, independently per agent.
    #[test]
    fn agents_to_fetch_reflects_each_agent_independently() {
        assert_eq!(
            AgentUsageStore::agents_to_fetch(&all_agents_shown()),
            (true, true),
            "defaults: both agents are asked"
        );

        let mut claude_off = all_agents_shown();
        claude_off.claude_usage_button = false;
        assert_eq!(
            AgentUsageStore::agents_to_fetch(&claude_off),
            (false, true),
            "Claude switched off, Codex untouched"
        );

        let mut codex_off = all_agents_shown();
        codex_off.codex_usage_button = false;
        assert_eq!(
            AgentUsageStore::agents_to_fetch(&codex_off),
            (true, false),
            "Codex switched off, Claude untouched"
        );

        let mut both_off = all_agents_shown();
        both_off.claude_usage_button = false;
        both_off.codex_usage_button = false;
        assert_eq!(
            AgentUsageStore::agents_to_fetch(&both_off),
            (false, false),
            "both off: nothing to fetch"
        );
    }

    /// Clearing a disabled agent's source must not disturb the agent still on
    /// screen.
    ///
    /// This is the guarantee the substitution in `refresh` leans on: `apply`
    /// writes each source independently, so an `Outcome::Clear` standing in for
    /// a disabled Claude cannot bleed into Codex's windows.
    #[test]
    fn clearing_one_source_leaves_the_other_untouched() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![a_window()]),
            Outcome::Windows(vec![a_window()]),
            now,
        );

        // Codex gets `Keep`, not another `Windows` or a `Clear`: this isolates
        // the assertion to `apply`'s independence between sources rather than
        // to what a real second fetch would have returned.
        store.apply(
            AgentUsageStore::disabled_outcome(),
            Outcome::Keep("still up to date".into()),
            now,
        );

        assert!(
            store.source_at(0).windows.is_empty(),
            "the disabled agent's windows are cleared"
        );
        assert_eq!(
            store.source_at(0).fetched_at,
            None,
            "and its read time goes with them"
        );
        assert_eq!(
            store.source_at(1).windows.len(),
            1,
            "the agent still on screen is untouched by the other's Clear"
        );
    }

    /// `Keep` holds the numbers; `Clear` takes them away.
    ///
    /// This is the one decision in the refresh path that is not obvious, and it
    /// goes both ways for a reason: a network blink should not empty the bar, but
    /// a number the user is no longer entitled to see is describing a state that
    /// no longer exists.
    #[test]
    fn keep_holds_the_last_numbers_and_clear_takes_them_away() {
        let now = Utc::now();

        let mut store = AgentUsageStore::test_new();
        store.apply(Outcome::Windows(vec![a_window()]), nothing(), now);
        assert!(
            AgentUsageIndicator::has_anything_to_show(&store.source_states(), &all_agents_shown()),
            "a good read shows numbers"
        );

        store.apply(
            Outcome::Keep("the endpoint could not be reached".into()),
            nothing(),
            now,
        );
        assert!(
            AgentUsageIndicator::has_anything_to_show(&store.source_states(), &all_agents_shown()),
            "a transient failure must not empty the bar -- the panel carries the reason"
        );
        assert_eq!(
            store.source_at(0).reason.as_ref().map(|r| r.as_ref()),
            Some("the endpoint could not be reached"),
            "and the reason is kept verbatim for the panel to show"
        );

        store.apply(
            Outcome::Clear("no sign-in was found".into()),
            nothing(),
            now,
        );
        assert!(
            !AgentUsageIndicator::has_anything_to_show(&store.source_states(), &all_agents_shown()),
            "a number the user is no longer entitled to must go"
        );
        assert_eq!(
            store.source_at(0).fetched_at,
            None,
            "and the read time goes with it, or the panel would date absent data"
        );
    }

    /// Each source's failure vocabulary maps onto the same three outcomes.
    ///
    /// This is what lets the indicator stay ignorant of HTTP statuses and missing
    /// binaries alike — and the mapping is where a mistake would be invisible.
    #[test]
    fn each_source_maps_its_own_failures_onto_the_shared_outcomes() {
        assert!(matches!(
            Outcome::from(Err::<_, claude::Unavailable>(claude::Unavailable::Request(
                "blink".into()
            ))),
            Outcome::Keep(_)
        ));
        for cleared in [
            claude::Unavailable::RuntimeOverride,
            claude::Unavailable::NoCredentials,
            claude::Unavailable::UnsupportedPlan,
        ] {
            assert!(
                matches!(
                    Outcome::from(Err::<Vec<_>, _>(cleared.clone())),
                    Outcome::Clear(_)
                ),
                "{cleared:?} means the display is no longer warranted"
            );
        }

        assert!(matches!(
            Outcome::from(Err::<_, codex::Unavailable>(codex::Unavailable::Failed(
                "would not start".into()
            ))),
            Outcome::Keep(_),
        ));
        assert!(matches!(
            Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
            Outcome::Clear(_),
        ));
        assert!(
            matches!(
                Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::Unreadable(
                    "odd".into()
                ))),
                Outcome::Clear(_),
            ),
            "a payload this build cannot read will not fix itself between ticks"
        );
    }

    /// The reasons this crate writes itself have to fit a 340px panel row next to
    /// the agent's name, and next to a countdown when there are stale numbers too.
    /// The row truncates rather than overflowing now, but a truncated sentence
    /// tells the reader nothing — so these stay short.
    ///
    /// The bound is the longest string that was already here when this was
    /// written. It exists because a 61-character one was added and overflowed the
    /// panel on sight, and writing it revealed a pre-existing 84-character one.
    ///
    /// **Scope, deliberately narrow.** This covers only the variants carrying a
    /// fixed string. `Unavailable::Request` and `codex::Unavailable::Failed`
    /// interpolate an OS error — `codex.rs` formats
    /// `"codex app-server would not start: {error}"`, and a routine
    /// `std::io::Error` message takes that past 70 characters. Those cannot be
    /// bounded at compile time, so what protects the row for them is the layout's
    /// `min_w_0` + `truncate`, not any promise about length. Do not read this test
    /// as covering them.
    #[test]
    fn fixed_reasons_fit_the_panel_row() {
        const BUDGET: usize = 48;

        // A WSL distro's name, and an SSH host at the length one typically
        // runs to.
        const HOSTS: [&str; 2] = ["Ubuntu-22.04", "build-box.corp.local"];

        let mut reasons = vec![
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::RateLimited {
                retry_after: None,
            })),
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::Unauthorized(
                claude::TokenFingerprint::of("fake-token"),
            ))),
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::RuntimeOverride)),
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::NoCredentials)),
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::UnsupportedPlan)),
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::CredentialsUnreadable)),
            Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
            Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
            Outcome::Keep(crate::usage_cache::RESTORED_REASON.into()),
        ];
        for host in HOSTS {
            for unavailable in [
                claude::Unavailable::NoCredentials,
                claude::Unavailable::CredentialsUnreadable,
                claude::Unavailable::HostUnavailable,
            ] {
                reasons.push(Outcome::from_claude(Err(unavailable), Some(host)));
            }
            for unavailable in [
                codex::Unavailable::NotInstalled,
                codex::Unavailable::HostUnavailable,
            ] {
                reasons.push(Outcome::from_codex(Err(unavailable), Some(host)));
            }
        }

        for outcome in &reasons {
            let reason = match outcome {
                Outcome::Keep(reason) | Outcome::Clear(reason) => reason,
                Outcome::Windows(_) | Outcome::Absent => continue,
            };
            assert!(
                reason.chars().count() <= BUDGET,
                "{reason:?} is {} characters; the panel row has room for about \
                 {BUDGET} beside the agent's name",
                reason.chars().count()
            );
        }
    }

    /// Regaining focus used to fetch unconditionally, so alt-tabbing in and out
    /// was one request per tab — against an endpoint this editor shares with the
    /// Claude Code CLI on one token. These are the conditions under which that
    /// immediate fetch may be skipped.
    #[test]
    fn an_attempt_made_recently_lets_activation_skip_asking_again() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();

        assert!(
            store.should_fetch(PollReason::Activation, now),
            "nothing has been asked yet — the first activation is the one the user \
             notices, and it must not be the one that is skipped"
        );

        store.set_last_polled_at(Some(now));
        assert!(
            !store.should_fetch(PollReason::Activation, now),
            "just asked"
        );
        assert!(
            !store.should_fetch(PollReason::Activation, now + chrono::Duration::seconds(29)),
            "still inside the window"
        );
        assert!(
            store.should_fetch(PollReason::Activation, now + chrono::Duration::seconds(31)),
            "past the window, ask again"
        );
    }

    /// The throttle must key on the attempt, never on the answer.
    ///
    /// An earlier version asked "is every source's data fresh?" — which reads as
    /// the careful choice and is exactly backwards. `Outcome::Keep` never stamps a
    /// source, so a persistent 429 left the throttle permanently disengaged, and
    /// every activation during an outage then cost a whole retry chain instead of
    /// one request: the sustained-rate-limit case, the one this feature exists
    /// for, made several times worse rather than better.
    #[test]
    fn a_failing_source_does_not_disengage_the_throttle() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        store.set_last_polled_at(Some(now));

        store.apply(
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::RateLimited {
                retry_after: None,
            })),
            Outcome::Keep("codex would not start".into()),
            now,
        );
        assert!(
            !store.should_fetch(PollReason::Activation, now),
            "a 429 is still an attempt; asking again immediately is what earned it"
        );
        assert_eq!(
            store.source_at(0).fetched_at,
            None,
            "and nothing about it made the data fresh — which is why the throttle \
             must not be asking that question"
        );
    }

    /// The common case, not an edge case: most users have no Codex CLI, so that
    /// source is `Clear` forever and its `fetched_at` is `None` forever. Keying
    /// the throttle on success would have meant it never engaged for them at all.
    #[test]
    fn a_source_that_will_never_answer_does_not_disengage_the_throttle() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        store.set_last_polled_at(Some(now));

        store.apply(
            Outcome::Windows(Vec::new()),
            Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
            now,
        );
        assert_eq!(
            store.source_at(1).fetched_at,
            None,
            "Clear nulls it, and an uninstalled CLI never un-nulls it"
        );
        assert!(
            !store.should_fetch(PollReason::Activation, now),
            "the throttle still works for a Claude-only user"
        );
    }

    /// Being asked too often says nothing about whether the numbers already on
    /// screen are still true, so they stay.
    #[test]
    fn rate_limiting_keeps_the_numbers_it_already_had() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![UsageWindow {
                percent: 42,
                resets_at: None,
                label: None,
                kind: WindowKind::Session,
            }]),
            Outcome::Windows(Vec::new()),
            now,
        );

        store.apply(
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::RateLimited {
                retry_after: None,
            })),
            Outcome::Windows(Vec::new()),
            now,
        );
        assert_eq!(
            store.source_at(0).windows.len(),
            1,
            "the 42% must survive a 429"
        );
        assert!(
            store
                .source_at(0)
                .reason
                .as_ref()
                .is_some_and(|reason| reason.contains("too often")),
            "and the tooltip must say why it is not fresh"
        );
    }

    /// One agent missing must not hide the other's numbers.
    ///
    /// The likely real-world state on most machines: Claude signed in, Codex not
    /// installed. Codex's absence has to be silent in the bar and explained in the
    /// panel, without touching Claude's row.
    #[test]
    fn one_agent_being_absent_does_not_hide_the_other() {
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![a_window()]),
            Outcome::Clear("the codex CLI is not installed".into()),
            Utc::now(),
        );

        assert!(
            AgentUsageIndicator::has_anything_to_show(&store.source_states(), &all_agents_shown()),
            "Claude still reports"
        );
        assert!(
            store.source_at(1).windows.is_empty(),
            "and Codex contributes no row rather than an empty icon"
        );
        assert_eq!(
            store.source_at(1).reason.as_ref().map(|r| r.as_ref()),
            Some("the codex CLI is not installed"),
            "the reason has to survive for the panel to explain the absence"
        );
        assert!(
            store.source_at(0).fetched_at.is_some(),
            "and Claude's read time is untouched by Codex failing"
        );
    }

    /// A successful read that reports no windows is nothing to show, not an error.
    #[test]
    fn a_read_with_no_windows_shows_nothing_without_complaining() {
        let mut store = AgentUsageStore::test_new();
        store.apply(Outcome::Windows(vec![a_window()]), nothing(), Utc::now());
        store.apply(Outcome::Windows(Vec::new()), nothing(), Utc::now());

        assert!(!AgentUsageIndicator::has_anything_to_show(
            &store.source_states(),
            &all_agents_shown()
        ));
        assert!(
            store.source_at(0).reason.is_none(),
            "nothing went wrong, so nothing is reported as wrong"
        );
    }

    /// The indicator of `store`, drawn in a window nobody focused, so it
    /// starts no read.
    fn drawn(
        store: &Entity<AgentUsageStore>,
        cx: &mut gpui::TestAppContext,
    ) -> gpui::VisualTestContext {
        let store = store.clone();
        let (_indicator, cx) = cx
            .add_window_view(move |window, cx| AgentUsageIndicator::with_store(store, window, cx));
        cx.run_until_parked();
        cx.clone()
    }

    const CLAUDE_PLACEHOLDER: &str = "agent-usage-loading-claude-acp";
    const CODEX_PLACEHOLDER: &str = "agent-usage-loading-codex-acp";
    const CLAUDE_STALE: &str = "agent-usage-stale-claude-acp";
    const CODEX_STALE: &str = "agent-usage-stale-codex-acp";

    fn change(
        store: &Entity<AgentUsageStore>,
        cx: &mut gpui::VisualTestContext,
        change: impl FnOnce(&mut AgentUsageStore),
    ) {
        store.update(cx, |store, cx| {
            change(store);
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_first_read_under_way_holds_the_agents_places(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        assert!(
            cx.debug_bounds(CLAUDE_PLACEHOLDER).is_none(),
            "nothing is under way, so there is nothing to wait for"
        );

        change(&store, cx, |store| store.mark_fetching());
        assert!(cx.debug_bounds(CLAUDE_PLACEHOLDER).is_some());
        assert!(cx.debug_bounds(CODEX_PLACEHOLDER).is_some());

        change(&store, cx, |store| {
            store.apply_part(
                Part::Codex {
                    outcome: Outcome::Clear("the codex CLI is not installed".into()),
                    home: None,
                    sign_in: None,
                },
                Utc::now(),
            )
        });
        assert!(cx.debug_bounds(CLAUDE_PLACEHOLDER).is_some());
        assert!(
            cx.debug_bounds(CODEX_PLACEHOLDER).is_none(),
            "it has answered"
        );

        change(&store, cx, |store| {
            store.apply_part(
                Part::Claude {
                    outcome: Outcome::Windows(vec![a_window()]),
                    answer: None,
                    home: None,
                    sign_in: None,
                },
                Utc::now(),
            )
        });
        assert!(cx.debug_bounds(CLAUDE_PLACEHOLDER).is_none());
        assert!(cx.debug_bounds("agent-usage-bar-0").is_some());
    }

    fn percent_of(percent: u8) -> UsageWindow {
        UsageWindow {
            percent,
            ..a_window()
        }
    }

    fn answered(windows: Vec<UsageWindow>) -> Part {
        Part::Claude {
            outcome: Outcome::Windows(windows),
            answer: None,
            home: None,
            sign_in: None,
        }
    }

    fn fill_width(cx: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Pixels {
        cx.debug_bounds(selector)
            .expect("the fill is drawn")
            .size
            .width
    }

    /// Moves the clock on and draws the frame the slide would have asked for.
    fn later(store: &Entity<AgentUsageStore>, milliseconds: u64, cx: &mut gpui::VisualTestContext) {
        cx.executor()
            .advance_clock(Duration::from_millis(milliseconds));
        change(store, cx, |_| {});
    }

    const CLAUDE_FILL: &str = "agent-usage-fill-claude-acp-0";
    const CODEX_FILL: &str = "agent-usage-fill-codex-acp-0";

    #[gpui::test]
    fn a_fill_slides_to_a_new_percentage_over_300_ms(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(25)]), Utc::now())
        });
        let old = fill_width(cx, CLAUDE_FILL);
        assert_eq!(old, px(7.), "the first showing is not a slide");

        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(75)]), Utc::now())
        });
        assert_eq!(fill_width(cx, CLAUDE_FILL), old, "it starts where it was");

        later(&store, 150, cx);
        let midway = fill_width(cx, CLAUDE_FILL);
        assert!(midway > old && midway < px(21.), "{midway:?}");

        later(&store, 150, cx);
        assert_eq!(fill_width(cx, CLAUDE_FILL), px(21.));
    }

    #[gpui::test]
    fn an_agent_appearing_before_another_does_not_move_its_fill(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(
                Part::Codex {
                    outcome: Outcome::Windows(vec![percent_of(75)]),
                    home: None,
                    sign_in: None,
                },
                Utc::now(),
            )
        });
        assert_eq!(fill_width(cx, CODEX_FILL), px(21.));

        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(25)]), Utc::now())
        });
        assert_eq!(fill_width(cx, CLAUDE_FILL), px(7.));
        assert_eq!(fill_width(cx, CODEX_FILL), px(21.));
    }

    /// A frame asked for while nothing moves is a status bar drawn for ever.
    #[gpui::test]
    fn frames_are_asked_for_only_while_a_fill_is_moving(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (indicator, cx) = cx.add_window_view({
            let store = store.clone();
            move |window, cx| AgentUsageIndicator::with_store(store, window, cx)
        });
        let frames = |cx: &mut gpui::VisualTestContext| {
            indicator.read_with(cx, |indicator, _| indicator.frames_requested)
        };
        // Two windows nothing but their order tells apart.
        let twins = |first: u8, second: u8| {
            let unnamed = |percent| UsageWindow {
                kind: WindowKind::Unknown,
                ..percent_of(percent)
            };
            answered(vec![unnamed(first), unnamed(second)])
        };

        change(&store, cx, |store| {
            store.apply_part(twins(10, 60), Utc::now())
        });
        later(&store, 10, cx);
        assert_eq!(frames(cx), 0, "nothing has changed since it was shown");

        change(&store, cx, |store| {
            store.apply_part(twins(20, 60), Utc::now())
        });
        assert!(frames(cx) > 0, "one is on its way");

        later(&store, 300, cx);
        let after_the_slide = frames(cx);
        later(&store, 10, cx);
        later(&store, 1000, cx);
        assert_eq!(frames(cx), after_the_slide, "it has arrived");
    }

    #[gpui::test]
    fn numbers_kept_after_a_failed_read_are_marked_until_a_fresh_answer(
        cx: &mut gpui::TestAppContext,
    ) {
        init_theme(cx);
        let fresh = || Outcome::Windows(vec![a_window()]);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);

        change(&store, cx, |store| {
            store.apply(fresh(), fresh(), Utc::now())
        });
        assert!(cx.debug_bounds(CLAUDE_STALE).is_none());

        change(&store, cx, |store| {
            store.apply(
                Outcome::Keep("the request timed out".into()),
                fresh(),
                Utc::now(),
            )
        });
        assert!(cx.debug_bounds(CLAUDE_STALE).is_some());
        assert!(cx.debug_bounds(CODEX_STALE).is_none());

        change(&store, cx, |store| {
            store.apply(fresh(), fresh(), Utc::now())
        });
        assert!(cx.debug_bounds(CLAUDE_STALE).is_none());
    }

    /// Applying always ends the in-flight state, however it turned out.
    ///
    /// Left set, the click would be disabled for good and the poll loop would skip
    /// every tick from then on — a single failure would silently stop all refreshes.
    #[gpui::test]
    fn applying_a_result_always_clears_the_in_flight_flag(cx: &mut gpui::TestAppContext) {
        for outcome in [
            Outcome::Windows(vec![a_window()]),
            Outcome::Windows(Vec::new()),
            Outcome::Keep("blink".into()),
            Outcome::Clear("gone".into()),
        ] {
            let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
            store.update(cx, |store, cx| {
                store.mark_fetching();
                store.apply_parts(
                    futures::stream::iter([
                        Part::Claude {
                            outcome,
                            answer: None,
                            home: None,
                            sign_in: None,
                        },
                        Part::Codex {
                            outcome: nothing(),
                            home: None,
                            sign_in: None,
                        },
                    ]),
                    cx,
                );
            });
            cx.run_until_parked();
            assert!(
                !store.read_with(cx, |store, _| store.is_fetching()),
                "a stuck flag disables the click and mutes the poll loop for ever"
            );
        }
    }

    /// Whatever reaches the screen, it must not be credential-shaped.
    #[test]
    fn no_reason_reaching_the_screen_is_credential_shaped() {
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Clear("no Claude Code sign-in was found on this machine".into()),
            Outcome::Clear("the codex CLI is not installed".into()),
            Utc::now(),
        );

        let now = Utc::now();
        for source in &store.source_states() {
            // Through the panel's own renderer, because that is the only surface a
            // reason reaches now that the status bar has no tooltip.
            let shown = crate::usage_panel::UsagePanel::source_status(source, now);
            assert!(!shown.is_empty(), "a silent agent still says why");
            for forbidden in ["Bearer", "sk-", "accessToken", "Authorization"] {
                assert!(
                    !shown.contains(forbidden),
                    "this is user-visible text; `{forbidden}` has no business in it"
                );
            }
        }
    }

    /// An indicator holding nothing must not reserve space.
    ///
    /// The reason this store exists: a window full of workspaces is one reader.
    ///
    /// The status bar builds an indicator per `Workspace`, and this fork keeps a
    /// workspace per project inside one window. Eight of them used to mean eight
    /// poll loops against one endpoint on one token. They must now all resolve to
    /// the same store, because that is what makes it one loop.
    #[gpui::test]
    fn every_indicator_in_the_app_reads_one_store(cx: &mut gpui::TestAppContext) {
        // An empty root, so building the indicators does not also draw them:
        // drawing reads settings this crate's tests deliberately do without.
        let window = cx.add_window(|_, _| gpui::Empty);

        let stores: Vec<_> = (0..8)
            .map(|_| {
                window
                    .update(cx, |_, window, cx| {
                        cx.new(|cx| AgentUsageIndicator::new(window, cx))
                            .read(cx)
                            .store
                            .clone()
                    })
                    .expect("the window was just built")
            })
            .collect();

        let first = stores[0].entity_id();
        for (index, store) in stores.iter().enumerate() {
            assert_eq!(
                store.entity_id(),
                first,
                "indicator {index} built its own store, which is one more poll loop"
            );
        }
    }

    /// One window holds a workspace per project, each with its own status bar.
    /// Each bar's indicator speaks for its own project's account, whichever
    /// workspace has focus.
    #[gpui::test]
    async fn each_status_bar_reads_the_store_for_its_own_project(
        cx: &mut gpui::TestAppContext,
        server_cx: &mut gpui::TestAppContext,
    ) {
        let fs = fs::FakeFs::new(cx.executor());
        let (remote, _server) = project::Project::test_remote(fs.clone(), cx, server_cx).await;
        let local = project::Project::test(fs, [], cx).await;
        let window = cx.add_window(|_, _| gpui::Empty);

        let store_of = |project: &Entity<project::Project>, cx: &mut gpui::TestAppContext| {
            window
                .update(cx, |_, window, cx| {
                    cx.new(|cx| AgentUsageIndicator::for_project(project, window, cx))
                        .read(cx)
                        .store
                        .clone()
                })
                .expect("the window was just built")
        };
        let remote_bar = store_of(&remote, cx);
        let local_bar = store_of(&local, cx);

        assert_eq!(
            remote_bar.entity_id(),
            cx.update(|cx| AgentUsageStore::for_project(&remote, cx))
                .entity_id(),
            "the remote workspace's bar reads its host's account"
        );
        assert_eq!(
            local_bar.entity_id(),
            cx.update(|cx| AgentUsageStore::global(cx)).entity_id(),
            "the local workspace's bar reads this machine's account"
        );
        assert_ne!(remote_bar.entity_id(), local_bar.entity_id());
    }

    /// A remote host's reasons -- signed out there, unreachable -- are why a
    /// window running its agents there has no numbers, so they reach the bar
    /// as a muted mark the panel explains. This machine's stay silent, as
    /// they always have.
    #[gpui::test]
    fn another_machine_s_reasons_reach_the_bar_and_this_machine_s_do_not(
        cx: &mut gpui::TestAppContext,
    ) {
        let signed_out = |store: &mut AgentUsageStore| {
            store.apply(
                Outcome::from_claude(
                    Err(claude::Unavailable::NoCredentials),
                    Some("Ubuntu-22.04"),
                ),
                Outcome::from_codex(Err(codex::Unavailable::NotInstalled), Some("Ubuntu-22.04")),
                Utc::now(),
            );
        };
        let remote = cx.new(|_| {
            let mut store = AgentUsageStore::test_for_host("Ubuntu-22.04");
            signed_out(&mut store);
            store
        });
        let this_machine = cx.new(|_| {
            let mut store = AgentUsageStore::test_new();
            store.apply(
                Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::NoCredentials)),
                Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
                Utc::now(),
            );
            store
        });
        let not_yet_read = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));

        let drawing_of = |store: &Entity<AgentUsageStore>,
                          settings: &StatusBarSettings,
                          cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| {
                AgentUsageIndicator::drawing(
                    &store.source_states(),
                    settings,
                    store.speaks_for_another_machine(),
                    store.is_fetching(),
                )
            })
        };

        let shown = all_agents_shown();
        assert_eq!(drawing_of(&remote, &shown, cx), Drawing::Reasons);
        assert_eq!(
            drawing_of(&this_machine, &shown, cx),
            Drawing::Nothing,
            "no sign-in on this machine is most installs, and says nothing"
        );

        // The panel opens from the bar, and its refresh is the only way on.
        let not_given = cx.new(|_| {
            let mut store = AgentUsageStore::test_new();
            store.apply(
                Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::CredentialsUnanswered)),
                Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
                Utc::now(),
            );
            store.set_claude_polling(crate::usage_store::ClaudePolling::Unanswered);
            store
        });
        let says_why = |store: &Entity<AgentUsageStore>, cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| {
                AgentUsageIndicator::drawing(
                    &store.source_states(),
                    &all_agents_shown(),
                    store.says_why_nothing_is_shown(),
                    store.is_fetching(),
                )
            })
        };
        assert_eq!(says_why(&this_machine, cx), Drawing::Nothing);
        assert_eq!(
            says_why(&not_given, cx),
            Drawing::Reasons,
            "a sign-in that was not given can only be asked for again from the panel"
        );
        assert_eq!(
            drawing_of(&not_yet_read, &shown, cx),
            Drawing::Nothing,
            "before the first read there is no reason to give"
        );

        let claude_only = StatusBarSettings {
            codex_usage_button: false,
            ..all_agents_shown()
        };
        assert_eq!(drawing_of(&remote, &claude_only, cx), Drawing::Reasons);
        let neither = StatusBarSettings {
            claude_usage_button: false,
            codex_usage_button: false,
            ..all_agents_shown()
        };
        assert_eq!(
            drawing_of(&remote, &neither, cx),
            Drawing::Nothing,
            "switched off means silent, wherever the account is"
        );

        remote.update(cx, |store, _| {
            store.apply(
                Outcome::Windows(vec![a_window()]),
                Outcome::Keep("unchanged".into()),
                Utc::now(),
            );
        });
        assert_eq!(drawing_of(&remote, &shown, cx), Drawing::Numbers);
    }

    /// The status bar puts a gap between items, so an item that returns a flex
    /// box rather than a bare `div` shifts everything beside it while showing
    /// nothing — visible as a hole in the bar on any build where no agent is
    /// configured, which is most of them.
    #[gpui::test]
    fn an_indicator_with_no_data_shows_nothing(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| AgentUsageStore::test_new());

        store.read_with(cx, |store, _| {
            assert!(
                !AgentUsageIndicator::has_anything_to_show(
                    &store.source_states(),
                    &all_agents_shown()
                ),
                "a fresh indicator has no source and therefore nothing to say"
            );
        });
    }

    /// An agent that answered but reported no windows is still nothing to show.
    ///
    /// This is the case a naive `!usage.is_empty()` gets wrong: the vector has an
    /// entry, so the check passes, and the bar draws an agent icon with no number
    /// beside it.
    #[gpui::test]
    fn an_agent_with_no_windows_is_still_nothing_to_show(cx: &mut gpui::TestAppContext) {
        // A source that answered with no windows: the vector has an entry, so a
        // naive `!sources.is_empty()` would pass and draw an icon with no number.
        let store = cx.new(|_| {
            let mut store = AgentUsageStore::test_new();
            store.apply(Outcome::Windows(Vec::new()), nothing(), Utc::now());
            store
        });

        store.read_with(cx, |store, _| {
            assert!(
                !AgentUsageIndicator::has_anything_to_show(
                    &store.source_states(),
                    &all_agents_shown()
                ),
                "an icon with no percentage beside it reads as 0%, which is a lie"
            );
        });
    }

    /// Copilot, Antigravity and OpenCode Go are on the bar only while they have
    /// numbers: signed out is no item at all, and switched off hides one that
    /// has some.
    #[gpui::test]
    fn a_signed_out_local_agent_has_no_item(cx: &mut gpui::TestAppContext) {
        use crate::usage_store::LocalAgent;

        let store = cx.new(|_| {
            let mut store = AgentUsageStore::test_new();
            store.apply(Outcome::Windows(vec![a_window()]), nothing(), Utc::now());
            store.apply_local(LocalAgent::Copilot, Outcome::Absent, Utc::now());
            store.apply_local(LocalAgent::Antigravity, Outcome::Absent, Utc::now());
            store.apply_local(
                LocalAgent::OpenCodeGo,
                Outcome::Windows(vec![a_window()]),
                Utc::now(),
            );
            store
        });

        let visible = |settings: &StatusBarSettings, cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| {
                AgentUsageIndicator::visible_sources(&store.source_states(), settings)
                    .map(|source| source.agent.as_ref().to_string())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            visible(&all_agents_shown(), cx),
            vec![
                project::CLAUDE_CODE_AGENT_ID.to_string(),
                project::OPENCODE_AGENT_ID.to_string()
            ],
            "the signed-out Copilot and Antigravity have no item"
        );
        let go_off = StatusBarSettings {
            opencode_go_usage_button: false,
            ..all_agents_shown()
        };
        assert_eq!(
            visible(&go_off, cx),
            vec![project::CLAUDE_CODE_AGENT_ID.to_string()]
        );

        let remote = cx.new(|_| {
            let mut store = AgentUsageStore::test_for_host("Ubuntu-22.04");
            store.apply(
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
                Outcome::Keep(UNAVAILABLE_FOR_CONNECTION.into()),
                Utc::now(),
            );
            store
        });
        remote.read_with(cx, |store, _| {
            assert_eq!(
                AgentUsageIndicator::drawing(
                    &store.source_states(),
                    &all_agents_shown(),
                    true,
                    false,
                ),
                Drawing::Reasons,
                "an absent agent has no reason to give, and does not stop the others giving theirs"
            );
        });
    }

    fn init_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    #[gpui::test]
    fn the_fill_follows_how_full_the_window_is_on_a_hairline_track(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        cx.update(|cx| {
            let status = cx.theme().status().clone();
            let track = cx.theme().colors().border;
            for (level, fill) in [
                (UsageLevel::Normal, status.success),
                (UsageLevel::Warning, status.warning),
                (UsageLevel::Critical, status.error),
            ] {
                assert_eq!(
                    usage_bar_colors(level, cx),
                    UsageBarColors { track, fill },
                    "{level:?}"
                );
            }
        });
    }

    /// Every built-in agent gets its own vendor mark; only an id nobody registered
    /// falls back to the generic one.
    #[test]
    fn every_built_in_agent_has_its_own_glyph() {
        let glyph = |id: &str| agent_icon(&AgentId::new(id.to_string()));
        assert_eq!(glyph(project::CLAUDE_CODE_AGENT_ID), IconName::AiClaude);
        assert_eq!(glyph(project::CODEX_AGENT_ID), IconName::AiOpenAi);
        assert_eq!(
            glyph(project::ANTIGRAVITY_AGENT_ID),
            IconName::AiAntigravity
        );
        assert_eq!(glyph(project::COPILOT_AGENT_ID), IconName::AiCopilot);
        assert_eq!(glyph(project::OPENCODE_AGENT_ID), IconName::AiOpencode);
        assert_eq!(glyph(project::DROID_AGENT_ID), IconName::AiDroid);
        assert_eq!(glyph(project::PI_AGENT_ID), IconName::AiPi);
        assert_eq!(glyph(project::GEMINI_AGENT_ID), IconName::AiGemini);
        assert_eq!(glyph(project::CURSOR_AGENT_ID), IconName::AiCursor);
        assert_eq!(glyph(project::AMP_AGENT_ID), IconName::AiAmp);
        assert_eq!(glyph(project::GOOSE_AGENT_ID), IconName::AiGoose);
        assert_eq!(glyph(project::QWEN_CODE_AGENT_ID), IconName::AiQwen);
        assert_eq!(glyph("some-unregistered-agent"), IconName::Sparkle);
    }

    struct WindowItemView;

    impl Render for WindowItemView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let window = UsageWindow {
                percent: 53,
                resets_at: None,
                label: None,
                kind: WindowKind::Session,
            };
            render_window_item(&window, Utc::now(), 53., 0, "fill".into(), cx)
        }
    }

    #[gpui::test]
    fn a_usage_bar_is_28_wide_and_4_high(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let (_view, cx) = cx.add_window_view(|_, _| WindowItemView);
        cx.run_until_parked();
        let bar = cx
            .debug_bounds("agent-usage-bar-0")
            .expect("the usage bar is drawn");
        assert_eq!(bar.size.width, px(28.));
        assert_eq!(bar.size.height, px(4.));
    }
}

/// Stand-ins for the machine a project lives on, and a way to read what this
/// crate logs.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::sync::Mutex;
    #[cfg(unix)]
    use std::sync::OnceLock;

    use util::command::{Command, CommandHost};
    use util::paths::PathStyle;

    /// One command a [`RecordingHost`] was asked for.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct Asked {
        pub program: String,
        pub args: Vec<String>,
        pub env: Vec<(String, String)>,
    }

    /// A remote host that records every command it is asked for and answers
    /// each with `/bin/sh -c <script>` on this machine, or refuses the way a
    /// host whose connection is down does.
    pub(crate) struct RecordingHost {
        name: String,
        script: Option<String>,
        environment: Vec<(String, String)>,
        asked: Mutex<Vec<Asked>>,
    }

    impl RecordingHost {
        pub(crate) fn running(script: &str) -> Self {
            Self {
                name: "Ubuntu-22.04".to_string(),
                script: Some(script.to_string()),
                environment: Vec::new(),
                asked: Mutex::new(Vec::new()),
            }
        }

        pub(crate) fn disconnected() -> Self {
            Self {
                script: None,
                ..Self::running("")
            }
        }

        pub(crate) fn with_environment(mut self, name: &str, value: &str) -> Self {
            self.environment.push((name.to_string(), value.to_string()));
            self
        }

        pub(crate) fn asked(&self) -> Vec<Asked> {
            self.asked
                .lock()
                .expect("the record is not poisoned")
                .clone()
        }
    }

    impl CommandHost for RecordingHost {
        fn command(
            &self,
            program: &str,
            args: &[&str],
            env: &[(&str, &str)],
            _cwd: Option<&Path>,
        ) -> anyhow::Result<Command> {
            self.asked
                .lock()
                .expect("the record is not poisoned")
                .push(Asked {
                    program: program.to_string(),
                    args: args.iter().map(|arg| arg.to_string()).collect(),
                    env: env
                        .iter()
                        .map(|(name, value)| (name.to_string(), value.to_string()))
                        .collect(),
                });
            let Some(script) = &self.script else {
                anyhow::bail!("{} is not connected", self.name);
            };
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", script])
                .envs(env.iter().copied())
                .kill_on_drop(true);
            Ok(command)
        }

        fn path_style(&self) -> PathStyle {
            PathStyle::Posix
        }

        fn remote_name(&self) -> Option<String> {
            Some(self.name.clone())
        }

        fn environment_variable(&self, name: &str) -> Option<String> {
            self.environment
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[cfg(unix)]
    struct CapturingLogger {
        lines: Mutex<Vec<String>>,
    }

    #[cfg(unix)]
    impl log::Log for CapturingLogger {
        fn enabled(&self, _metadata: &log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &log::Record) {
            if let Ok(mut lines) = self.lines.lock() {
                lines.push(format!("{} {}", record.level(), record.args()));
            }
        }

        fn flush(&self) {}
    }

    #[cfg(unix)]
    static LOGGER: OnceLock<CapturingLogger> = OnceLock::new();

    /// Every line logged in this test binary so far, at every level.
    ///
    /// Shared by the tests running beside the caller, so a caller asserts on
    /// what must never appear, plus a line only its own run could have written.
    #[cfg(unix)]
    pub(crate) fn captured_log() -> Vec<String> {
        install_log_capture();
        LOGGER
            .get()
            .and_then(|logger| logger.lines.lock().ok().map(|lines| lines.clone()))
            .unwrap_or_default()
    }

    #[cfg(unix)]
    pub(crate) fn install_log_capture() {
        let logger = LOGGER.get_or_init(|| CapturingLogger {
            lines: Mutex::new(Vec::new()),
        });
        if log::set_logger(logger).is_ok() {
            log::set_max_level(log::LevelFilter::Trace);
        }
    }
}
