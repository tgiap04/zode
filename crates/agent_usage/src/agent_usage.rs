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
//! holds its own credentials, and over HTTP when that cannot answer -- so they
//! meet at [`UsageWindow`], a shape this crate owns rather than either vendor's.

mod account_left_spent;
mod account_switch;
mod account_switch_seen;
pub mod antigravity;
mod api_spend;
pub mod claude;
mod claude_credits;
mod claude_holds;
mod claude_plan;
mod claude_reply;
mod claude_reset_client;
mod claude_reset_read;
mod claude_resets;
mod claude_version;
pub mod codex;
mod codex_auth;
mod codex_backend;
mod codex_failure;
mod codex_guard;
mod codex_host;
mod codex_presence;
mod codex_reset_client;
mod codex_resets;
mod codex_windows;
pub mod copilot;
mod credential_fingerprint;
pub mod cursor;
mod deepseek;
pub mod gemini;
mod grok;
mod grok_auth;
mod grok_billing;
mod grok_cli;
mod inactive_accounts;
mod kimi;
mod kimi_config;
mod kimi_reply;
mod live_claude;
#[cfg(test)]
mod live_claude_tests;
mod minimax;
mod minimax_cookie;
mod minimax_reply;
mod mistral_vibe;
mod mistral_vibe_credentials;
mod muse;
mod muse_reply;
pub mod opencode_go;
mod opencode_go_console;
mod opencode_go_console_reply;
mod opencode_go_keys;
mod reset_ledger;
mod reset_outcome;
mod retry_after;
mod status_bar_items;
mod usage_account_gauge;
mod usage_account_key;
#[cfg(test)]
mod usage_account_key_tests;
mod usage_account_list;
#[cfg(test)]
mod usage_agent_lists_tests;
mod usage_agents;
mod usage_app_server_lines;
mod usage_balance;
mod usage_bar_marks;
mod usage_bar_slide;
mod usage_blocked;
mod usage_cache;
#[cfg(test)]
mod usage_cache_tests;
mod usage_chip_values;
mod usage_chips;
mod usage_cli;
mod usage_countdown;
mod usage_detail;
mod usage_empty_state;
mod usage_failure_words;
mod usage_fit;
mod usage_fitted_row;
mod usage_format_template;
mod usage_formats;
#[cfg(test)]
mod usage_hidden_before_tests;
mod usage_http;
mod usage_keychain;
mod usage_keyring;
mod usage_machine;
mod usage_options_menu;
mod usage_order;
mod usage_outside_text;
#[cfg(test)]
mod usage_outside_text_tests;
mod usage_overflow_chip;
pub mod usage_panel;
mod usage_parts;
mod usage_reading;
mod usage_readings;
mod usage_readings_store;
mod usage_reset_button;
mod usage_reset_job;
mod usage_reset_prompt;
mod usage_resets;
mod usage_resets_out;
mod usage_result_policy;
mod usage_roster;
mod usage_roster_metrics;
mod usage_roster_view;
mod usage_roster_windows;
mod usage_row_contents;
mod usage_row_refresh;
mod usage_schedule;
mod usage_secret_changes;
mod usage_secret_entries;
mod usage_secret_note;
mod usage_secret_slots;
mod usage_secrets;
mod usage_session_bus;
mod usage_settings;
mod usage_sign_in;
mod usage_source_card;
mod usage_status_copy;
mod usage_store;
#[cfg(test)]
mod usage_test_cli;
#[cfg(test)]
mod usage_test_keychain;
#[cfg(test)]
mod usage_test_server;
mod usage_window_ages;
mod zcode;
mod zcode_app_files;
mod zcode_cipher;
mod zcode_credentials;
mod zcode_team;

use i18n::mark;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use gpui::{
    Anchor, App, Context, Entity, Hsla, IntoElement, Render, Subscription, Task, Window, div,
};
use project::AgentId;

pub use crate::account_switch::AccountWithRoom;
pub use crate::api_spend::ApiSpend;
pub use crate::inactive_accounts::AccountsWatch;
pub use crate::live_claude::MAX_STATUS_LINE_BYTES;
pub use crate::status_bar_items::{any_usage_shown, set_all_usage_shown};
pub use crate::usage_account_gauge::{AccountUsage, account_summary};
use crate::usage_agents::LocalAgent;
pub use crate::usage_agents::{DEEPSEEK_AGENT_ID, MINIMAX_AGENT_ID, ZCODE_AGENT_ID};
pub use crate::usage_balance::{Balance, Money, Prepaid, PrepaidEntry, UnreadBalance};
pub use crate::usage_cli::find_program;
pub use crate::usage_formats::{
    SpendAmount, format_api_spend, format_balance, format_money, format_token_count, plan_label,
};
pub use crate::usage_reading::{Credits, Failure, FailureKind, Reading};
pub use crate::usage_readings::ReadingPoint;
pub use crate::usage_reset_button::reset_control;
pub use crate::usage_resets::{ResetCredits, Resets};
pub use crate::usage_secrets::SecretState;
pub use crate::usage_settings::{AgentUsageSettings, MiniMaxOptions};
pub use crate::usage_sign_in::SignIn;
pub use crate::usage_source_card::{
    SourceStanding, UsageSource, refresh_usage_source, usage_source, usage_source_block,
    usage_variable_is_set,
};
pub use crate::usage_status_copy::{StatusCopy, StatusTone, status_copy};
use crate::usage_store::AgentUsageStore;
#[cfg(any(test, feature = "test-support"))]
pub use crate::usage_store::inactive::plant_account_usage;
pub use crate::usage_store::inactive::{
    account_usage, list_accounts_again, observe_account_usage, on_account_usage,
    read_inactive_accounts, refresh_account_usage,
};
#[cfg(any(test, feature = "test-support"))]
pub use crate::usage_store::install_unread_store;
pub use crate::usage_store::recording::{ReadingSeries, account_removed, readings};
#[cfg(any(test, feature = "test-support"))]
pub use crate::usage_store::resetting::plant_reset_offer;
pub use crate::usage_store::resetting::{ResetButton, reset_button, use_reset};
pub use crate::usage_store::saved_keys::{
    SavedSecret, delete_usage_secret, save_usage_secret, saved_usage_secret, usage_secret_changes,
};
pub use crate::usage_store::{
    account_changed, account_with_room, claude_sign_in, claude_status_line,
};
use settings::AgentUsageDisplay;
use ui::prelude::*;
use ui::{ContextMenu, IconPosition, PopoverMenuHandle, right_click_menu};
use util::ResultExt as _;
use workspace::{ItemHandle, StatusBarSettings, StatusItemView, item::Settings as _};

use crate::usage_bar_slide::BarSlides;
use crate::usage_chips::{Chip, ChipOptions, ChipWidth, chips};
use crate::usage_countdown::next_change;
use crate::usage_empty_state::{
    SetupFiles, SetupFound, SetupOffer, nothing_set_up, render_empty_state,
};
use crate::usage_fitted_row::FittedRow;
use crate::usage_panel::UsagePanel;
use crate::usage_row_contents::{Forms, RowContents};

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

impl UsageWindow {
    /// Nothing is left of it, by the number as it was given: as Orca, which
    /// shows a rounded one.
    pub(crate) fn is_spent(&self) -> bool {
        self.percent >= 100 && !self.short_of_full
    }

