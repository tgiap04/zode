//! Controlling this Zode from another device of the same account.
//!
//! The Zode that is controlled runs a [`RemoteHost`]: while the
//! `remote_control` setting is on and somebody is signed in it keeps one
//! connection to the relay, lets only devices that were paired in person talk
//! to it, and shows their agents and terminals -- and lets them type -- over an
//! end-to-end encrypted channel the relay cannot read. While the setting is off
//! it does none of this: no connection, and no tap on any terminal.
//!
//! The wire formats and the cryptography are in `remote_relay_protocol`; the
//! connection to the relay is in `remote_relay_client`. This crate is what
//! turns them into a feature: who may connect, what they are shown, and how the
//! person at this screen stays in charge.

mod agent_mirror;
mod file_browse;
mod file_upload;
mod file_upload_name;
mod file_upload_storage;
mod host_environment;
mod hosting;
mod ide_bridge;
mod ide_heartbeat;
mod indicator;
mod open_notice;
mod pairing_flow;
mod pairing_modal;
mod project_open;
mod project_place;
mod push_notifications;
mod qr_pairing_modal;
mod remote_control_settings;
mod remote_host;
mod session_history;
mod session_router;
mod terminal_console;
mod terminal_mirror;
mod terminal_owners;
mod trusted_devices_modal;
mod workspace_changes;
mod workspace_files;
mod workspace_git;
mod workspace_pull_request;
mod workspace_push;
mod workspace_service;
mod workspace_usage;
mod workspace_writes;

#[cfg(test)]
mod file_browse_tests;
#[cfg(test)]
mod file_upload_name_tests;
#[cfg(test)]
mod file_upload_tests;
#[cfg(test)]
mod project_place_naming_tests;
#[cfg(test)]
mod project_place_tests;
#[cfg(test)]
mod remote_control_tests;
#[cfg(test)]
mod session_history_tests;
#[cfg(test)]
mod workspace_service_tests;

use i18n::{Message, mark, tr_message};
use std::sync::Arc;

use futures::channel::mpsc::UnboundedReceiver;
use gpui::{App, AppContext as _, Context, Entity, Window, actions};
use remote_relay_client::{RelayTransport, WebSocketTransport};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};
use zode_account::Account;

pub use agent_mirror::{AgentMirror, AgentMirrorEvent};
pub use file_browse::FileBrowser;
pub use host_environment::HostEnvironment;
pub use indicator::RemoteControlIndicator;
pub use pairing_flow::PendingDecision;
pub use remote_control_settings::RemoteControlSettings;
pub use remote_host::{HostState, QrPairing, RemoteHost, RemoteHostEvent, SessionInfo};
use terminal_console::TerminalConsole;
pub use terminal_mirror::{TerminalMirror, TerminalMirrorEvent};

actions!(
    remote_control,
    [
        /// Turns remote control on: this Zode connects to the relay and can be
        /// paired with, and controlled by, other devices on your account.
        Enable,
        /// Disconnects every device that is controlling this Zode right now.
        DisconnectAll,
        /// Turns remote control off. Devices that are connected are
        /// disconnected, and nothing is listened for until it is turned on
        /// again.
        Disable,
        /// Shows the devices trusted to control this Zode, and lets you remove
        /// them.
        ManageDevices,
        /// Opens the question a device is waiting on: the six digits to
        /// compare before it may control this Zode.
        ReviewPairingRequest,
        /// Shows a QR code that the Zode app on your phone scans to pair and
        /// connect in one step, turning remote control on if it is off.
        PairPhoneWithQr,
    ]
);

/// Turns remote control on. The host follows the setting, so writing it is
/// nearly all there is to do: a host that was turned off by hand while the
/// setting never changed -- the write that was meant to turn it off failed --
/// has to be told it may start again.
pub(crate) fn enable_remote_control(cx: &mut App) {
    if let Some(host) = RemoteHost::global(cx) {
        host.update(cx, |host, cx| host.resume_after_manual_off(cx));
    }
    save_enabled(true, cx);
}

