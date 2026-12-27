//! What stands in for the windows when Zode is served from a terminal: the
//! sign-in, the pairing question, and the list of trusted devices, as lines
//! typed and read there.
//!
//! The person at that terminal is the person at the screen of an open Zode, so
//! pairing is as strict: nobody is trusted without an answer typed here, and
//! when nobody is here a device that asks is turned away at once.
//!
//! What is typed, and every code shown, stays out of the log.

use std::{collections::HashSet, path::Path, sync::Arc, time::Duration};

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui::{App, Context, Entity, Global, Subscription, Task, WeakEntity};
use project::{
    trusted_worktrees::{PathTrust, TrustedWorktrees, TrustedWorktreesEvent},
    worktree_store::WorktreeStore,
};
use remote_relay_client::{PinnedDevice, sanitize_display_text};
use workspace::MultiWorkspace;
use worktree::WorktreeId;
use zode_account::{Account, AccountStatus, AccountStatusChanged};

use crate::{
    indicator::idle_status,
    pairing_flow::PendingDecision,
    qr_pairing_modal::{QrMatrix, remaining_text},
    remote_host::{HostState, RemoteHost, RemoteHostEvent, TrustedDevices},
};

/// How long reading the saved sign-in may take before nobody is said to be
/// signed in.
const SIGNED_OUT_NOTICE_DELAY: Duration = Duration::from_secs(3);
/// How long the account service may take to answer with a code. It says nothing
/// when it cannot be reached.
const SIGN_IN_PATIENCE: Duration = Duration::from_secs(20);
/// The blank border a scanner needs, in modules. The QR standard asks for four.
const QUIET_ZONE: usize = 4;
const MAX_ADDRESS_CHARS: usize = 512;

const HELP: &str = "\
  pair          show a QR code for the Zode app on your phone
  devices       list the devices that may control this Zode
  forget <n>    stop trusting a device of that list
  disconnect    disconnect every device that is connected now
  unlock        allow pairing again after repeated mismatches
  trust [<n>]   list the folders in Restricted Mode, or trust one of them
  sign-in       sign in to your Zode account
  sign-out      sign out of it
  retry         start remote control again after it stopped
  help          show this list
Ctrl-C ends Zode.";

pub(crate) type Say = Box<dyn Fn(&str)>;

struct GlobalTerminalConsole {
    _console: Entity<TerminalConsole>,
}
impl Global for GlobalTerminalConsole {}

/// Keeps the console for as long as the app lives.
pub(crate) fn keep(console: Entity<TerminalConsole>, cx: &mut App) {
    cx.set_global(GlobalTerminalConsole { _console: console });
}

/// A folder no device may use until it is trusted here.
#[derive(Clone)]
struct RestrictedFolder {
    store: WeakEntity<WorktreeStore>,
    id: WorktreeId,
    location: Arc<Path>,
}