    /// How much of it is used, to compare with another reading of it.
    pub(crate) fn used(&self) -> (u8, bool) {
        (self.percent, !self.short_of_full)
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
    /// `percent` says 100 for a share that only rounds to it, so there is still
    /// some left.
    pub short_of_full: bool,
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
/// The sources fail in different vocabularies — an HTTP status on one side, a
/// missing binary on the other — so each maps its own errors onto a
/// [`Failure`] and says whether the numbers may stay. How long they stay and
/// what is said are decided in one place each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Fresh windows.
    Windows(Reading),
    /// Something went wrong, but the numbers already on screen are still the best
    /// available answer — a network blink, a timeout. Emptying the bar for these
    /// would make it flicker for no gain.
    Keep(Failure),
    /// The numbers must go: the user is not entitled to them, or they describe a
    /// state that no longer exists. A stale figure here would be a wrong one.
    Clear(Failure),
    /// The agent is not set up here -- not installed, never signed in, or on a
    /// plan with no quota -- so it gets no item and no panel row at all.
    ///
    /// Distinct from `Clear` because a reason would be noise: most installs
    /// have none of Copilot, Antigravity and OpenCode Go signed in, and a row
    /// per absent agent would bury the ones that are.
    Absent,
}

#[cfg(test)]
impl Outcome {
    /// Whether the failure is settled: nothing is to be had.
    pub(crate) fn is_unavailable(&self) -> bool {
        matches!(self, Self::Keep(failure) | Self::Clear(failure) if failure.unavailable)
    }

    /// The kind of a failure that leaves the numbers, for a test.
    pub(crate) fn kept(&self) -> Option<FailureKind> {
        match self {
            Self::Keep(failure) => Some(failure.kind),
            _ => None,
        }
    }

    /// The kind of a failure that takes the numbers away, for a test.
    pub(crate) fn cleared(&self) -> Option<FailureKind> {
        match self {
            Self::Clear(failure) => Some(failure.kind),
            _ => None,
        }
    }
}

/// What is said of a machine that has no Claude sign-in at all, which keeps
/// Claude off the bar.
pub(crate) const NO_CLAUDE_SIGN_IN: &str = mark("no Claude Code sign-in was found");

/// What a source says when the remote host a project lives on could not be
/// asked, or is one this app cannot run anything on.
pub(crate) const UNAVAILABLE_FOR_CONNECTION: &str = mark("usage unavailable for this connection");

impl Outcome {
    /// Claude's answer from the machine named `host`, `None` for this one.
    pub(crate) fn from_claude(
        result: Result<Reading, claude::Unavailable>,
        host: Option<&str>,
    ) -> Self {
        use FailureKind as Kind;
        use claude::Unavailable as Claude;

        const API_KEY_BILLING: &str = mark("No subscription plan — API key billing");

        let (keeps, failure) = match result {
            Ok(reading) => return Outcome::Windows(reading),
            Err(Claude::Request(failure)) => (true, failure),
            // Being asked too often says nothing about whether the numbers
            // already on screen are still true.
            Err(Claude::RateLimited { retry_after }) => (
                true,
                Failure::new(
                    Kind::RateLimited,
                    mark("Claude usage is rate limited right now."),
                )
                .retry_after(retry_after, Utc::now()),
            ),
            Err(Claude::Unauthorized(_)) => (
                true,
                Failure::new(
                    Kind::StaleToken,
                    mark("Claude usage updates the next time Claude runs."),
                ),
            ),
            Err(Claude::SignInEnded(_)) => (
                false,
                Failure::new(
                    Kind::MissingCredentials,
                    mark("Sign in again to use this account."),
                ),
            ),
            Err(Claude::MissingScope) => (
                true,
                Failure::new(
                    Kind::MissingScope,
                    mark("OAuth token is missing the required user:profile scope."),
                ),
            ),
            Err(Claude::RuntimeOverride) => (
                false,
                Failure::new(Kind::UsageUnavailable, API_KEY_BILLING).billed_by_api_key(),
            ),
            Err(Claude::NoCredentials) => (
                false,
                Failure::new(Kind::MissingCredentials, NO_CLAUDE_SIGN_IN),
            ),
            Err(Claude::UnsupportedPlan) => (
                false,
                Failure::new(
                    Kind::NoSubscription,
                    mark("this plan reports no quota windows"),
                ),
            ),
            // A connection that drops for a moment says nothing about the
            // numbers it last gave.
            Err(Claude::HostUnavailable) => (
                true,
                Failure::new(Kind::Network, UNAVAILABLE_FOR_CONNECTION),
            ),
            Err(Claude::CredentialsUnanswered) => (
                true,
                Failure::new(
                    Kind::KeychainUnavailable,
                    mark("sign-in not read; refresh to retry"),
                ),
            ),
            Err(Claude::CredentialsUnreadable) => (
                true,
                Failure::new(Kind::KeychainUnavailable, mark("the sign-in is unreadable")),
            ),
        };
        let failure = failure.on_host(host);
        if keeps {
            Outcome::Keep(failure)
        } else {
            Outcome::Clear(failure)
        }
    }

    /// Codex's answer from the machine named `host`, `None` for this one.
    pub(crate) fn from_codex(
        result: Result<Reading, codex::Unavailable>,
        host: Option<&str>,
    ) -> Self {
        let failure = match result {
            Ok(reading) => return Outcome::Windows(reading),
            Err(unavailable) => unavailable.failure().on_host(host),
        };
        // A missing CLI or sign-in, and a login with no usage to read, will not
        // fix themselves between reads; everything else may.
        match failure.kind {
            FailureKind::CliUnavailable
            | FailureKind::MissingCredentials
            | FailureKind::StaleToken
            | FailureKind::UsageUnavailable => Outcome::Clear(failure),
            _ => Outcome::Keep(failure),
        }
    }
}

impl<Answer: Into<Reading>> From<Result<Answer, claude::Unavailable>> for Outcome {
    fn from(result: Result<Answer, claude::Unavailable>) -> Self {
        Self::from_claude(result.map(Into::into), None)
    }
}

impl From<Result<Vec<UsageWindow>, codex::Unavailable>> for Outcome {
    fn from(result: Result<Vec<UsageWindow>, codex::Unavailable>) -> Self {
        Self::from_codex(result.map(Into::into), None)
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
    pub(crate) plan: Option<SharedString>,
    /// What the last good read said beside its windows.
    pub(crate) balance: Option<Balance>,
    /// Today's estimate, for a sign-in that bills an API key.
    pub(crate) api_spend: Option<ApiSpend>,
    pub(crate) fetched_at: Option<DateTime<Utc>>,
    /// When a running session last brought numbers of its own, which keeps
    /// them past a read of the server that fails.
    pub(crate) reported_at: Option<DateTime<Utc>>,
    /// Why there is nothing, or why what is there is not fresh.
    pub(crate) failure: Option<Failure>,
    /// Nothing to show and nothing to say: see [`Outcome::Absent`].
    pub(crate) absent: bool,
    /// The resets the last good read said the account holds.
    pub(crate) resets: Option<Resets>,
    /// Whose the numbers are: see [`Reading::account`].
    pub(crate) account: Option<usage_reading::AccountKey>,
}

impl SourceState {
    pub(crate) fn new(agent: AgentId) -> Self {
        Self {
            agent,
            windows: Vec::new(),
            plan: None,
            balance: None,
            api_spend: None,
            fetched_at: None,
            reported_at: None,
            failure: None,
            absent: false,
            resets: None,
            account: None,
        }
    }

    /// A source for an agent that stays out of sight until it answers.
    pub(crate) fn new_absent(agent: AgentId) -> Self {
        Self {
            absent: true,
            ..Self::new(agent)
        }
    }

    /// Whether `failure` is Vibe's keyring not answering, which says neither
    /// that anybody is signed in nor that somebody else is.
    fn keyring_is_silent(&self, failure: &Failure) -> bool {
        self.agent.as_ref() == usage_agents::MISTRAL_VIBE_AGENT_ID
            && failure.kind == FailureKind::KeychainUnavailable
            && failure.account.is_none()
    }

