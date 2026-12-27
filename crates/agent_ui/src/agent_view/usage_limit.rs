//! What a tab does when its agent stops at a usage limit: goes on under
//! another of the user's accounts that has room, or else once the limit has
//! reset.

use std::time::{Duration, Instant, SystemTime};

use agent_sessions::{AgentKind, SessionProvider as _};
use agent_toolkit::usage_limits::{self, UsageLimit};
use anyhow::ensure;
use chrono::{DateTime, Local, Utc};
use gpui::{AsyncApp, Context, SharedString, Task, WeakEntity};
use i18n::{error_text, mark, t, tr};
use project::{CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, agent_session_host::AgentSessionHost};
use terminal::UnsentInput;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;

use super::{AgentView, SessionIntent};
use crate::{account_launch, agents_settings::AgentsSettings};

const CONTINUE: &str = "Continue where you left off. Retry with the same models you were using, \
                        including for subagents.";
/// The CLIs give the reset to the minute, and servers are not that exact.
const AFTER_RESET: chrono::Duration = chrono::Duration::minutes(1);
/// Looked at by the clock on the wall, which goes on while the computer
/// sleeps.
const POLL: Duration = Duration::from_secs(30);
/// Work left for longer than this is not taken up again unasked.
const TOO_LATE: chrono::Duration = chrono::Duration::hours(24);
/// How long an account whose reset is not known counts as spent.
const UNKNOWN_RESET: chrono::Duration = chrono::Duration::hours(1);
/// For a menu to go once Escape was pressed.
const MENU_CLOSES: Duration = Duration::from_millis(1500);
/// Ticks of the activity watch between two looks at a Codex screen.
const TICKS_BETWEEN_LOOKS: u32 = 8;
/// How many lines two choices of a menu may be apart.
const MENU_SPAN: usize = 4;

/// The limit the agent stands at.
pub(super) struct StoppedAtLimit {
    resets_at: Option<DateTime<Utc>>,
    /// The one model the limit counts against, `None` for the account.
    model: Option<&'static str>,
    /// Whether it goes on by itself once the limit has reset.
    continues: bool,
    /// Whether the other accounts are being asked.
    looking: bool,
    /// Why it has not gone on yet although it should have.
    held_up: Option<SharedString>,
    _wait: Option<Task<()>>,
}

impl StoppedAtLimit {
    /// The limit as the CLI told it.
    fn stood_at(&self) -> UsageLimit {
        UsageLimit {
            resets_at: self.resets_at,
            model: self.model,
        }
    }
}

/// What outlives the limit now stood at.
#[derive(Default)]
pub(super) struct LimitMemory {
    /// Accounts this tab ran out of, by config home, and until when: it does
    /// not go back to one before.
    spent: Vec<(Option<std::path::PathBuf>, DateTime<Utc>)>,
    /// When a Codex screen was last found to show a limit. It goes on doing so,
    /// and is of interest again once something was sent since.
    handled_at: Option<Instant>,
    /// The notice it was, how many of its like were on the screen, and the
    /// reset read from it then: read again a day later, "3 PM" is another one.
    handled: Option<HandledNotice>,
    /// Whether this launch began with a prompt, rather than with a screen of
    /// before.
    began_with_prompt: bool,
    ticks: u32,
    /// What was at the prompt when the CLI's menu came up over it.
    under_menu: Option<UnsentInput>,
    /// Runs while it is not known yet whether the turn ended at a limit.
    lookup: Option<Task<()>>,
    /// When this launch's CLI came up.
    launched_at: Option<SystemTime>,
}