pub(crate) struct TerminalConsole {
    host: Entity<RemoteHost>,
    account: Entity<Account>,
    say: Say,
    /// Whether somebody is at the terminal to answer.
    attended: bool,
    /// The pairing session whose question is on the terminal.
    asked: Option<u32>,
    /// The last thing said about how remote control is doing, so that it is
    /// said once.
    last_news: String,
    /// While a QR code is on the terminal, what takes it down.
    code_expiry: Option<Task<()>>,
    /// The folders in Restricted Mode as they were last listed, which the
    /// numbers typed after that are about.
    listed_folders: Vec<RestrictedFolder>,
    /// The devices as last listed, for the same reason.
    listed_devices: Vec<PinnedDevice>,
    signed_out_notice: Option<Task<()>>,
    sign_in_patience: Option<Task<()>>,
    _reading: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl TerminalConsole {
    /// `lines` is what is typed at the terminal, `None` when nobody is at it.
    pub(crate) fn new(
        host: Entity<RemoteHost>,
        account: Entity<Account>,
        lines: Option<UnboundedReceiver<String>>,
        say: Say,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![
            cx.observe(&host, |this, _, cx| this.look_at_host(cx)),
            cx.subscribe(&host, |this, _, event, cx| this.on_host_event(event, cx)),
            cx.subscribe(&account, |this, _, _: &AccountStatusChanged, cx| {
                this.on_account_change(cx);
            }),
        ];
        if let Some(trusted) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(&trusted, |this, _, event, _| {
                if matches!(event, TrustedWorktreesEvent::Restricted(..)) {
                    this.tell(if this.attended {
                        "A folder is open in Restricted Mode, so devices cannot use it. \
                         Type `trust` to see it."
                    } else {
                        "A folder is open in Restricted Mode, so devices cannot use it. \
                         Start Zode with `--serve` in a terminal and type `trust` to change that."
                    });
                }
            }));
        }
        let attended = lines.is_some();
        let reading = cx.spawn(async move |this, cx| {
            let Some(mut lines) = lines else {
                return;
            };
            while let Some(line) = lines.next().await {
                if this.update(cx, |this, cx| this.on_line(&line, cx)).is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| this.on_terminal_gone(cx)).ok();
        });
        let mut this = Self {
            host,
            account,
            say,
            attended,
            asked: None,
            last_news: String::new(),
            code_expiry: None,
            listed_folders: Vec::new(),
            listed_devices: Vec::new(),
            signed_out_notice: None,
            sign_in_patience: None,
            _reading: reading,
            _subscriptions: subscriptions,
        };
        if attended {
            this.say("Zode is running without a window. Type `help` for what you can do here.");
        } else {
            this.say(
                "Zode is running without a window and with nobody at its terminal: devices that \
                 are paired already can connect, and new ones are turned away.",
            );
        }
        this.look_at_host(cx);
        this
    }

    fn say(&self, text: &str) {
        (self.say)(text);
    }

    /// Says how remote control is doing, unless that is what was said last.
    fn tell(&mut self, news: &str) {
        if self.last_news != news {
            self.last_news = news.to_string();
            self.say(news);
        }
    }

    fn look_at_host(&mut self, cx: &mut Context<Self>) {
        let state = self.host.read(cx).state().clone();
        if state == HostState::SignedOut {
            if self.signed_out_notice.is_none() {
                self.signed_out_notice = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(SIGNED_OUT_NOTICE_DELAY)
                        .await;
                    this.update(cx, |this, _| this.tell_signed_out()).ok();
                }));
            }
        } else {
            self.signed_out_notice = None;
            if let Some((news, _)) = idle_status(&state) {
                self.tell(&news);
            }
        }
        self.look_at_question(cx);
    }

    fn tell_signed_out(&mut self) {
        self.tell(if self.attended {
            "Nobody is signed in, so no device can connect. Type `sign-in`."
        } else {
            "Nobody is signed in, so no device can connect. Start Zode with `--serve` in a terminal once \
             to sign in."
        });
    }

    /// Puts the question of a device that asks to pair on the terminal, or
    /// turns the device away when nobody is there to answer.
    fn look_at_question(&mut self, cx: &mut Context<Self>) {
        let pending = self.host.read(cx).pending_pairing().cloned();
        let Some(pending) = pending else {
            if self.asked.take().is_some() {
                self.say("The question about pairing is closed.");
            }
            return;
        };
        if self.asked == Some(pending.session_id) {
            return;
        }
        if !self.attended {
            log::warn!("a device asked to pair and was turned away: nobody is at the terminal");
            self.say("A device asked to pair and was turned away: nobody is at the terminal.");
            self.host.update(cx, |host, cx| {
                host.dismiss_pairing_if_pending(pending.session_id, cx);
            });
            return;
        }
        self.asked = Some(pending.session_id);
        self.host.update(cx, |host, _| {
            host.claim_pairing_presentation(pending.session_id);
        });
        self.ask(&pending);
    }

    fn ask(&self, pending: &PendingDecision) {
        let name = &pending.peer_name;
        let replaces = pending.replaces.as_ref().map(|saved| {
            format!(
                "\nIt is already trusted as {saved}, with another key. Trusting it replaces that \
                 key: go on only if you set the device up again."
            )
        });
        let replaces = replaces.unwrap_or_default();
        self.say(&if pending.via_qr {
            format!(
                "\n{name} read the QR code and wants to control this Zode.{replaces}\n\
                 Trust it? Type `yes` or `no`."
            )
        } else {
            format!(
                "\n{name} wants to control this Zode: to see its agents and terminals, and to type \
                 in them.{replaces}\n\
                 It must show the same six digits as here:   {}\n\
                 If it does, type the six digits it shows. If not, type `no`.",
                spaced(&pending.code)
            )
        });
    }

    fn answer(&mut self, pending: PendingDecision, line: &str, cx: &mut Context<Self>) {
        let session_id = pending.session_id;
        let digits: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        let is_six_digits = digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_digit());
        let trust = if line.eq_ignore_ascii_case("no") {
            false
        } else if pending.via_qr && line.eq_ignore_ascii_case("yes") {
            true
        } else if !pending.via_qr && is_six_digits {
            digits == pending.code
        } else {
            self.say(if pending.via_qr {
                "Type `yes` or `no` first."
            } else {
                "Type the six digits the device shows, or `no`, first."
            });
            return;
        };
        self.asked = None;
        self.host
            .update(cx, |host, cx| host.decide_pairing(session_id, trust, cx));
        let is_trusted = self.host.read(cx).trusted_devices().iter().any(|device| {
            device.device_id == pending.peer_device_id
                && device.public_key == pending.peer_public_key
        });
        if !trust {
            self.say(&format!("{} was turned away.", pending.peer_name));
        } else if is_trusted && !pending.via_qr {
            // One that read the QR code is announced by the host.
            self.say(&format!("{} is paired and can connect.", pending.peer_name));
        }
    }

    fn on_line(&mut self, line: &str, cx: &mut Context<Self>) {
        let line = line.trim();
        // An answer is for the question that was read, not for one that has
        // taken its place since.
        let pending = self.host.read(cx).pending_pairing().cloned();
        if let Some(pending) = pending {
            if self.asked == Some(pending.session_id) {
                self.answer(pending, line, cx);
            } else {
                self.look_at_question(cx);
            }
            return;
        }
        if self.code_expiry.is_some() {
            self.take_code_down("The QR code is off.", cx);
        }

        let mut words = line.split_whitespace();
        let (command, argument) = (words.next(), words.next());
        match (command, argument) {
            (None, _) => {}
            (Some("pair"), None) => self.show_code(cx),
            (Some("devices"), None) => self.list_devices(cx),
            (Some("forget"), Some(number)) => self.forget(number, cx),
            (Some("disconnect"), None) => {
                self.host.update(cx, |host, cx| host.disconnect_all(cx));
                self.say("Every device is disconnected.");
            }
            (Some("unlock"), None) => {
                self.host.update(cx, |host, cx| host.unlock_pairing(cx));
                self.say("Devices can be paired.");
            }
            (Some("trust"), number) => self.trust_folder(number, cx),
            (Some("sign-in"), None) => self.sign_in(cx),
            (Some("sign-out"), None) => {
                self.account
                    .update(cx, |account, cx| account.sign_out(cx))
                    .detach();
                self.say("Signed out.");
            }
            (Some("retry"), None) => {
                self.last_news.clear();
                self.host.update(cx, |host, cx| {
                    host.turn_off(cx);
                    host.resume_after_manual_off(cx);
                });
            }
            (Some("help"), _) => self.say(HELP),
            // Not repeated: it may be a code typed too late.
            _ => self.say("That is not something Zode knows here. Type `help` for what is."),
        }
    }

    /// Nobody is at the terminal any more, so nothing may wait for an answer
    /// from it.
    fn on_terminal_gone(&mut self, cx: &mut Context<Self>) {
        self.attended = false;
        self.take_code_down("Nobody is at the terminal any more.", cx);
        self.account
            .update(cx, |account, cx| account.cancel_sign_in(cx));
        self.asked = None;
        self.look_at_question(cx);
    }

    fn on_host_event(&mut self, event: &RemoteHostEvent, cx: &mut Context<Self>) {
        match event {
            RemoteHostEvent::Changed => {}
            RemoteHostEvent::SessionStarted { device_name } => {
                self.say(&format!("{device_name} is connected."));
            }
            RemoteHostEvent::DevicePaired { device_name } => {
                self.take_code_down(&format!("{device_name} is paired and can connect."), cx);
            }
            RemoteHostEvent::Problem { message, .. } => {
                self.tell(message);
                if self.host.read(cx).pairing_locked_out() {
                    self.say("Here, type `unlock` to allow it again.");
                }
            }
        }
    }

    fn show_code(&mut self, cx: &mut Context<Self>) {
        if self.host.read(cx).pairing_locked_out() {
            self.say("Pairing is locked after repeated mismatches. Type `unlock` first.");
            return;
        }
        self.host.update(cx, |host, cx| host.show_qr_pairing(cx));
        let code = self.host.read(cx).qr_pairing(cx);
        let drawn = code
            .as_ref()
            .and_then(|code| QrMatrix::encode(&code.uri))
            .map(|matrix| draw(&matrix));
        let (Some(code), Some(drawn)) = (code, drawn) else {
            self.host.update(cx, |host, cx| host.stop_qr_pairing(cx));
            self.say(
                "There is no code to show yet: remote control has to be connected first, and you \
                 have to be signed in.",
            );
            return;
        };
        self.say(&format!(
            "\n{drawn}\nScan this with the Zode app on your phone. If the app asks for a code \
             instead, it must show {}.\nThe code works once, for {}. Press Enter to take it down. \
             If it looks broken, make the terminal wider and type `pair` again.",
            code.confirm_code,
            remaining_text(code.remaining),
        ));
        self.code_expiry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(code.remaining).await;
            this.update(cx, |this, cx| {
                this.take_code_down("The QR code ran out. Type `pair` for a new one.", cx);
            })
            .ok();
        }));
    }

    /// Makes the QR code on the terminal worthless, which is all that can be
    /// done about one that has been written there.
    fn take_code_down(&mut self, reason: &str, cx: &mut Context<Self>) {
        let was_shown = self.code_expiry.take().is_some();
        if was_shown {
            self.host.update(cx, |host, cx| host.stop_qr_pairing(cx));
        }
        self.say(reason);
    }

    fn list_devices(&mut self, cx: &mut Context<Self>) {
        self.host
            .update(cx, |host, cx| host.load_trusted_devices(cx));
        let mut listed_devices = Vec::new();
        let host = self.host.read(cx);
        let text = match host.trusted_devices_listing(cx) {
            TrustedDevices::SignedOut => "Nobody is signed in.".to_string(),
            TrustedDevices::Loading => {
                "The devices are still being read. Try again in a moment.".to_string()
            }
            TrustedDevices::Listed {
                devices,
                unreadable,
            } => {
                let connected: HashSet<String> = host
                    .sessions()
                    .into_iter()
                    .map(|session| session.device_id)
                    .collect();
                let mut lines: Vec<String> = devices
                    .iter()
                    .enumerate()
                    .map(|(index, device)| {
                        let state = if connected.contains(&device.device_id) {
                            "  (connected)"
                        } else {
                            ""
                        };
                        format!("  {}  {}{state}", index + 1, device.name)
                    })
                    .collect();
                if lines.is_empty() {
                    lines.push("No device is paired. Type `pair` to add one.".to_string());
                }
                if unreadable {
                    lines.push("Some saved devices could not be read.".to_string());
                }
                listed_devices = devices;
                lines.join("\n")
            }
        };
        self.listed_devices = listed_devices;
        self.say(&text);
    }

    fn forget(&mut self, number: &str, cx: &mut Context<Self>) {
        let Some(device) = pick(&self.listed_devices, number).cloned() else {
            self.say("There is no device with that number. Type `devices` for the list.");
            return;
        };
        self.host
            .update(cx, |host, cx| host.forget_device(&device.device_id, cx));
        let is_forgotten = !self
            .host
            .read(cx)
            .trusted_devices()
            .iter()
            .any(|left| left.device_id == device.device_id);
        if is_forgotten {
            self.say(&format!("{} is no longer trusted.", device.name));
        }
    }

    fn trust_folder(&mut self, number: Option<&str>, cx: &mut Context<Self>) {
        let Some(number) = number else {
            self.listed_folders = restricted_folders(cx);
            let folders = &self.listed_folders;
            if folders.is_empty() {
                self.say("Every open folder is trusted.");
                return;
            }
            let mut text = "In Restricted Mode, so devices cannot use them:".to_string();
            for (index, folder) in folders.iter().enumerate() {
                text.push_str(&format!("\n  {}  {}", index + 1, shown_path(folder)));
            }
            text.push_str(
                "\nTrust a folder only if you trust who wrote it: its settings can run commands \
                 on this machine. Type `trust` and its number.",
            );
            self.say(&text);
            return;
        };
        let Some(folder) = pick(&self.listed_folders, number).cloned() else {
            self.say("There is no folder with that number. Type `trust` for the list.");
            return;
        };
        let is_restricted = restricted_folders(cx)
            .iter()
            .any(|now| now.id == folder.id && now.store == folder.store);
        let (true, Some(store), Some(trusted)) = (
            is_restricted,
            folder.store.upgrade(),
            TrustedWorktrees::try_get_global(cx),
        ) else {
            self.say(&format!(
                "{} is not in Restricted Mode any more. Type `trust` for the list.",
                shown_path(&folder)
            ));
            return;
        };
        trusted.update(cx, |trusted, cx| {
            let paths = std::iter::once(PathTrust::Worktree(folder.id)).collect();
            trusted.trust(&store, paths, cx);
        });
        self.say(&format!("{} is trusted.", shown_path(&folder)));
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        if self.account.read(cx).status().is_signed_in() {
            self.say("You are signed in already. Type `sign-out` first to change that.");
            return;
        }
        self.say("Asking for a sign-in code\u{2026}");
        self.account.update(cx, |account, cx| account.sign_in(cx));
        self.sign_in_patience = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SIGN_IN_PATIENCE).await;
            this.update(cx, |this, _| {
                this.say(
                    "The account service has not answered. The log says why; type `sign-in` to \
                     try again.",
                );
            })
            .ok();
        }));
    }

    fn on_account_change(&mut self, cx: &mut Context<Self>) {
        let status = self.account.read(cx).status().clone();
        match status {
            AccountStatus::WaitingForApproval {
                user_code,
                verification_uri,
                verification_uri_complete,
            } => {
                self.sign_in_patience = None;
                if !self.attended {
                    return;
                }
                let shown = |text: &str| sanitize_display_text(text, MAX_ADDRESS_CHARS);
                self.say(&format!(
                    "\nOpen this address on any device with a browser, and sign in there:\n  {}\n\
                     Check that it shows this code:   {}\n\
                     Or open {} and type the code.",
                    shown(&verification_uri_complete),
                    shown(&user_code),
                    shown(&verification_uri),
                ));
            }
            AccountStatus::SignedIn(_) | AccountStatus::Offline(_) => {
                self.sign_in_patience = None;
            }
            AccountStatus::SignedOut => {
                if self.sign_in_patience.take().is_none() && self.attended {
                    self.say("Nobody is signed in now. Type `sign-in` to sign in.");
                }
            }
        }
    }
}