    pub(crate) fn apply(&mut self, outcome: Outcome, now: DateTime<Utc>) {
        let outcome = match outcome {
            // Never read, so there may be no Vibe to speak of.
            Outcome::Keep(failure)
                if self.fetched_at.is_none() && self.keyring_is_silent(&failure) =>
            {
                Outcome::Absent
            }
            outcome => outcome,
        };
        self.absent = matches!(outcome, Outcome::Absent);
        match outcome {
            Outcome::Windows(reading) => {
                self.windows = usage_result_policy::current(reading.windows, now);
                self.plan = reading.plan;
                self.balance = reading.balance;
                self.api_spend = None;
                self.failure = None;
                self.fetched_at = Some(now);
                self.reported_at = None;
                self.resets = reading.resets;
                self.account = reading.account;
            }
            Outcome::Keep(failure) => {
                // Numbers known to be one account's say nothing under a
                // failure of another, or of one that cannot be told.
                let is_same = match (&self.account, &failure.account) {
                    (Some(held), Some(asked)) => held.is_same(asked),
                    (held, asked) => held.is_none() && asked.is_none(),
                };
                let is_silent = failure.sign_in_unread || self.keyring_is_silent(&failure);
                if !is_same && !is_silent {
                    self.forget_numbers();
                }
                self.keep_api_spend(&failure, now);
                self.windows = usage_result_policy::retain(
                    self.agent.as_ref(),
                    std::mem::take(&mut self.windows),
                    self.fetched_at.max(self.reported_at),
                    &failure,
                    now,
                );
                // A plan and money are shown only beside a window that is,
                // but for a prepaid balance, which is all there is to show.
                if self.windows.is_empty() {
                    self.plan = None;
                    self.resets = None;
                    if matches!(self.balance, Some(Balance::Prepaid(_))) {
                        self.expire_balance(&failure, now);
                    } else {
                        self.balance = None;
                    }
                }
                self.failure = Some(failure);
            }
            Outcome::Clear(failure) => {
                self.forget_numbers();
                self.plan = failure.plan.clone();
                self.keep_api_spend(&failure, now);
                self.failure = Some(failure);
            }
            Outcome::Absent => {
                self.forget_numbers();
                self.api_spend = None;
                self.failure = None;
            }
        }
    }

    fn forget_numbers(&mut self) {
        self.windows.clear();
        self.plan = None;
        self.balance = None;
        self.fetched_at = None;
        self.reported_at = None;
        self.resets = None;
        self.account = None;
    }

    /// Money is held as long as numbers read with it would be, and no longer.
    pub(crate) fn expire_balance(&mut self, failure: &Failure, now: DateTime<Utc>) {
        let read_at = self.fetched_at.max(self.reported_at);
        if !usage_result_policy::still_kept(self.agent.as_ref(), read_at, failure, now) {
            self.balance = None;
        }
    }

    fn keep_api_spend(&mut self, failure: &Failure, now: DateTime<Utc>) {
        let today = api_spend::day_of(now, &Local);
        self.api_spend = api_spend::kept(self.api_spend.take(), failure, today);
    }

    /// The words a reading with a failure or an unlimited allowance goes by.
    #[cfg(test)]
    pub(crate) fn status_label(&self) -> Option<SharedString> {
        match &self.failure {
            Some(failure) => Some(status_copy(self.agent.as_ref(), failure).label),
            None => (self.windows.is_empty() && self.balance == Some(Balance::Unlimited))
                .then(|| "Unlimited".into()),
        }
    }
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
    /// Redraws when the offer to set up is put away, in this window or another.
    _offer: Subscription,
    /// The panel's open/closed state, held here so an action can toggle it from
    /// outside the render.
    panel_handle: PopoverMenuHandle<UsagePanel>,
    /// What each usage bar last showed, to slide from.
    bar_slides: BarSlides,
    /// Redraws at the instant beside it, when the bar next reads differently
    /// without anything having been read.
    wake: Option<(DateTime<Utc>, Task<()>)>,
    /// The agents with an account saved in Zode.
    saved_accounts: Vec<AgentId>,
    /// The agents whose CLI had a sign-in file when last looked at.
    signed_in: Vec<AgentId>,
    /// The look under way. A later one replaces it, so that an older answer
    /// cannot land after a newer one.
    setup_read: Option<gpui::Task<()>>,
    /// Why the accounts file last failed to read, so that it is said once.
    saved_error: Option<String>,
    /// Where to look for what is set up; `None` where nothing is to be looked
    /// at, as in a test.
    setup_files: Option<SetupFiles>,
    /// The store's count when the files were last looked at for it.
    seen_account_changes: usize,
    #[cfg(test)]
    saved_failures_logged: usize,
    #[cfg(test)]
    frames_requested: usize,
    #[cfg(test)]
    draws: usize,
    #[cfg(test)]
    wakes_spawned: usize,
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
        SetupOffer::load(cx);
        let mut this = Self {
            _observe: cx.observe(&store, |this, _, cx| {
                cx.notify();
                // The store speaks up many times a read. It counts what may
                // have changed an account: one saved or chosen, a read ended.
                let changes = this.store.read(cx).account_changes();
                if this.seen_account_changes != changes {
                    this.seen_account_changes = changes;
                    this.load_saved_accounts(cx);
                }
            }),
            seen_account_changes: store.read(cx).account_changes(),
            store: store.clone(),
            _activation: None,
            _offer: cx.observe_global::<SetupOffer>(|_, cx| cx.notify()),
            panel_handle: PopoverMenuHandle::default(),
            bar_slides: BarSlides::default(),
            wake: None,
            saved_accounts: Vec::new(),
            signed_in: Vec::new(),
            setup_read: None,
            saved_error: None,
            // A test must not read the user's own files.
            setup_files: usage_parts::READS_THIS_MACHINE.then(SetupFiles::of_the_user),
            #[cfg(test)]
            saved_failures_logged: 0,
            #[cfg(test)]
            frames_requested: 0,
            #[cfg(test)]
            draws: 0,
            #[cfg(test)]
            wakes_spawned: 0,
        };