/// Turns remote control off: everything comes down at once, then the setting
/// is written so it stays off. The two are separate because the write is
/// asynchronous and can fail, and a device must not stay in control until it
/// succeeds; a failure is reported rather than left in a log.
pub(crate) fn disable_remote_control(cx: &mut App) {
    if let Some(host) = RemoteHost::global(cx) {
        host.update(cx, |host, cx| host.turn_off(cx));
    }
    save_enabled(false, cx);
}

fn save_enabled(enabled: bool, cx: &mut App) {
    let written = settings::update_settings_file_with_completion(
        <dyn fs::Fs>::global(cx),
        cx,
        move |content, _| {
            content.remote_control.get_or_insert_default().enabled = Some(enabled);
        },
    );
    cx.spawn(async move |cx| {
        let failure = match written.await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => Message::of(&error),
            Err(_cancelled) => mark("the settings update was dropped").into(),
        };
        let problem = if enabled {
            tr_message!(
                "Remote control could not be turned on in your settings: {failure}",
                failure
            )
        } else {
            tr_message!(
                "Remote control is off for now, but turning it off could not be saved \
                 to your settings: {failure}",
                failure
            )
        };
        if let Some(host) = cx.update(|cx| RemoteHost::global(cx)) {
            host.update(cx, |host, cx| host.report_problem(problem, cx));
        }
    })
    .detach();
}

/// Starts the feature, or leaves it unborn: nothing in here connects to
/// anything until the setting is on and an account is signed in.
pub fn init(cx: &mut App) {
    if RemoteHost::global(cx).is_some() {
        return;
    }
    if let Some((host, _)) = create_host_for_account(cx) {
        show_in_windows(&host, cx);
    }
}

/// Starts the feature for a Zode that is served from a terminal, in place of
/// [`init`]: it is on whatever the setting says, and what a window would show
/// or ask goes through `say` and `lines`, the lines typed at that terminal.
/// `lines` is `None` when nobody is at it, and ends when they leave.
pub fn init_from_terminal(
    lines: Option<UnboundedReceiver<String>>,
    say: impl Fn(&str) + 'static,
    cx: &mut App,
) {
    let Some((host, account)) = create_host_for_account(cx) else {
        return;
    };
    let console =
        cx.new(|cx| TerminalConsole::new(host.clone(), account, lines, Box::new(say), cx));
    terminal_console::keep(console, cx);
    host.update(cx, |host, cx| host.turn_on_for_this_run(cx));
}

fn create_host_for_account(cx: &mut App) -> Option<(Entity<RemoteHost>, Entity<Account>)> {
    let Some(account) = Account::global(cx) else {
        log::warn!("remote control needs the account, which is not set up");
        return None;
    };
    let agents = cx.new(AgentMirror::new);
    let terminals = cx.new(TerminalMirror::new);
    let files = cx.new(FileBrowser::new);
    let environment = HostEnvironment::from_account(&account, cx);
    let app_version = release_channel::AppVersion::global(cx).to_string();
    let host = create_host(
        account.clone(),
        environment,
        Arc::new(WebSocketTransport),
        agents,
        terminals,
        Some(files),
        app_version,
        cx,
    );
    Some((host, account))
}

/// What [`init`] does, with everything it reaches handed in.
#[cfg(test)]
fn install(
    account: Entity<Account>,
    environment: HostEnvironment,
    transport: Arc<dyn RelayTransport>,
    agents: Entity<AgentMirror>,
    terminals: Entity<TerminalMirror>,
    files: Option<Entity<FileBrowser>>,
    app_version: String,
    cx: &mut App,
) -> Entity<RemoteHost> {
    let host = create_host(
        account,
        environment,
        transport,
        agents,
        terminals,
        files,
        app_version,
        cx,
    );
    show_in_windows(&host, cx);
    host
}