impl LimitMemory {
    /// The accounts not to go back to at `now`.
    fn refused(&mut self, now: DateTime<Utc>) -> Vec<Option<std::path::PathBuf>> {
        self.spent.retain(|(_, until)| *until > now);
        self.spent.iter().map(|(home, _)| home.clone()).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct HandledNotice {
    text: String,
    count: usize,
    limit: UsageLimit,
}

/// The limit a Codex screen shows, and whether it was dealt with before. A
/// notice stays up long after, and the same words can come up a second time.
fn read_notice(
    handled: &mut Option<HandledNotice>,
    screen: &str,
    found: Option<(String, UsageLimit)>,
) -> Option<(UsageLimit, bool)> {
    let count = screen
        .replace('\u{2019}', "'")
        .matches("You've hit your usage limit")
        .count();
    let Some((text, limit)) = found else {
        if count == 0 {
            *handled = None;
        }
        return None;
    };
    let before = handled
        .take()
        .filter(|before| before.text == text && before.count >= count);
    let seen = before.is_some();
    let limit = before.map_or(limit, |before| before.limit);
    *handled = Some(HandledNotice { text, count, limit });
    Some((limit, seen))
}

/// Whether a numbered menu is up, where Enter would choose something. One of
/// Claude's offers to buy more usage.
///
/// A prompt sent earlier is shown behind the same mark, so the marked line has
/// to have another choice near it.
pub(crate) fn is_menu(screen: &str) -> bool {
    fn is_choice(line: &str) -> bool {
        line.split_once('.').is_some_and(|(number, _)| {
            !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit())
        })
    }
    let lines: Vec<&str> = screen
        .lines()
        .map(|line| {
            line.trim_start_matches(|character: char| {
                character.is_whitespace() || matches!(character, '\u{2502}' | '|')
            })
        })
        .collect();
    lines.iter().enumerate().any(|(index, line)| {
        let marked = ['\u{276f}', '\u{203a}', '>']
            .iter()
            .filter_map(|cursor| line.strip_prefix(*cursor))
            .any(|rest| is_choice(rest.trim_start()));
        marked
            && lines
                .iter()
                .enumerate()
                .skip(index.saturating_sub(MENU_SPAN))
                .take(2 * MENU_SPAN + 1)
                .any(|(other, line)| other != index && is_choice(line))
    })
}

fn is_limit_menu(screen: &str) -> bool {
    is_menu(screen) && screen.to_lowercase().contains("limit to reset")
}

/// Whether to act on a limit read just now.
///
/// One found in a session that was only opened again may be long over, or have
/// been met under another account: it counts while its reset is ahead.
fn still_stands(limit: UsageLimit, reopened: bool, now: DateTime<Utc>) -> bool {
    match limit.resets_at {
        Some(resets_at) => resets_at > now,
        None => !reopened,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    New,
    /// Still on the screen after it was dealt with.
    Again,
    InReopened,
}

#[derive(Debug, PartialEq, Eq)]
enum Due {
    NotYet,
    Now,
    TooLate,
}

fn due(resets_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Due {
    match resets_at {
        Some(resets_at) if now >= resets_at + TOO_LATE => Due::TooLate,
        Some(resets_at) if now >= resets_at + AFTER_RESET => Due::Now,
        _ => Due::NotYet,
    }
}

/// The session of `folder` written at or after `since`, if there is just one.
fn only_session_since<'a>(
    sessions: &'a [agent_sessions::SessionSummary],
    folder: &std::path::Path,
    since: SystemTime,
) -> Option<&'a str> {
    let mut written = sessions.iter().filter(|session| {
        session.updated_at >= since && dunce::simplified(&session.cwd) == dunce::simplified(folder)
    });
    let session = written.next()?;
    written.next().is_none().then_some(&*session.id)
}

fn clock(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let (at, now) = (at.with_timezone(&Local), now.with_timezone(&Local));
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%a %d %b, %H:%M").to_string()
    }
}

impl LimitMemory {
    pub(super) fn begin_launch(&mut self, with_prompt: bool) {
        self.launched_at = Some(SystemTime::now());
        self.began_with_prompt = with_prompt;
        self.handled_at = None;
        self.handled = None;
        self.under_menu = None;
        self.ticks = 0;
    }
}

impl AgentView {
    /// How the agent stands at a limit, for the agent waiting on it.
    pub(crate) fn limit_status(&self) -> Option<String> {
        let limit = self.limit.as_ref()?;
        Some(match limit.resets_at {
            Some(at) if limit.continues => format!(
                "stopped at its usage limit; it goes on by itself at {}",
                clock(at, Utc::now())
            ),
            _ => "stopped at its usage limit until the user has it continue".to_string(),
        })
    }