/// The item with `number` in a list counted from one.
fn pick<'a, T>(items: &'a [T], number: &str) -> Option<&'a T> {
    let index = number.parse::<usize>().ok()?.checked_sub(1)?;
    items.get(index)
}

/// "123 456", which is easier to compare.
fn spaced(code: &str) -> String {
    match (code.get(..3), code.get(3..)) {
        (Some(first), Some(rest)) => format!("{first} {rest}"),
        _ => code.to_string(),
    }
}

fn shown_path(folder: &RestrictedFolder) -> String {
    sanitize_display_text(&folder.location.to_string_lossy(), MAX_ADDRESS_CHARS)
}

fn restricted_folders(cx: &App) -> Vec<RestrictedFolder> {
    let Some(trusted) = TrustedWorktrees::try_get_global(cx) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut folders = Vec::new();
    for window in cx.windows() {
        let Some(window) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        let Ok(multi_workspace) = window.read(cx) else {
            continue;
        };
        for workspace in multi_workspace.workspaces() {
            let store = workspace.read(cx).project().read(cx).worktree_store();
            if !seen.insert(store.entity_id()) {
                continue;
            }
            for (id, location) in trusted.read(cx).restricted_worktrees(&store, cx) {
                folders.push(RestrictedFolder {
                    store: store.downgrade(),
                    id,
                    location,
                });
            }
        }
    }
    folders.sort_by(|a, b| (&a.location, a.id).cmp(&(&b.location, b.id)));
    folders
}