/// Makes the host the app's: it is switched off when Zode quits.
fn create_host(
    account: Entity<Account>,
    environment: HostEnvironment,
    transport: Arc<dyn RelayTransport>,
    agents: Entity<AgentMirror>,
    terminals: Entity<TerminalMirror>,
    files: Option<Entity<FileBrowser>>,
    app_version: String,
    cx: &mut App,
) -> Entity<RemoteHost> {
    let host = cx.new(|cx| {
        RemoteHost::new(
            account,
            environment,
            transport,
            agents,
            terminals,
            files,
            app_version,
            cx,
        )
    });
    host.update(cx, |host, _| host.set_sessions_available(true));
    RemoteHost::set_global(host.clone(), cx);
    turn_off_when_zode_quits(host.clone(), cx);
    host
}

/// Gives every window the status bar item and the actions.
fn show_in_windows(host: &Entity<RemoteHost>, cx: &mut App) {
    route_pairing_notification_clicks(cx);

    cx.observe_new({
        let host = host.clone();
        move |workspace: &mut Workspace, window, cx| {
            let Some(window) = window else {
                return;
            };
            register_workspace(workspace, &host, window, cx);
        }
    })
    .detach();
}

/// A click on the notification that says a device wants to pair. The
/// question has to be put on screen by the click itself: bringing Zode forward
/// is not enough when the window that comes forward is minimized, or is not a
/// workspace window, and the device gives up after two minutes.
pub(crate) fn route_pairing_notification_clicks(cx: &mut App) {
    let async_cx = cx.to_async();
    cx.on_notification_activated(move |id| {
        if !indicator::is_pairing_notification(&id) {
            return;
        }
        async_cx.update(open_pairing_question_from_anywhere);
    });
}

/// Brings the most recently used workspace window forward and asks the
/// question there.
fn open_pairing_question_from_anywhere(cx: &mut App) {
    let Some(host) = RemoteHost::global(cx) else {
        return;
    };
    if host.read(cx).pending_pairing().is_none() {
        return;
    }
    let windows = cx
        .window_stack()
        .unwrap_or_else(|| cx.windows())
        .into_iter()
        .filter_map(|handle| handle.downcast::<MultiWorkspace>());
    let Some(window) = windows.into_iter().next() else {
        log::warn!("a pairing notification was clicked, but no window can show the question");
        return;
    };
    cx.activate(true);
    window
        .update(cx, |multi, window, cx| {
            window.activate_window();
            multi.workspace().update(cx, |workspace, cx| {
                indicator::open_pairing_question(host, workspace, window, cx);
            });
        })
        .log_err();
}

/// Quitting is turning remote control off. Quitting does not run the destructors
/// that would otherwise do it, and a project server left running outlives Zode
/// along with every terminal a device started in it.
fn turn_off_when_zode_quits(host: Entity<RemoteHost>, cx: &mut App) {
    cx.on_app_quit(move |cx| {
        host.update(cx, |host, cx| host.turn_off(cx));
        async {}
    })
    .detach();
}

fn register_workspace(
    workspace: &mut Workspace,
    host: &Entity<RemoteHost>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.register_action(|_, _: &DisconnectAll, _window, cx| {
        if let Some(host) = RemoteHost::global(cx) {
            host.update(cx, |host, cx| host.disconnect_all(cx));
        }
    });
    workspace.register_action(|_, _: &Enable, _window, cx| enable_remote_control(cx));
    workspace.register_action(|_, _: &Disable, _window, cx| disable_remote_control(cx));
    workspace.register_action(|workspace, _: &ReviewPairingRequest, window, cx| {
        if let Some(host) = RemoteHost::global(cx) {
            indicator::open_pairing_question(host, workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &PairPhoneWithQr, window, cx| {
        if let Some(host) = RemoteHost::global(cx) {
            qr_pairing_modal::open(host, workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ManageDevices, window, cx| {
        let Some(host) = RemoteHost::global(cx) else {
            return;
        };
        workspace.toggle_modal(window, cx, move |window, cx| {
            trusted_devices_modal::TrustedDevicesModal::new(host, window, cx)
        });
    });

    let weak_workspace = cx.weak_entity();
    let indicator =
        cx.new(|cx| RemoteControlIndicator::new(host.clone(), weak_workspace, window, cx));
    workspace.status_bar().update(cx, |status_bar, cx| {
        status_bar.add_right_item(indicator, window, cx);
    });
}