    pub(super) fn waits_for_reset(&self) -> bool {
        self.limit
            .as_ref()
            .is_some_and(|limit| limit.continues || limit.looking)
    }

    /// Whether a menu is up that Enter would choose from.
    pub(crate) fn shows_menu(&self, cx: &App) -> bool {
        self.visible_text(cx).is_some_and(|screen| is_menu(&screen))
    }

    /// Whether the agent stands at a limit, or may.
    pub(super) fn may_be_at_limit(&self) -> bool {
        self.limit.is_some() || self.limit_memory.lookup.is_some()
    }

    /// A Claude turn ended, or a session was opened again: is it at a limit?
    pub(super) fn look_for_limit(&mut self, reopened: bool, cx: &mut Context<Self>) {
        let Some(host @ AgentSessionHost::Local(_)) = &self.session_host else {
            return;
        };
        let (CLAUDE_CODE_AGENT_ID, Some(id)) = (self.agent.as_ref(), self.session_id()) else {
            return;
        };
        let lookup = self
            .transcript
            .is_none()
            .then(|| host.find(AgentKind::Claude, id, cx));
        let id = id.to_string();
        let known = self.transcript.clone();
        let generation = self.launch_generation;
        self.limit_memory.lookup = Some(cx.spawn(async move |this, cx| {
            let transcript = match (known, lookup) {
                (Some(known), _) => Some(known),
                (None, Some(lookup)) => lookup
                    .await
                    .log_err()
                    .flatten()
                    .and_then(|session| session.log_path),
                (None, None) => None,
            };
            let found = match transcript {
                Some(transcript) => cx
                    .background_spawn(
                        async move { agent_sessions::claude_error_at_end(&transcript) },
                    )
                    .await
                    .log_err()
                    .flatten()
                    .and_then(|error| usage_limits::claude(&error.text, error.at, &Local)),
                None => None,
            };
            this.update(cx, |this, cx| {
                this.limit_memory.lookup = None;
                // The turn may be of a launch or session that is gone, or the
                // user may have sent something since.
                let current = this.launch_generation == generation
                    && this.session_id() == Some(id.as_str())
                    && this.turns.is_closed();
                match found {
                    Some(limit) if current => {
                        let found = if reopened {
                            Found::InReopened
                        } else {
                            Found::New
                        };
                        this.stop_at_limit(limit, found, cx)
                    }
                    _ => {}
                }
            })
            .ok();
        }));
    }

    /// Keeps a draft known that the menu a limit comes with is drawn over: the
    /// Enter that answers the menu does not send it. Called on every activity
    /// tick.
    pub(super) fn follow_limit_menu(&mut self, cx: &mut Context<Self>) {
        let menu = match (&self.limit, self.limit_memory.under_menu) {
            (None, None) => return,
            _ => self.shows_menu(cx),
        };
        match (menu, self.limit_memory.under_menu) {
            (true, None) => self.limit_memory.under_menu = self.unsent_input(cx),
            (false, Some(before)) => {
                self.limit_memory.under_menu = None;
                self.restore_unsent_input(Some(before), cx);
            }
            _ => {}
        }
    }

    pub(super) fn unsent_input(&self, cx: &App) -> Option<UnsentInput> {
        let terminal = self.terminal()?.read(cx).terminal().read(cx);
        Some(terminal.unsent_input())
    }

    pub(super) fn restore_unsent_input(
        &mut self,
        before: Option<UnsentInput>,
        cx: &mut Context<Self>,
    ) {
        if let (Some(before), Some(terminal)) = (before, self.terminal()) {
            let terminal = terminal.read(cx).terminal().clone();
            terminal.update(cx, |terminal, _| terminal.restore_unsent_input(before));
        }
    }