/// The code in half blocks, two rows of modules to a line, so that a module is
/// about square. Colours are given, since a scanner needs dark on light and a
/// terminal is usually the other way round.
fn draw(matrix: &QrMatrix) -> String {
    let side = matrix.width + 2 * QUIET_ZONE;
    let mut dark = vec![false; side * side];
    for &(column, row, length) in &matrix.dark_runs {
        let start = (row + QUIET_ZONE) * side + column + QUIET_ZONE;
        if let Some(run) = dark.get_mut(start..start + length) {
            run.fill(true);
        }
    }
    let is_dark = |row: usize, column: usize| dark.get(row * side + column) == Some(&true);
    let mut lines = Vec::with_capacity(side.div_ceil(2));
    for row in (0..side).step_by(2) {
        let mut line = String::from("\u{1b}[38;5;16;48;5;231m");
        for column in 0..side {
            line.push(match (is_dark(row, column), is_dark(row + 1, column)) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            });
        }
        line.push_str("\u{1b}[0m");
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the modules back out of what is drawn.
    fn modules(drawn: &str) -> Vec<Vec<bool>> {
        let mut rows = Vec::new();
        for line in drawn.lines() {
            let line = line
                .strip_prefix("\u{1b}[38;5;16;48;5;231m")
                .and_then(|line| line.strip_suffix("\u{1b}[0m"))
                .expect("every line sets its colours and puts them back");
            rows.push(
                line.chars()
                    .map(|c| "\u{2588}\u{2580}".contains(c))
                    .collect(),
            );
            rows.push(
                line.chars()
                    .map(|c| "\u{2588}\u{2584}".contains(c))
                    .collect(),
            );
        }
        rows
    }

    #[test]
    fn the_drawn_code_is_the_code_inside_a_blank_border() {
        let matrix = QrMatrix::encode("zode://pair?v=1&h=device&k=key&s=secret&e=1").expect("fits");
        let rows = modules(&draw(&matrix));
        let side = matrix.width + 8;
        // An odd number of rows leaves half a line over.
        assert_eq!(rows.len(), side.next_multiple_of(2));
        assert!(rows.iter().all(|row| row.len() == side));

        let mut expected = vec![vec![false; side]; rows.len()];
        for &(column, row, length) in &matrix.dark_runs {
            for offset in 0..length {
                expected[row + 4][column + 4 + offset] = true;
            }
        }
        assert_eq!(rows, expected);
    }

    #[test]
    fn numbers_are_counted_from_one() {
        let items = ["a", "b"];
        assert_eq!(pick(&items, "1"), Some(&"a"));
        assert_eq!(pick(&items, "2"), Some(&"b"));
        for wrong in ["0", "3", "-1", "x", ""] {
            assert_eq!(pick(&items, wrong), None, "{wrong}");
        }
    }
}