        // Polling follows the application's attention. Nothing about quota is
        // urgent enough to read at a machine nobody is sitting at -- and coming
        // back to a stale number would be worse than the request, which is why
        // regaining focus reads what is due rather than waiting for the timer.
        //
        // Every indicator in a window reports that one window's activation, so
        // the store is called once per indicator for one event, and the read the
        // first call starts is what the others find under way.
        this._activation = Some(cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            if active {
                // Draws again, and so waits for the next change.
                cx.notify();
                // An account may have been saved while the window was away.
                this.load_saved_accounts(cx);
            } else {
                this.wake = None;
            }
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
        this.load_saved_accounts(cx);
        this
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
        #[cfg(test)]
        {
            self.draws += 1;
        }
        let settings = StatusBarSettings::get_global(cx);
        // One read of the shared state per draw, rather than a borrow held while
        // the element tree is built.
        let store = self.store.read(cx);
        let sources = store.source_states();
        let now = Utc::now();
        let options = ChipOptions {
            display: settings.agent_usage_display,
            percent: settings.agent_usage_percent,
            template: &settings.agent_usage_format,
            says_why: store.says_why_nothing_is_shown(),
            fetching: store.is_fetching(),
            saved: &self.saved_accounts,
        };
        let full = chips(&sources, settings, &options, now, ChipWidth::Full);
        // Another machine's bar offers nothing to set up here.
        let offers_setup = full.is_empty()
            && !store.speaks_for_another_machine()
            && !cx
                .try_global::<SetupOffer>()
                .is_some_and(|offer| offer.dismissed)
            && nothing_set_up(
                &sources,
                settings,
                &options,
                &self.signed_in,
                now,
                store.has_read(),
                store.is_fetching(),
            );
        let spinning = store.is_fetching();
        let says_why = store.says_why_nothing_is_shown();
        let by_hand = store.is_refreshing_by_hand();
        let compact = settings.agent_usage_display == AgentUsageDisplay::Compact;
        let percent = settings.agent_usage_percent;

        self.wait_for_changes(&full, now, window, cx);
        // The menu is drawn even around nothing: an open one lives in the state
        // of the element with this id, so without it the choice that hides the
        // last chip would shut the menu.
        if full.is_empty() {
            return div()
                .child(
                    right_click_menu::<ContextMenu>("agent-usage-toggles")
                        .menu(|window, cx| Self::build_toggle_menu(window, cx))
                        .anchor(Anchor::BottomLeft)
                        .attach(Anchor::TopLeft)
                        .trigger(move |_open, _window, _cx| {
                            div().when(offers_setup, |this| this.child(render_empty_state()))
                        }),
                )
                .into_any_element();
        }

        let frame_at = cx.background_executor().now();
        let mut sliding = false;
        let bars = full
            .iter()
            .map(|chip| {
                chip.bar.map(|heading_to| {
                    let (shown, moving) =
                        self.bar_slides
                            .percent(&chip.agent, f32::from(heading_to), frame_at);
                    sliding |= moving;
                    shown
                })
            })
            .collect();
        // Asked only while a fill is on its way, so that nothing is drawn
        // again for bars that stand still.
        if sliding {
            window.request_animation_frame();
            #[cfg(test)]
            {
                self.frames_requested += 1;
            }
        }

        FittedRow::new(RowContents {
            full,
            narrower: std::cell::OnceCell::new(),
            forms: Forms {
                sources,
                saved: self.saved_accounts.clone(),
                says_why,
                fetching: spinning,
                now,
            },
            bars,
            compact,
            percent,
            spinning,
            by_hand,
            indicator: cx.weak_entity(),
            panel_handle: self.panel_handle.clone(),
        })
        .into_any_element()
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
    /// Draws again when time alone next changes the bar: a countdown's words,
    /// numbers turning stale, yesterday's spend going at midnight. Nothing
    /// waits while no window is active or nothing on the bar changes so.
    fn wait_for_changes(
        &mut self,
        chips: &[Chip],
        now: DateTime<Utc>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let resets: Vec<DateTime<Utc>> = chips
            .iter()
            .flat_map(|chip| chip.countdowns.iter().copied())
            .collect();
        let countdown = next_change(now, &resets)
            .and_then(|delay| chrono::TimeDelta::from_std(delay).ok())
            .map(|delay| now + delay);
        let once = chips
            .iter()
            .filter_map(|chip| chip.changes_at)
            .filter(|at| *at > now);
        let next = countdown
            .into_iter()
            .chain(once)
            .min()
            .filter(|_| window.is_window_active());
        let Some(at) = next else {
            self.wake = None;
            return;
        };
        // Every draw works the same instant out again.
        if self
            .wake
            .as_ref()
            .is_some_and(|(waited, _)| still_waits(*waited, at, now))
        {
            return;
        }
        #[cfg(test)]
        {
            self.wakes_spawned += 1;
        }
        let delay = (at - now).to_std().unwrap_or_default();
        let wake = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                this.wake = None;
                cx.notify();
            })
            .log_err();
        });
        self.wake = Some((at, wake));
    }

    /// Reads which agents have a saved account or a CLI sign-in, off the main
    /// thread. Both are this machine's, so another machine's bar has neither.
    fn load_saved_accounts(&mut self, cx: &mut Context<Self>) {
        let Some(files) = self
            .setup_files
            .clone()
            .filter(|_| !self.store.read(cx).speaks_for_another_machine())
        else {
            return;
        };
        let look = cx.background_spawn(async move { files.look() });
        self.setup_read = Some(cx.spawn(async move |this, cx| {
            let found = look.await;
            this.update(cx, |this, cx| this.take_up_setup(found, cx))
                .log_err();
        }));
    }

    fn take_up_setup(&mut self, found: SetupFound, cx: &mut Context<Self>) {
        let saved = match found.saved {
            Ok(saved) => {
                self.saved_error = None;
                saved
            }
            Err(error) => {
                // The bar looks again on every change of the store.
                let error = format!("{error:#}");
                if self.saved_error.as_ref() != Some(&error) {
                    log::error!("agent usage: the saved accounts were not read: {error}");
                    self.saved_error = Some(error);
                    #[cfg(test)]
                    {
                        self.saved_failures_logged += 1;
                    }
                }
                self.saved_accounts.clone()
            }
        };
        if self.saved_accounts != saved || self.signed_in != found.signed_in {
            self.saved_accounts = saved;
            self.signed_in = found.signed_in;
            cx.notify();
        }
    }

    /// The right-click menu: which agents' usage is shown.
    ///
    /// Built fresh on every open rather than kept around, so the ticks are read
    /// from the settings in force at that moment. A menu cached across opens would
    /// show yesterday's answer.
    ///
    /// It stays open until a press outside it, so that several agents can be
    /// shown or hidden in one go.
    ///
    /// `toggleable_entry` and no icon, deliberately: `ContextMenu` draws a toggled
    /// row as `Icon::new(icon.unwrap_or(IconName::Check))`, so an icon *replaces*
    /// the checkmark rather than joining it. Passing both shipped a menu where
    /// every row showed its own glyph twice and no row showed whether it was on.
    fn build_toggle_menu(window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
        workspace::build_settings_menu(window, cx, |mut menu, _window, cx| {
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

/// Whether the wake set for `waited` still serves for the change at `at`.
fn still_waits(waited: DateTime<Utc>, at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    // One already due has a timer that is late, as after the machine slept.
    waited > now && (waited - at).abs() < chrono::TimeDelta::seconds(1)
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
        other => LocalAgent::named(other).is_none_or(|agent| (agent.row().toggle.read)(settings)),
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
    if let Some(local) = LocalAgent::named(agent.as_ref()) {
        return local.row().icon;
    }
    match agent.as_ref() {
        project::CLAUDE_CODE_AGENT_ID => IconName::AiClaude,
        project::CODEX_AGENT_ID => IconName::AiOpenAi,
        project::DROID_AGENT_ID => IconName::AiDroid,
        project::PI_AGENT_ID => IconName::AiPi,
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

/// How full a window is, for the colour of its bar in a detail view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageTone {
    Healthy,
    Warning,
    Urgent,
}

/// Warning from 80 % used and urgent from 90 %, whichever way it is stated.
pub(crate) fn usage_tone(used: u8) -> UsageTone {
    match used {
        90.. => UsageTone::Urgent,
        80.. => UsageTone::Warning,
        _ => UsageTone::Healthy,
    }
}

/// What a usage bar draws: the track it sits on and the fill by how full it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct UsageBarColors {
    pub track: Hsla,
    pub fill: Hsla,
}

pub(crate) fn usage_bar_colors(tone: UsageTone, cx: &App) -> UsageBarColors {
    let status = cx.theme().status();
    UsageBarColors {
        track: cx.theme().colors().border,
        fill: match tone {
            UsageTone::Healthy => status.success,
            UsageTone::Warning => status.warning,
            UsageTone::Urgent => status.error,
        },
    }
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
pub(crate) mod tests {
    use super::*;
    use crate::usage_chips::ChipWidth;
    use crate::usage_parts::Part;
    use crate::usage_store::AgentUsageStore;
    use crate::{Balance, Reading};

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
            short_of_full: false,
        };
        let weekly = UsageWindow {
            percent: 10,
            resets_at: Some("2026-08-27T23:59:59.983816+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Weekly,
            short_of_full: false,
        };
        let scoped = UsageWindow {
            percent: 0,
            resets_at: None,
            label: Some("Fable".into()),
            kind: WindowKind::Weekly,
            short_of_full: false,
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
            short_of_full: false,
        };

        assert_eq!(
            render_window(&stale, now),
            "53% used",
            "a negative countdown is not rendered at all"
        );
    }

    #[test]
    fn the_tone_warns_from_80_and_is_urgent_from_90() {
        assert_eq!(usage_tone(0), UsageTone::Healthy);
        assert_eq!(usage_tone(79), UsageTone::Healthy);
        assert_eq!(usage_tone(80), UsageTone::Warning);
        assert_eq!(usage_tone(89), UsageTone::Warning);
        assert_eq!(usage_tone(90), UsageTone::Urgent);
        assert_eq!(usage_tone(100), UsageTone::Urgent);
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
            short_of_full: false,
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

    pub(crate) fn a_window() -> UsageWindow {
        UsageWindow {
            percent: 53,
            resets_at: None,
            label: None,
            kind: WindowKind::Session,
            short_of_full: false,
        }
    }

    fn nothing() -> Outcome {
        Outcome::Clear(crate::Failure::from("nothing here"))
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
                short_of_full: false,
            },
            UsageWindow {
                percent: 88,
                resets_at: Some("2026-08-27T23:59:59+00:00".parse().unwrap()),
                label: None,
                kind: WindowKind::Weekly,
                short_of_full: false,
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
            short_of_full: false,
        };
        let later = UsageWindow {
            percent: 40,
            resets_at: Some("2026-08-27T12:00:00+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Weekly,
            short_of_full: false,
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
            short_of_full: false,
        };
        let counting = UsageWindow {
            percent: 40,
            resets_at: Some(now + chrono::Duration::hours(1)),
            label: None,
            kind: WindowKind::Session,
            short_of_full: false,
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

    /// Each agent on the bar and what its chip reads, in Detailed.
    fn bar(sources: &[SourceState], settings: &StatusBarSettings) -> Vec<(String, String)> {
        let options = crate::usage_chips::tests::detailed();
        chips(sources, settings, &options, Utc::now(), ChipWidth::Full)
            .iter()
            .map(|chip| {
                (
                    chip.agent.as_ref().to_string(),
                    crate::usage_chips::tests::text(chip),
                )
            })
            .collect()
    }

    fn entry(agent: &str, text: &str) -> (String, String) {
        (agent.to_string(), text.to_string())
    }

    const CLAUDE: &str = project::CLAUDE_CODE_AGENT_ID;
    const CODEX: &str = project::CODEX_AGENT_ID;

    #[test]
    fn switching_one_agent_off_leaves_the_other_alone() {
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![a_window()].into()),
            Outcome::Windows(vec![a_window()].into()),
            Utc::now(),
        );

        let mut settings = all_agents_shown();
        settings.codex_usage_button = false;

        assert_eq!(
            bar(&store.source_states(), &settings),
            [entry(CLAUDE, "53% 5h")],
            "Codex is switched off; Claude is untouched"
        );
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
            Outcome::Windows(vec![a_window()].into()),
            Outcome::Windows(vec![a_window()].into()),
            Utc::now(),
        );

        let mut settings = all_agents_shown();
        settings.claude_usage_button = false;
        settings.codex_usage_button = false;

        assert!(
            bar(&store.source_states(), &settings).is_empty(),
            "no numbers, no icons, and no right-click target"
        );
    }

    /// The settings a fresh install has: both agents on, every window shown.
    ///
    /// Built rather than read from the global store, because `Settings::get_global`
    /// needs a settings store initialised in the test app and these are tests of
    /// the display rules, not of settings loading.
    pub(crate) fn all_agents_shown() -> StatusBarSettings {
        StatusBarSettings {
            show: true,
            show_active_file: false,
            active_language_button: true,
            cursor_position_button: true,
            line_endings_button: false,
            active_encoding_button: settings::EncodingDisplayOptions::NonUtf8,
            claude_usage_button: true,
            claude_usage_polling: true,
            codex_usage_button: true,
            copilot_usage_button: true,
            antigravity_usage_button: true,
            opencode_go_usage_button: true,
            gemini_usage_button: true,
            cursor_usage_button: true,
            minimax_usage_button: true,
            zcode_usage_button: true,
            deepseek_usage_button: true,
            grok_usage_button: true,
            kimi_usage_button: true,
            mistral_vibe_usage_button: true,
            muse_usage_button: true,
            cursor_usage_from_keychain: false,
            agent_usage_display: AgentUsageDisplay::Detailed,
            agent_usage_percent: settings::AgentUsagePercent::Used,
            agent_usage_format: String::new(),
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
            Outcome::Windows(vec![a_window()].into()),
            Outcome::Windows(vec![a_window()].into()),
            now,
        );

        // Codex gets `Keep`, not another `Windows` or a `Clear`: this isolates
        // the assertion to `apply`'s independence between sources rather than
        // to what a real second fetch would have returned.
        store.apply(
            AgentUsageStore::disabled_outcome(),
            Outcome::Keep(crate::Failure::from("still up to date")),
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
        store.apply(Outcome::Windows(vec![a_window()].into()), nothing(), now);
        assert_eq!(
            bar(&store.source_states(), &all_agents_shown())[0],
            entry(CLAUDE, "53% 5h"),
            "a good read shows numbers"
        );

        store.apply(
            Outcome::Keep(crate::Failure::from("the endpoint could not be reached")),
            nothing(),
            now,
        );
        assert_eq!(
            bar(&store.source_states(), &all_agents_shown())[0],
            entry(CLAUDE, "53% 5h"),
            "a transient failure must not empty the bar -- the panel carries the reason"
        );
        assert_eq!(
            store
                .source_at(0)
                .failure
                .as_ref()
                .map(|failure| failure.message.as_str()),
            Some("the endpoint could not be reached"),
            "and the failure is kept for the panel to speak of"
        );

        store.apply(
            Outcome::Clear(crate::Failure::from("no sign-in was found")),
            nothing(),
            now,
        );
        assert_eq!(
            bar(&store.source_states(), &all_agents_shown()),
            [entry(CLAUDE, "!"), entry(CODEX, "!")],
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
            Outcome::from(Err::<Vec<_>, claude::Unavailable>(
                claude::Unavailable::Request("blink".into())
            )),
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
                Outcome::Keep(_),
            ),
            "a reply this build cannot read says nothing against the numbers it last read"
        );
    }

    /// What a failed read says beside an agent's name has to fit a 340px panel
    /// row, and next to a countdown when there are stale numbers too. A
    /// truncated sentence tells the reader nothing, so the labels stay short
    /// however long the provider's own words are.
    #[test]
    fn fixed_reasons_fit_the_panel_row() {
        use FailureKind::*;
        const BUDGET: usize = 48;

        let long = "x".repeat(200);
        for agent in [
            project::CLAUDE_CODE_AGENT_ID,
            project::CODEX_AGENT_ID,
            project::COPILOT_AGENT_ID,
            project::ANTIGRAVITY_AGENT_ID,
            project::CURSOR_AGENT_ID,
            project::GEMINI_AGENT_ID,
            project::OPENCODE_AGENT_ID,
        ] {
            for kind in [
                Network,
                Server,
                RateLimited,
                StaleToken,
                MissingScope,
                MissingCredentials,
                KeychainUnavailable,
                UsageUnavailable,
                CliUnavailable,
                NoSubscription,
                DelegatedRefresh,
                Deferred,
                Parse,
                Unknown,
                NeedsPermission,
            ] {
                let label = status_copy(agent, &Failure::new(kind, long.clone())).label;
                assert!(
                    !label.is_empty() && label.chars().count() <= BUDGET,
                    "{agent} {kind:?}: {label:?} is {} characters",
                    label.chars().count()
                );
            }
        }
    }

    /// Being asked too often says nothing about whether the numbers already on
    /// screen are still true, so they stay.
    #[test]
    fn rate_limiting_keeps_the_numbers_it_already_had() {
        let now = Utc::now();
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(
                vec![UsageWindow {
                    percent: 42,
                    resets_at: None,
                    label: None,
                    kind: WindowKind::Session,
                    short_of_full: false,
                }]
                .into(),
            ),
            Outcome::Windows(Vec::new().into()),
            now,
        );

        store.apply(
            Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::RateLimited {
                retry_after: None,
            })),
            Outcome::Windows(Vec::new().into()),
            now,
        );
        assert_eq!(
            store.source_at(0).windows.len(),
            1,
            "the 42% must survive a 429"
        );
        assert_eq!(
            store
                .source_at(0)
                .status_label()
                .as_ref()
                .map(|label| label.as_str()),
            Some("Limited"),
            "and the panel must say why it is not fresh"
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
            Outcome::Windows(vec![a_window()].into()),
            Outcome::Clear(crate::Failure::from("the codex CLI is not installed")),
            Utc::now(),
        );

        assert_eq!(
            bar(&store.source_states(), &all_agents_shown()),
            [entry(CLAUDE, "53% 5h"), entry(CODEX, "!")],
            "Claude still reports, and Codex's failure is marked"
        );
        assert!(store.source_at(1).windows.is_empty());
        assert_eq!(
            store
                .source_at(1)
                .failure
                .as_ref()
                .map(|failure| failure.message.as_str()),
            Some("the codex CLI is not installed"),
            "the failure has to survive for the panel to explain the absence"
        );
        assert!(
            store.source_at(0).fetched_at.is_some(),
            "and Claude's read time is untouched by Codex failing"
        );
    }

    /// A successful read that reports no windows is the agent's mark alone, not
    /// an error.
    #[test]
    fn a_read_with_no_windows_is_the_mark_alone_without_complaining() {
        let mut store = AgentUsageStore::test_new();
        store.apply(
            Outcome::Windows(vec![a_window()].into()),
            nothing(),
            Utc::now(),
        );
        store.apply(Outcome::Windows(Vec::new().into()), nothing(), Utc::now());

        assert_eq!(
            bar(&store.source_states(), &all_agents_shown())[0],
            entry(CLAUDE, "")
        );
        assert!(
            store.source_at(0).failure.is_none(),
            "nothing went wrong, so nothing is reported as wrong"
        );
    }

    /// The indicator of `store`, drawn in a window nobody focused, so it
    /// starts no read.
    pub(crate) fn drawn(
        store: &Entity<AgentUsageStore>,
        cx: &mut gpui::TestAppContext,
    ) -> gpui::VisualTestContext {
        let store = store.clone();
        let (_indicator, cx) = cx
            .add_window_view(move |window, cx| AgentUsageIndicator::with_store(store, window, cx));
        cx.run_until_parked();
        cx.clone()
    }

    /// Writes the user's status bar settings, as the settings file would.
    pub(crate) fn set_status_bar(
        cx: &mut gpui::TestAppContext,
        change: impl FnOnce(&mut settings::StatusBarSettingsContent),
    ) {
        use gpui::UpdateGlobal as _;
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    change(content.status_bar.get_or_insert_default())
                });
            });
        });
    }

    pub(crate) fn init_detailed(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        set_status_bar(cx, |status_bar| {
            status_bar.agent_usage_display = Some(AgentUsageDisplay::Detailed);
        });
    }

    const CLAUDE_PLACEHOLDER: &str = "agent-usage-loading-claude-acp";
    const CODEX_PLACEHOLDER: &str = "agent-usage-loading-codex-acp";
    const CLAUDE_STALE: &str = "agent-usage-stale-claude-acp";
    const CODEX_STALE: &str = "agent-usage-stale-codex-acp";

    pub(crate) fn change(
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
        init_detailed(cx);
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
                    outcome: Outcome::Clear(crate::Failure::from("the codex CLI is not installed")),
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
                    outcome: Outcome::Windows(vec![a_window()].into()),
                    answer: None,
                    home: None,
                    sign_in: None,
                },
                Utc::now(),
            )
        });
        assert!(cx.debug_bounds(CLAUDE_PLACEHOLDER).is_none());
        assert!(cx.debug_bounds("agent-usage-bar-claude-acp").is_some());
    }

    pub(crate) fn percent_of(percent: u8) -> UsageWindow {
        UsageWindow {
            percent,
            ..a_window()
        }
    }

    pub(crate) fn answered(windows: Vec<UsageWindow>) -> Part {
        Part::Claude {
            outcome: Outcome::Windows(windows.into()),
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

    const CLAUDE_FILL: &str = "agent-usage-fill-claude-acp";
    const CODEX_FILL: &str = "agent-usage-fill-codex-acp";

    #[gpui::test]
    fn a_fill_slides_to_a_new_percentage_over_300_ms(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(25)]), Utc::now())
        });
        let old = fill_width(cx, CLAUDE_FILL);
        assert_eq!(old, px(12.), "the first showing is not a slide");

        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(75)]), Utc::now())
        });
        assert_eq!(fill_width(cx, CLAUDE_FILL), old, "it starts where it was");

        later(&store, 150, cx);
        let midway = fill_width(cx, CLAUDE_FILL);
        assert!(midway > old && midway < px(36.), "{midway:?}");

        later(&store, 150, cx);
        assert_eq!(fill_width(cx, CLAUDE_FILL), px(36.));
    }

    #[gpui::test]
    fn an_agent_appearing_before_another_does_not_move_its_fill(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(
                Part::Codex {
                    outcome: Outcome::Windows(vec![percent_of(75)].into()),
                    home: None,
                    sign_in: None,
                },
                Utc::now(),
            )
        });
        assert_eq!(fill_width(cx, CODEX_FILL), px(36.));

        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(25)]), Utc::now())
        });
        assert_eq!(fill_width(cx, CLAUDE_FILL), px(12.));
        assert_eq!(fill_width(cx, CODEX_FILL), px(36.));
    }

    /// A frame asked for while nothing moves is a status bar drawn for ever.
    #[gpui::test]
    fn frames_are_asked_for_only_while_a_fill_is_moving(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (indicator, cx) = cx.add_window_view({
            let store = store.clone();
            move |window, cx| AgentUsageIndicator::with_store(store, window, cx)
        });
        let frames = |cx: &mut gpui::VisualTestContext| {
            indicator.read_with(cx, |indicator, _| indicator.frames_requested)
        };
        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(10)]), Utc::now())
        });
        later(&store, 10, cx);
        assert_eq!(frames(cx), 0, "nothing has changed since it was shown");

        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(20)]), Utc::now())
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
        let fresh = || Outcome::Windows(vec![a_window()].into());
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);

        change(&store, cx, |store| {
            store.apply(fresh(), fresh(), Utc::now())
        });
        assert!(cx.debug_bounds(CLAUDE_STALE).is_none());

        change(&store, cx, |store| {
            store.apply(
                Outcome::Keep(crate::Failure::from("the request timed out")),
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
            Outcome::Windows(vec![a_window()].into()),
            Outcome::Windows(Vec::new().into()),
            Outcome::Keep(crate::Failure::from("blink")),
            Outcome::Clear(crate::Failure::from("gone")),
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
            Outcome::Clear(crate::Failure::from(
                "no Claude Code sign-in was found on this machine",
            )),
            Outcome::Clear(crate::Failure::from("the codex CLI is not installed")),
            Utc::now(),
        );

        let options = crate::usage_roster::RowOptions {
            display: AgentUsageDisplay::Detailed,
            percent: settings::AgentUsagePercent::Used,
            now: Utc::now(),
        };
        for source in &store.source_states() {
            // Through the panel's row model, which holds every word of a row and
            // of its tooltips.
            let row = crate::usage_roster::roster_row(source, &options);
            let shown = format!("{:?}", row.body);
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

        let bar_of = |store: &Entity<AgentUsageStore>,
                      settings: &StatusBarSettings,
                      cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| {
                let options = ChipOptions {
                    says_why: store.says_why_nothing_is_shown(),
                    fetching: store.is_fetching(),
                    ..crate::usage_chips::tests::detailed()
                };
                chips(
                    &store.source_states(),
                    settings,
                    &options,
                    Utc::now(),
                    ChipWidth::Full,
                )
                .iter()
                .map(crate::usage_chips::tests::text)
                .collect::<Vec<_>>()
            })
        };

        let shown = all_agents_shown();
        assert_eq!(bar_of(&remote, &shown, cx), ["--", "--"]);
        assert!(
            bar_of(&this_machine, &shown, cx).is_empty(),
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
            store.set_claude_trouble(claude::Unavailable::CredentialsUnanswered);
            store
        });
        assert_eq!(
            bar_of(&not_given, &shown, cx),
            ["!", "--"],
            "a sign-in that was not given can only be asked for again from the panel"
        );
        assert!(
            bar_of(&not_yet_read, &shown, cx).is_empty(),
            "before the first read there is no reason to give"
        );

        let claude_only = StatusBarSettings {
            codex_usage_button: false,
            ..all_agents_shown()
        };
        assert_eq!(bar_of(&remote, &claude_only, cx), ["--"]);
        let neither = StatusBarSettings {
            claude_usage_button: false,
            codex_usage_button: false,
            ..all_agents_shown()
        };
        assert!(
            bar_of(&remote, &neither, cx).is_empty(),
            "switched off means silent, wherever the account is"
        );

        remote.update(cx, |store, _| {
            store.apply(
                Outcome::Windows(vec![a_window()].into()),
                Outcome::Keep(crate::Failure::from("unchanged")),
                Utc::now(),
            );
        });
        assert_eq!(bar_of(&remote, &shown, cx), ["53% 5h", "!"]);
    }

    /// The status bar puts a gap between items, so an item that returns a flex
    /// box rather than a bare `div` shifts everything beside it while showing
    /// nothing.
    #[gpui::test]
    fn an_indicator_with_no_data_shows_nothing(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let cx = &mut drawn(&store, cx);
        assert!(cx.debug_bounds("agent-usage-trigger").is_none());
        assert!(cx.debug_bounds("agent-usage-refresh").is_none());
        assert!(
            cx.debug_bounds("agent-usage-empty").is_none(),
            "nothing has been asked yet, so nothing is known to be missing"
        );
    }

    #[gpui::test]
    fn the_bar_is_one_button_with_a_refresh_button_beside_it(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply(
                Outcome::Windows(vec![a_window()].into()),
                Outcome::Windows(vec![a_window()].into()),
                Utc::now(),
            )
        });
        let mut bounds = |selector| cx.debug_bounds(selector).expect(selector);
        let trigger = bounds("agent-usage-trigger");
        let refresh = bounds("agent-usage-refresh");
        let unit = bounds("agent-usage-unit");
        let claude = bounds("agent-usage-chip-claude-acp");
        let codex = bounds("agent-usage-chip-codex-acp");
        assert!(refresh.left() >= trigger.right(), "{refresh:?} {trigger:?}");
        assert!(unit.right() <= claude.left(), "the unit word comes first");
        assert!(claude.right() < codex.left(), "Claude leads a tie");
    }

    /// A balance is not a percentage, so no word names it.
    #[gpui::test]
    fn the_unit_word_is_left_out_beside_balances_alone(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply(
                Outcome::Windows(Reading {
                    balance: Some(Balance::Money(crate::Money {
                        minor: 420,
                        exponent: 2,
                        currency: "USD".into(),
                    })),
                    ..Reading::from(Vec::new())
                }),
                Outcome::Clear(crate::Failure::from("nothing here")),
                Utc::now(),
            )
        });
        assert!(cx.debug_bounds("agent-usage-balance-claude-acp").is_some());
        assert!(cx.debug_bounds("agent-usage-unit").is_none());
    }

    #[gpui::test]
    fn the_refresh_button_is_inert_only_while_an_asked_for_read_runs(
        cx: &mut gpui::TestAppContext,
    ) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        // A read the app made for itself.
        change(&store, cx, |store| store.mark_fetching());
        assert!(!store.read_with(cx, |store, _| store.is_refreshing_by_hand()));

        let refresh = cx
            .debug_bounds("agent-usage-refresh")
            .expect("the button is drawn");
        cx.simulate_click(refresh.center(), gpui::Modifiers::default());
        assert!(
            store.read_with(cx, |store, _| store.is_refreshing_by_hand()),
            "the press is answered by the read under way"
        );
    }

    #[gpui::test]
    fn a_countdown_is_waited_for_only_while_one_is_shown_in_an_active_window(
        cx: &mut gpui::TestAppContext,
    ) {
        init_detailed(cx);
        let counted = || UsageWindow {
            resets_at: Some(Utc::now() + chrono::TimeDelta::hours(3)),
            ..a_window()
        };
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (indicator, cx) = cx.add_window_view({
            let store = store.clone();
            move |window, cx| AgentUsageIndicator::with_store(store, window, cx)
        });
        let waits = |cx: &mut gpui::VisualTestContext| {
            indicator.read_with(cx, |indicator, _| indicator.wake.is_some())
        };
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        change(&store, cx, |store| {
            store.apply_part(answered(vec![counted()]), Utc::now())
        });
        assert!(waits(cx));

        cx.deactivate_window();
        cx.run_until_parked();
        assert!(!waits(cx), "nobody is looking");

        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(waits(cx));

        change(&store, cx, |store| {
            store.apply_part(answered(vec![a_window()]), Utc::now())
        });
        assert!(!waits(cx), "a window with no reset counts nothing down");
    }

    /// With every agent asked and none set up, the bar offers to set one up.
    #[gpui::test]
    fn a_bar_with_nothing_set_up_offers_to_set_it_up(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_new());
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.mark_fetching();
            store.apply(
                Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::NoCredentials)),
                Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
                Utc::now(),
            );
        });
        assert!(cx.debug_bounds("agent-usage-empty").is_some());
        assert!(cx.debug_bounds("agent-usage-refresh").is_none());

        cx.update(|_, cx| {
            use gpui::UpdateGlobal as _;
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let status_bar = content.status_bar.get_or_insert_default();
                    for item in crate::status_bar_items::TOGGLEABLE_ITEMS {
                        (item.write)(status_bar, false);
                    }
                });
            });
        });
        change(&store, cx, |_| {});
        assert!(cx.debug_bounds("agent-usage-empty").is_none());
    }

    fn two_reads(store: &mut AgentUsageStore, claude: Outcome) {
        store.apply(
            claude,
            Outcome::Windows(vec![a_window()].into()),
            Utc::now(),
        );
    }

    #[gpui::test]
    fn the_unit_word_follows_the_percent_setting(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            two_reads(store, Outcome::Windows(vec![a_window()].into()))
        });
        assert!(cx.debug_bounds("agent-usage-unit-used").is_some());
        assert!(cx.debug_bounds("agent-usage-unit-remaining").is_none());

        set_status_bar(cx, |status_bar| {
            status_bar.agent_usage_percent = Some(settings::AgentUsagePercent::Remaining);
        });
        change(&store, cx, |_| {});
        assert!(cx.debug_bounds("agent-usage-unit-remaining").is_some());
        assert!(cx.debug_bounds("agent-usage-unit-used").is_none());
    }

    #[gpui::test]
    fn a_second_press_on_refresh_does_nothing_while_the_first_is_answered(
        cx: &mut gpui::TestAppContext,
    ) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| store.mark_fetching());
        let notified = std::rc::Rc::new(std::cell::Cell::new(0));
        let _observe = cx.update(|_, cx| {
            let notified = notified.clone();
            cx.observe(&store, move |_, _| notified.set(notified.get() + 1))
        });
        let press = |cx: &mut gpui::VisualTestContext| {
            let refresh = cx
                .debug_bounds("agent-usage-refresh")
                .expect("the button is drawn");
            cx.simulate_click(refresh.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };
        press(cx);
        let after_the_first = notified.get();
        assert!(after_the_first > 0, "the first press reaches the store");
        press(cx);
        assert_eq!(notified.get(), after_the_first);
    }

    #[gpui::test]
    fn the_icon_turns_only_while_a_read_is_under_way(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| store.mark_fetching());
        assert!(cx.debug_bounds("agent-usage-spinning").is_some());

        change(&store, cx, |store| {
            two_reads(store, Outcome::Windows(vec![a_window()].into()))
        });
        assert!(cx.debug_bounds("agent-usage-refresh").is_some());
        assert!(cx.debug_bounds("agent-usage-spinning").is_none());
    }

    fn counted_in(hours: i64) -> UsageWindow {
        UsageWindow {
            resets_at: Some(Utc::now() + chrono::TimeDelta::hours(hours)),
            ..a_window()
        }
    }

    /// An indicator in an active window, where changes are waited for.
    fn watched<'a>(
        store: &Entity<AgentUsageStore>,
        cx: &'a mut gpui::TestAppContext,
    ) -> (Entity<AgentUsageIndicator>, &'a mut gpui::VisualTestContext) {
        let store = store.clone();
        let (indicator, cx) = cx
            .add_window_view(move |window, cx| AgentUsageIndicator::with_store(store, window, cx));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (indicator, cx)
    }

    #[gpui::test]
    fn the_bar_is_drawn_again_when_a_countdown_next_changes(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (indicator, cx) = watched(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(answered(vec![counted_in(3)]), Utc::now())
        });
        let draws = indicator.read_with(cx, |indicator, _| indicator.draws);
        cx.executor().advance_clock(Duration::from_secs(61));
        cx.run_until_parked();
        assert!(indicator.read_with(cx, |indicator, _| indicator.draws) > draws);
    }

    #[gpui::test]
    fn a_wake_is_kept_while_its_instant_is_unchanged(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (indicator, cx) = watched(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(answered(vec![counted_in(3)]), Utc::now())
        });
        for _ in 0..3 {
            change(&store, cx, |_| {});
        }
        assert_eq!(
            indicator.read_with(cx, |indicator, _| indicator.wakes_spawned),
            1
        );
    }

    /// Compact counts nothing down, and the stale mark still has to appear.
    #[gpui::test]
    fn the_stale_mark_of_a_calm_failure_is_waited_for(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let (indicator, cx) = watched(&store, cx);
        let waits = |cx: &mut gpui::VisualTestContext| {
            indicator.read_with(cx, |indicator, _| indicator.wake.is_some())
        };
        change(&store, cx, |store| {
            two_reads(store, Outcome::Windows(vec![a_window()].into()))
        });
        assert!(!waits(cx), "nothing on the bar changes by itself");
        change(&store, cx, |store| {
            let calm = crate::Failure::new(FailureKind::StaleToken, "waiting");
            two_reads(store, Outcome::Keep(calm))
        });
        assert!(waits(cx));
    }

    /// "Hide from status bar" puts the card away and switches nothing off.
    #[gpui::test]
    fn hiding_the_offer_keeps_every_agent_s_switch_and_lasts(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
        let none_set_up = || {
            let mut store = AgentUsageStore::test_new();
            store.mark_fetching();
            store.apply(
                Outcome::from(Err::<Vec<_>, _>(claude::Unavailable::NoCredentials)),
                Outcome::from(Err::<Vec<_>, _>(codex::Unavailable::NotInstalled)),
                Utc::now(),
            );
            store
        };
        let store = cx.new(|_| none_set_up());
        let cx = &mut drawn(&store, cx);
        let offer = cx.debug_bounds("agent-usage-empty").expect("the offer");
        cx.simulate_mouse_move(offer.center(), None, gpui::Modifiers::default());
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let hide = cx
            .debug_bounds("agent-usage-hide")
            .expect("the card is open");
        cx.simulate_click(hide.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        assert!(cx.debug_bounds("agent-usage-empty").is_none());
        cx.update(|_, cx| {
            let settings = StatusBarSettings::get_global(cx);
            for item in crate::status_bar_items::TOGGLEABLE_ITEMS {
                assert!((item.read)(settings), "{} stays on", item.label);
            }
        });

        // The next run of the app has only what was written down.
        cx.update(|_, cx| {
            cx.remove_global::<crate::usage_empty_state::SetupOffer>();
        });
        let store = cx.new(|_| none_set_up());
        let cx = &mut drawn(&store, cx);
        assert!(cx.debug_bounds("agent-usage-empty").is_none());

        // An agent set up afterwards shows.
        change(&store, cx, |store| {
            store.apply_part(answered(vec![a_window()]), Utc::now())
        });
        assert!(cx.debug_bounds("agent-usage-chip-claude-acp").is_some());
    }

    /// Copilot, Antigravity and OpenCode Go are on the bar only while they have
    /// numbers: signed out is no item at all, and switched off hides one that
    /// has some.
    #[gpui::test]
    fn a_signed_out_local_agent_has_no_item(cx: &mut gpui::TestAppContext) {
        use crate::usage_store::LocalAgent;

        let store = cx.new(|_| {
            let mut store = AgentUsageStore::test_new();
            store.apply(
                Outcome::Windows(vec![a_window()].into()),
                nothing(),
                Utc::now(),
            );
            store.apply_local(LocalAgent::Copilot, Outcome::Absent, Utc::now());
            store.apply_local(LocalAgent::Antigravity, Outcome::Absent, Utc::now());
            store.apply_local(
                LocalAgent::OpenCodeGo,
                Outcome::Windows(vec![a_window()].into()),
                Utc::now(),
            );
            store
        });

        let listed = |settings: &StatusBarSettings, cx: &mut gpui::TestAppContext| {
            store.read_with(cx, |store, _| {
                bar(&store.source_states(), settings)
                    .into_iter()
                    .filter(|(_, text)| text != "!")
                    .map(|(agent, _)| agent)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            listed(&all_agents_shown(), cx),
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
            listed(&go_off, cx),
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
                bar(&store.source_states(), &all_agents_shown()),
                [entry(CLAUDE, "!"), entry(CODEX, "!")],
                "an absent agent has no reason to give, and does not stop the others giving theirs"
            );
        });
    }

    pub(crate) fn init_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    #[gpui::test]
    fn a_detail_view_colours_its_fill_by_tone_on_a_hairline_track(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        cx.update(|cx| {
            let status = cx.theme().status().clone();
            let track = cx.theme().colors().border;
            for (tone, fill) in [
                (UsageTone::Healthy, status.success),
                (UsageTone::Warning, status.warning),
                (UsageTone::Urgent, status.error),
            ] {
                assert_eq!(
                    usage_bar_colors(tone, cx),
                    UsageBarColors { track, fill },
                    "{tone:?}"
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

    #[gpui::test]
    fn a_usage_bar_is_48_wide_and_6_high(cx: &mut gpui::TestAppContext) {
        init_detailed(cx);
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        let cx = &mut drawn(&store, cx);
        change(&store, cx, |store| {
            store.apply_part(answered(vec![percent_of(53)]), Utc::now())
        });
        let bar = cx
            .debug_bounds("agent-usage-bar-claude-acp")
            .expect("the usage bar is drawn");
        assert_eq!(bar.size.width, px(48.));
        assert_eq!(bar.size.height, px(6.));
    }
}

/// Stand-ins for the machine a project lives on, and a way to read what this
/// crate logs.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::sync::Mutex;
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

    struct CapturingLogger {
        lines: Mutex<Vec<String>>,
    }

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

    static LOGGER: OnceLock<CapturingLogger> = OnceLock::new();

    /// Every line logged in this test binary so far, at every level.
    ///
    /// Shared by the tests running beside the caller, so a caller asserts on
    /// what must never appear, plus a line only its own run could have written.
    pub(crate) fn captured_log() -> Vec<String> {
        install_log_capture();
        LOGGER
            .get()
            .and_then(|logger| logger.lines.lock().ok().map(|lines| lines.clone()))
            .unwrap_or_default()
    }

    pub(crate) fn install_log_capture() {
        let logger = LOGGER.get_or_init(|| CapturingLogger {
            lines: Mutex::new(Vec::new()),
        });
        if log::set_logger(logger).is_ok() {
            log::set_max_level(log::LevelFilter::Trace);
        }
    }
}

#[cfg(test)]
#[path = "usage_setup_read_tests.rs"]
mod setup_read_tests;