    /// Codex says so on its screen only. Called on every activity tick.
    pub(super) fn look_for_limit_on_screen(&mut self, cx: &mut Context<Self>) {
        if self.agent.as_ref() != CODEX_AGENT_ID || !self.project.read(cx).is_local() {
            return;
        }
        let sent_at = self.terminal().and_then(|terminal| {
            let terminal = terminal.read(cx).terminal().read(cx);
            terminal.last_enter_at()
        });
        // Without anything sent since, the screen shows what it did before: a
        // limit dealt with already, or one of an agent found again.
        let sent = match self.limit_memory.handled_at {
            Some(handled_at) => sent_at.is_some_and(|sent_at| sent_at > handled_at),
            None => self.limit_memory.began_with_prompt || sent_at.is_some(),
        };
        if self.responding {
            // It went on, unless this is the echo of the user typing.
            if sent && self.limit.take().is_some() {
                cx.notify();
            }
            return;
        }
        self.limit_memory.ticks += 1;
        if self.limit_memory.ticks < TICKS_BETWEEN_LOOKS || !sent {
            return;
        }
        self.look_at_screen_now(cx);
    }

    pub(super) fn look_for_limit_before_news(&mut self, cx: &mut Context<Self>) {
        // One tick short of a look.
        self.limit_memory.ticks = TICKS_BETWEEN_LOOKS;
        self.look_for_limit_on_screen(cx);
    }

    fn look_at_screen_now(&mut self, cx: &mut Context<Self>) {
        self.limit_memory.ticks = 0;
        let Some(screen) = self.visible_text(cx) else {
            return;
        };
        let found = usage_limits::codex_screen(&screen, Utc::now(), &Local);
        let Some((limit, seen)) = read_notice(&mut self.limit_memory.handled, &screen, found)
        else {
            return;
        };
        self.limit_memory.handled_at = Some(cx.background_executor().now());
        // One without a time cannot be told to be over.
        if seen && limit.resets_at.is_none() {
            return;
        }
        let found = if seen { Found::Again } else { Found::New };
        self.stop_at_limit(limit, found, cx);
    }

    fn stop_at_limit(&mut self, limit: UsageLimit, found: Found, cx: &mut Context<Self>) {
        let now = Utc::now();
        let reopened = found == Found::InReopened;
        if !still_stands(limit, reopened, now) {
            return;
        }
        let looks = found == Found::New
            && self.project.read(cx).is_local()
            && account_launch::provider(&self.agent).is_some();
        self.limit = Some(StoppedAtLimit {
            resets_at: limit.resets_at,
            model: limit.model,
            // A session may be opened only to be read.
            continues: !reopened
                && limit.resets_at.is_some()
                && AgentsSettings::current(cx).continue_after_limit,
            looking: looks,
            held_up: None,
            _wait: None,
        });
        self.wait_for_reset(cx);
        if looks {
            self.look_for_account(cx);
        }
        cx.notify();
    }

    fn wait_for_reset(&mut self, cx: &mut Context<Self>) {
        let wait = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let Ok(go_on) = this.update(cx, |this, cx| this.check_reset(cx)) else {
                    return;
                };
                if !go_on {
                    return;
                }
            }
        });
        if let Some(limit) = &mut self.limit {
            limit._wait = limit.continues.then_some(wait);
        }
    }

    /// Whether to look again.
    fn check_reset(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(limit) = self.limit.as_mut().filter(|limit| limit.continues) else {
            return false;
        };
        match due(limit.resets_at, Utc::now()) {
            Due::NotYet => true,
            Due::TooLate => {
                limit.continues = false;
                limit.held_up = Some(t("The limit reset more than a day ago.").into());
                cx.notify();
                false
            }
            Due::Now => {
                self.go_on(cx);
                true
            }
        }
    }

    /// Has the agent take its work up again in the same process. Says on the
    /// tab what is in the way, if anything is.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        // Not kept in the limit, which is dropped before the prompt is sent.
        cx.spawn(async move |this, cx| {
            let sent = Self::send_continue(&this, cx).await;
            this.update(cx, |this, cx| {
                if let (Err(error), Some(limit)) = (sent, &mut this.limit) {
                    limit.held_up = Some(error_text(&error).into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    async fn send_continue(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> anyhow::Result<()> {
        let menu = this.update(cx, |this, cx| -> anyhow::Result<bool> {
            this.ensure_no_draft(cx)?;
            let menu = this
                .visible_text(cx)
                .is_some_and(|screen| is_limit_menu(&screen));
            if menu && let Some(terminal) = this.terminal() {
                let terminal = terminal.read(cx).terminal().clone();
                terminal.update(cx, |terminal, _| terminal.send_escape());
            }
            Ok(menu)
        })??;
        if menu {
            cx.background_executor().timer(MENU_CLOSES).await;
        }
        let limit = this.update(cx, |this, cx| {
            ensure!(this.limit.is_some(), mark("It has gone on already"));
            ensure!(this.is_working(cx), mark("The agent is no longer running"));
            this.ensure_no_draft(cx)?;
            ensure!(
                !this.shows_menu(cx) && this.ready_for_prompt(cx),
                mark("The agent is asking something. Answer it first.")
            );
            // Before the prompt, so that two ways here do not send it twice.
            Ok(this.limit.take())
        })??;
        let sent = crate::first_prompt::submit_now(this, CONTINUE, cx).await;
        if sent.is_err() {
            this.update(cx, |this, _| {
                if this.limit.is_none() {
                    this.limit = limit;
                }
            })?;
        }
        sent
    }

    fn ensure_no_draft(&self, cx: &App) -> anyhow::Result<()> {
        ensure!(
            !self.has_unsent_input(cx),
            mark("Something is typed at the prompt. Send or clear it.")
        );
        Ok(())
    }

    /// Whether something the user typed may be at the prompt, not sent.
    pub(crate) fn has_unsent_input(&self, cx: &App) -> bool {
        self.terminal()
            .is_some_and(|terminal| terminal.read(cx).terminal().read(cx).has_unsent_input())
    }

    /// Asks whether another account has room, and moves there if so.
    fn look_for_account(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = account_launch::provider(&self.agent) else {
            return;
        };
        let Some(stood_at) = self.limit.as_ref().map(|limit| limit.stood_at()) else {
            return;
        };
        // The ones `may_move` refuses, so that none of them is put in use.
        let refused = self.limit_memory.refused(Utc::now());
        let asked = agent_usage::account_with_room(
            provider,
            self.account_home.clone(),
            refused,
            stood_at,
            cx,
        );
        let generation = self.launch_generation;
        cx.spawn(async move |this, cx| {
            let found = asked.await.log_err().flatten();
            let session = match found {
                Some(_) => Self::session_to_move(&this, cx).await,
                None => None,
            };
            let moves = this.update(cx, |this, cx| {
                let current = this.launch_generation == generation;
                // No longer looking: the user had it stay.
                let limit = this
                    .limit
                    .as_mut()
                    .filter(|limit| current && limit.looking)?;
                limit.looking = false;
                let resets_at = limit.resets_at;
                cx.notify();
                let (found, session) = (found?, session?);
                this.may_move(&found.home, cx).then(|| {
                    let until = resets_at.unwrap_or_else(|| Utc::now() + UNKNOWN_RESET);
                    let from = this.account_home.clone();
                    this.limit_memory.spent.push((from, until));
                    this.origin.intent = session;
                    this.origin.first_prompt = Some(CONTINUE.into());
                    // Another one may be chosen by the time it starts.
                    this.origin.account_home = Some(found.home);
                    this.window
                })
            });
            // Outside the update: a restart needs the window as well.
            if let Ok(Some(window)) = moves
                && let Some(window) = window
            {
                window
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.restart(window, cx))
                    })
                    .log_err();
            }
        })
        .detach();
    }

    fn may_move(&mut self, to: &Option<std::path::PathBuf>, cx: &App) -> bool {
        *to != self.account_home
            && !self.limit_memory.refused(Utc::now()).contains(to)
            && self.turns.is_closed()
            && !self.responding
            && !self.subagents.any_running()
            && !self.has_unsent_input(cx)
            && self.window.is_some()
    }

    /// The session to go on with under the other account. Claude's tab knows
    /// it. Codex does not say which it writes, and a tab opened on one may have
    /// begun another since, so it is the one session of this folder written
    /// since the tab started, when there is just one and no other tab could be
    /// its writer.
    async fn session_to_move(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Option<SessionIntent> {
        let (codex, tracked) = this
            .read_with(cx, |this, cx| {
                if this.agent.as_ref() != CODEX_AGENT_ID {
                    let intent = &this.origin.intent;
                    let tracked = matches!(intent, SessionIntent::Tracked(_));
                    return (None, tracked.then(|| intent.clone()));
                }
                let folder = this.working_directory(cx);
                let since = this.limit_memory.launched_at;
                let codex = folder
                    .zip(since)
                    .map(|(folder, since)| (folder, since, this.account_home.clone()));
                (codex, None)
            })
            .ok()?;
        let Some((folder, since, home)) = codex else {
            return tracked;
        };
        let agent = project::AgentId::new(CODEX_AGENT_ID);
        let others = cx.update(|cx| {
            crate::agent_tabs::running_tabs_in(&agent, &folder, cx)
                .into_iter()
                .filter(|tab| *tab != this.entity_id())
                .count()
        });
        if others != 0 {
            return None;
        }
        // Each account's home has a list of its own.
        let home = home.unwrap_or_else(agent_sessions::CodexProvider::default_root);
        let sessions = cx
            .background_spawn(async move { agent_sessions::CodexProvider::new(home).list() })
            .await
            .log_err()?;
        only_session_since(&sessions, &folder, since)
            .map(|id| SessionIntent::Tracked(id.to_string().into()))
    }

    fn set_continues(&mut self, continues: bool, cx: &mut Context<Self>) {
        if let Some(limit) = &mut self.limit {
            limit.continues = continues;
            if !continues {
                // Nor under another account.
                limit.looking = false;
            }
            limit.held_up = None;
        }
        self.wait_for_reset(cx);
        cx.notify();
    }

    pub(super) fn render_limit(
        &self,
        limit: &StoppedAtLimit,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let now = Utc::now();
        let text = match (&limit.held_up, limit.resets_at) {
            (Some(reason), _) => tr!("Usage limit: not continued yet. {reason}", reason),
            _ if limit.looking => {
                t("Usage limit reached. Looking for another account with room\u{2026}").to_string()
            }
            (None, Some(at)) if limit.continues => {
                tr!(
                    "Usage limit reached. Continues by itself at {time}.",
                    time = clock(at + AFTER_RESET, now)
                )
            }
            (None, Some(at)) => tr!(
                "Usage limit reached. Resets at {time}.",
                time = clock(at, now)
            ),
            (None, None) => t("Usage limit reached. When it resets is not known.").to_string(),
        };
        h_flex()
            .flex_none()
            .w_full()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().status().warning_background)
            .child(
                Icon::new(IconName::Clock)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(text).size(LabelSize::Small).truncate()),
            )
            .when(limit.resets_at.is_some(), |bar| {
                let continues = limit.continues;
                bar.child(
                    Button::new(
                        "continue-after-reset",
                        if continues {
                            t("Don't Continue")
                        } else {
                            t("Continue After Reset")
                        },
                    )
                    .label_size(LabelSize::Small)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_continues(!continues, cx)),
                    ),
                )
            })
            .child(
                Button::new("continue-now", t("Continue Now"))
                    .style(ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.go_on(cx))),
            )
            .child(
                IconButton::new("dismiss-limit", IconName::Close)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(t("Dismiss")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.limit = None;
                        cx.notify();
                    })),
            )
    }

    #[cfg(test)]
    pub(super) fn stop_at_limit_for_tests(
        &mut self,
        resets_at: Option<DateTime<Utc>>,
        cx: &mut Context<Self>,
    ) {
        self.limit = Some(StoppedAtLimit {
            resets_at,
            model: None,
            continues: true,
            looking: false,
            held_up: None,
            _wait: None,
        });
        self.wait_for_reset(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hours: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap() + chrono::Duration::hours(hours)
    }

    #[test]
    fn it_goes_on_shortly_after_the_reset_and_not_days_later() {
        assert_eq!(due(Some(at(5)), at(4)), Due::NotYet);
        assert_eq!(due(Some(at(5)), at(5)), Due::NotYet);
        assert_eq!(due(Some(at(5)), at(5) + AFTER_RESET), Due::Now);
        assert_eq!(due(Some(at(5)), at(28)), Due::Now);
        assert_eq!(due(Some(at(5)), at(29)), Due::TooLate);
        assert_eq!(due(None, at(1000)), Due::NotYet);
    }

    #[test]
    fn an_account_it_ran_out_of_is_refused_until_its_reset() {
        let home = Some(std::path::PathBuf::from("a"));
        let mut memory = LimitMemory {
            spent: vec![(home.clone(), at(5)), (None, at(1))],
            ..LimitMemory::default()
        };
        assert_eq!(memory.refused(at(0)), [home.clone(), None]);
        assert_eq!(memory.refused(at(1)), [home]);
        assert!(memory.refused(at(5)).is_empty());
    }

    #[test]
    fn a_limit_read_from_an_old_session_counts_only_while_it_lasts() {
        let limit = |resets_at| UsageLimit {
            resets_at,
            model: None,
        };
        assert!(still_stands(limit(Some(at(1))), true, at(0)));
        assert!(!still_stands(limit(Some(at(-1))), true, at(0)));
        assert!(!still_stands(limit(None), true, at(0)));
        assert!(still_stands(limit(None), false, at(0)));
    }

    #[test]
    fn a_notice_read_again_keeps_the_reset_it_had() {
        let screen = "\u{25a0} You\u{2019}ve hit your usage limit. Try again at 3 PM.";
        let limit = |hours| UsageLimit {
            resets_at: Some(at(hours)),
            model: None,
        };
        let found = |hours| Some(("notice".to_string(), limit(hours)));
        let mut handled = None;
        assert_eq!(
            read_notice(&mut handled, screen, found(5)),
            Some((limit(5), false))
        );
        // A day on, the same words name the next day's hour.
        assert_eq!(
            read_notice(&mut handled, screen, found(29)),
            Some((limit(5), true))
        );
        let twice = format!("{screen}\n{screen}");
        assert_eq!(
            read_notice(&mut handled, &twice, found(29)),
            Some((limit(29), false)),
            "it was hit once more"
        );
        assert_eq!(read_notice(&mut handled, "\u{203a} ", None), None);
        assert_eq!(handled, None);
    }

    #[test]
    fn a_menu_is_told_from_a_prompt() {
        let menu =
            "What do you want to do?\n\u{276f} 1. Stop and wait for limit to reset\n  2. Upgrade";
        assert!(is_menu(menu) && is_limit_menu(menu));
        let approval =
            "\u{2502} Do you want to proceed?\n\u{2502} \u{276f} 1. Yes\n\u{2502}   2. No";
        assert!(is_menu(approval) && !is_limit_menu(approval));
        assert!(is_menu(
            "  1. Wait\n     until it resets\n\u{203a} 2. Switch model"
        ));
        for prompt in [
            "\u{276f} ",
            "> Try \"fix it\"",
            "1. a list\n2. of two",
            "\u{203a} v1.2 is out\n1. a list",
            // Sent earlier.
            "\u{276f} 1. fix the login\n\n\u{25cf} Done.",
        ] {
            assert!(!is_menu(prompt), "{prompt}");
        }
    }

    #[test]
    fn a_codex_session_is_taken_only_when_no_other_could_be_it() {
        let time = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let session = |id: &str, folder: &str, at| agent_sessions::SessionSummary {
            id: id.into(),
            agent: AgentKind::Codex,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: folder.into(),
            branch: None,
            model: None,
            updated_at: time(at),
            log_path: None,
            log_bytes: 0,
        };
        let folder = std::path::Path::new("/a");
        let old = session("old", "/a", 5);
        let own = session("own", "/a", 20);
        let elsewhere = session("elsewhere", "/b", 20);
        let sessions = [old.clone(), own, elsewhere.clone()];
        assert_eq!(only_session_since(&sessions, folder, time(10)), Some("own"));
        assert_eq!(only_session_since(&sessions, folder, time(1)), None);
        assert_eq!(
            only_session_since(&[old, elsewhere], folder, time(10)),
            None
        );
    }
}
