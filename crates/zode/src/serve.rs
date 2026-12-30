//! `zode --serve`: Zode on a machine nobody sits at, controlled from paired
//! devices.
//!
//! It is the app itself on a platform whose windows are only in memory, so a
//! project, an agent or a terminal is what it is in an open Zode. What differs
//! is here: who answers a question, where the sign-in is kept, and how it ends.
//!
//! Nothing said here may carry a sign-in code, a pairing code or a token into
//! the log. They are written to the terminal alone, and only when somebody is
//! at it.

mod credentials;

use anyhow::{Context as _, Result};
use fs::Fs;
use futures::{FutureExt as _, StreamExt as _, channel::mpsc};
use gpui::{App, AppContext as _, AsyncApp, Global, Task, WindowHandle};
use session::AppSession;
use std::{
    fs::{File, TryLockError},
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use util::ResultExt as _;
use workspace::{
    AppState, InIdeBrowser, MultiWorkspace, SerializedWorkspaceLocation, Workspace, WorkspaceDb,
    restore_multiworkspace,
};

pub(crate) use credentials::use_saved_file;

use crate::zode::{OpenRequest, OpenRequestKind, RawOpenRequest};

/// How long saving what is open may hold up the end.
const SAVE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a notice nobody can see is kept, at most.
const NOTICE_LIFETIME: Duration = Duration::from_secs(30);
const LOCK_FILE: &str = "serve.lock";

/// A Zode that serves, from the moment it is known to be the only one.
pub(crate) struct Serving {
    /// What is typed at the terminal; `None` when nobody is at it.
    lines: Option<mpsc::UnboundedReceiver<String>>,
    lock: File,
}

/// Holds the data folder for as long as the app lives.
struct DataFolderLock {
    _file: File,
}
impl Global for DataFolderLock {}

/// Writes a line to the terminal, or to whatever took its place.
fn say(line: &str) {
    let mut output = std::io::stdout().lock();
    if let Err(error) = writeln!(output, "{line}").and_then(|()| output.flush()) {
        log::debug!("nothing could be written to the terminal: {error}");
    }
}

/// Says why `--serve` cannot go on, and ends the process.
pub(crate) fn refuse(error: &anyhow::Error) -> ! {
    log::error!("--serve did not start: {error:#}");
    zlog::flush();
    eprintln!("Zode did not start: {error:#}.");
    std::process::exit(1)
}

impl Serving {
    /// Takes the data folder, or says why it cannot be had.
    pub(crate) fn begin(data_folder: &Path) -> Result<Self> {
        anyhow::ensure!(
            cfg!(unix),
            "`--serve` runs on Linux and macOS, not on this system"
        );
        Ok(Self {
            lock: lock_data_folder(data_folder)?,
            lines: is_attended().then(read_lines).transpose()?,
        })
    }

    pub(crate) fn choose_credentials(&mut self, cx: &mut App) -> Result<()> {
        credentials::choose(self.lines.as_mut(), cx)
    }

    /// Switches on what stands in for the person at the screen. Before any
    /// window opens.
    pub(crate) fn prepare(self, cx: &mut App) {
        cx.set_global(DataFolderLock { _file: self.lock });
        refuse_questions(cx);
        // A web page needs a real window under it, so agents get no browser.
        let browser = cx.try_global::<InIdeBrowser>().copied();
        cx.set_global(InIdeBrowser {
            available: false,
            ..browser.unwrap_or_default()
        });
        remote_control::init_from_terminal(self.lines, say, cx);
    }
}

/// Opens the projects of last time and `folders`, and serves until told to
/// stop.
pub(crate) fn run(
    folders: Vec<String>,
    mut requests: mpsc::UnboundedReceiver<RawOpenRequest>,
    app_state: Arc<AppState>,
    cx: &mut App,
) {
    match stop_requests(cx) {
        Ok(stops) => cx
            .spawn(async move |cx| end_when_told(stops, cx).await)
            .detach(),
        Err(error) => refuse(&error),
    }
    cx.on_app_quit(|_| async { zlog::flush() }).detach();

    cx.spawn(async move |cx| {
        open_projects(folders, &app_state, cx).await;
        collect_old_workspaces(&app_state, cx).await.log_err();
        while let Some(request) = requests.next().await {
            cx.update(|cx| open_for_command_line(request, app_state.clone(), cx));
        }
    })
    .detach();
}

/// Opens what the `zode` command of the same machine asks for, which reports to
/// that command if it fails. Other requests come from a desktop.
fn open_for_command_line(request: RawOpenRequest, app_state: Arc<AppState>, cx: &mut App) {
    let Some(request) = OpenRequest::parse(request, cx).log_err() else {
        return;
    };
    match request.kind {
        Some(OpenRequestKind::CliConnection(connection)) => cx
            .spawn(async move |cx| {
                crate::zode::handle_cli_connection(connection, app_state, cx).await
            })
            .detach(),
        _ => log::warn!("a request to open something was refused: only the command line may ask"),
    }
}

/// How long somebody else may hold the lock before it is taken for another
/// `zode --serve`: [`is_serving`] holds it too, for a moment.
const LOCK_PATIENCE: Duration = Duration::from_secs(1);
const LOCK_RETRY: Duration = Duration::from_millis(50);

/// Whether a `zode --serve` is running with `data_folder`.
pub(crate) fn is_serving(data_folder: &Path) -> bool {
    File::open(data_folder.join(LOCK_FILE))
        .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

fn lock_data_folder(data_folder: &Path) -> Result<File> {
    let path = data_folder.join(LOCK_FILE);
    let file = File::create(&path).with_context(|| format!("could not open {}", path.display()))?;
    let give_up = Instant::now() + LOCK_PATIENCE;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < give_up => {
                std::thread::sleep(LOCK_RETRY);
            }
            Err(TryLockError::WouldBlock) => return Err(already_running(data_folder)),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("could not lock {}", path.display()));
            }
        }
    }
}

pub(crate) fn already_running(data_folder: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "another Zode is already running with the data folder {}. Quit it first, or give this one \
         a folder of its own with `--user-data-dir`",
        data_folder.display()
    )
}

/// Whether a person is at the terminal and can be asked. Not in the background
/// of one: reading from it there would stop the whole process.
#[cfg(unix)]
fn is_attended() -> bool {
    use std::io::IsTerminal as _;

    // SAFETY: neither call takes a pointer or has any precondition.
    let in_foreground = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp() };
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && in_foreground
}

#[cfg(not(unix))]
fn is_attended() -> bool {
    false
}

/// Reading blocks and may never end, so it has a thread of its own. The channel
/// closes with the terminal.
fn read_lines() -> Result<mpsc::UnboundedReceiver<String>> {
    let (sender, lines) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("serve-input".into())
        .spawn(move || {
            for line in std::io::stdin().lines() {
                if !line.is_ok_and(|line| sender.unbounded_send(line).is_ok()) {
                    return;
                }
            }
        })?;
    Ok(lines)
}

/// Turns away what would wait for somebody at a window. The platform does the
/// same for its own dialogs.
fn refuse_questions(cx: &mut App) {
    cx.observe_new(|_: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let this = cx.entity();
        cx.subscribe_in(&this, window, |_, _, event, window, cx| {
            if matches!(event, workspace::Event::ModalOpened) {
                log::warn!("a question was refused: there is no screen to ask it on");
                cx.defer_in(window, |workspace, window, cx| {
                    workspace.hide_modal(window, cx);
                });
            }
        })
        .detach();
        // A notice can hold a question too, such as a language server's, and
        // goes unanswered for as long as it is kept.
        cx.spawn(async move |workspace, cx| {
            loop {
                cx.background_executor().timer(NOTICE_LIFETIME).await;
                let cleared =
                    workspace.update(cx, |workspace, cx| workspace.clear_all_notifications(cx));
                if cleared.is_err() {
                    return;
                }
            }
        })
        .detach();
    })
    .detach();
}

/// The folders among `arguments` that can be opened, and what to say of the
/// others.
fn folders_to_open(arguments: Vec<String>) -> (Vec<PathBuf>, Vec<String>) {
    let mut folders = Vec::new();
    let mut refused = Vec::new();
    for argument in arguments {
        match std::fs::canonicalize(&argument) {
            Ok(folder) if folder.is_dir() => folders.push(folder),
            Ok(_) => refused.push(format!("{argument} is not a folder, so it was not opened.")),
            Err(error) => refused.push(format!("{argument} was not opened: {error}.")),
        }
    }
    (folders, refused)
}

async fn open_projects(arguments: Vec<String>, app_state: &Arc<AppState>, cx: &mut AsyncApp) {
    let last_time = crate::restorable_workspace_locations(cx, app_state)
        .await
        .unwrap_or_default();
    let (here, elsewhere): (Vec<_>, Vec<_>) = last_time
        .into_iter()
        .partition(|workspace| matches!(workspace.location, SerializedWorkspaceLocation::Local));
    if !elsewhere.is_empty() {
        // Reaching another machine can need a password or a decision.
        say("Projects on other machines were not opened again. Only this machine's are served.");
    }
    let workspaces = cx.update(|cx| workspace::read_serialized_multi_workspaces(here, cx));
    for workspace in workspaces {
        if let Err(error) = restore_multiworkspace(workspace, app_state.clone(), cx).await {
            log::error!("a project of last time could not be opened: {error:#}");
            say("A project of last time could not be opened. The log says why.");
        }
    }

    let (folders, refused) = folders_to_open(arguments);
    for refusal in refused {
        log::warn!("{refusal}");
        say(&refusal);
    }
    for folder in folders {
        let opened = cx
            .update(|cx| {
                workspace::open_paths(
                    std::slice::from_ref(&folder),
                    app_state.clone(),
                    Default::default(),
                    cx,
                )
            })
            .await;
        if let Err(error) = opened {
            log::error!("{} could not be opened: {error:#}", folder.display());
            say(&format!(
                "{} could not be opened: {error:#}",
                folder.display()
            ));
        }
    }

    // A device opens a project in a window, as it does in the app.
    if cx.update(|cx| workspace_windows(cx).is_empty()) {
        let opened = cx
            .update(|cx| {
                workspace::open_new(Default::default(), app_state.clone(), cx, |_, _, _| {})
            })
            .await;
        opened.context("nothing could be opened").log_err();
    }
}

async fn collect_old_workspaces(app_state: &Arc<AppState>, cx: &mut AsyncApp) -> Result<()> {
    let (database, current, last) = cx.update(|cx| {
        let session: &AppSession = app_state.session.read(cx);
        (
            WorkspaceDb::global(cx),
            session.id().to_owned(),
            session.last_session_id().map(|id| id.to_owned()),
        )
    });
    let fs: &dyn Fs = app_state.fs.as_ref();
    database
        .garbage_collect_workspaces(fs, &current, last.as_deref())
        .await
}

fn workspace_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

/// Hears of every signal that asks the process to end.
#[cfg(unix)]
fn stop_requests(cx: &App) -> Result<mpsc::UnboundedReceiver<&'static str>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut signals = vec![
        ("Ctrl-C", SignalKind::interrupt()),
        ("SIGTERM", SignalKind::terminate()),
    ];
    // `nohup` has the process ignore it, which is to be left so.
    if !is_ignored(libc::SIGHUP) {
        signals.push(("the terminal closing", SignalKind::hangup()));
    }
    let (sender, stops) = mpsc::unbounded();
    let runtime = gpui_tokio::Tokio::handle(cx);
    let _runtime = runtime.enter();
    for (name, kind) in signals {
        let mut signal = signal(kind).with_context(|| format!("could not listen for {name}"))?;
        let sender = sender.clone();
        runtime.spawn(async move {
            while signal.recv().await.is_some() {
                if sender.unbounded_send(name).is_err() {
                    return;
                }
            }
        });
    }
    Ok(stops)
}

#[cfg(not(unix))]
fn stop_requests(_cx: &App) -> Result<mpsc::UnboundedReceiver<&'static str>> {
    anyhow::bail!("`--serve` runs on Linux and macOS, not on this system")
}

#[cfg(unix)]
fn is_ignored(signal: libc::c_int) -> bool {
    // SAFETY: `sigaction` is plain data for which zeroes are valid, and with no
    // new action given the call only fills in the present one.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut action) == 0
            && action.sa_sigaction == libc::SIG_IGN
    }
}

/// Ends as quitting the app does: agents and terminals that are to go on
/// without Zode do, and the others end with it. A second signal does not wait.
async fn end_when_told(mut stops: mpsc::UnboundedReceiver<&'static str>, cx: &mut AsyncApp) {
    let Some(reason) = stops.next().await else {
        return;
    };
    log::info!("ending: {reason}");
    say("Zode is ending. Press Ctrl-C again to end it at once.");
    let timeout = cx.background_executor().timer(SAVE_TIMEOUT).fuse();
    let saved = cx.update(save_what_is_open).fuse();
    futures::pin_mut!(timeout, saved);
    futures::select_biased! {
        _ = saved => {}
        _ = timeout => log::error!("what is open could not be saved in time"),
        _ = stops.next().fuse() => log::warn!("ended before what is open was saved"),
    }
    cx.update(|cx| cx.quit());
}

fn save_what_is_open(cx: &mut App) -> Task<()> {
    let mut saves = Vec::new();
    for window in workspace_windows(cx) {
        window
            .update(cx, |multi_workspace, window, cx| {
                for workspace in multi_workspace.workspaces() {
                    saves.push(workspace.update(cx, |workspace, cx| {
                        workspace.flush_serialization(window, cx)
                    }));
                }
                saves.append(&mut multi_workspace.take_pending_removal_tasks());
                saves.push(multi_workspace.flush_serialization());
            })
            .log_err();
    }
    cx.background_spawn(async move {
        futures::future::join_all(saves).await;
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui::{Context, IntoElement, Render, TestAppContext, Window};
    use gpui::{DismissEvent, EventEmitter, FocusHandle, Focusable};
    use std::{cell::Cell, rc::Rc};
    use workspace::{ModalView, Toast, notifications::NotificationId};

    #[test]
    fn a_second_one_on_the_same_data_folder_is_refused() {
        let folder = tempfile::tempdir().expect("a folder");
        let other = tempfile::tempdir().expect("a folder");
        assert!(!is_serving(folder.path()));

        let first = lock_data_folder(folder.path()).expect("nothing else runs");
        let error = lock_data_folder(folder.path()).expect_err("one is running");
        assert!(error.to_string().contains("already running"), "{error}");
        assert!(is_serving(folder.path()));
        lock_data_folder(other.path()).expect("another folder is another Zode");

        drop(first);
        assert!(!is_serving(folder.path()));
        lock_data_folder(folder.path()).expect("the first one ended");
    }

    #[test]
    fn a_look_at_whether_one_is_running_does_not_keep_one_from_starting() {
        let folder = tempfile::tempdir().expect("a folder");
        let probe = File::create(folder.path().join(LOCK_FILE)).expect("creates");
        probe.try_lock_shared().expect("nothing else runs");
        let looking = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(probe);
        });
        lock_data_folder(folder.path()).expect("the look is over in a moment");
        looking.join().expect("it ended");
    }

    #[test]
    fn only_folders_are_opened_and_the_rest_is_explained() {
        let folder = tempfile::tempdir().expect("a folder");
        let file = folder.path().join("notes.txt");
        std::fs::write(&file, "").expect("writes");
        let argument = |path: &Path| path.to_string_lossy().into_owned();
        let (folders, refused) = folders_to_open(vec![
            argument(&file),
            "ssh://elsewhere/project".to_string(),
            argument(folder.path()),
        ]);
        assert_eq!(
            folders,
            [folder.path().canonicalize().expect("it is there")]
        );
        assert_eq!(refused.len(), 2);
        assert!(refused[0].contains("is not a folder"), "{refused:?}");
        assert!(refused[1].contains("ssh://elsewhere"), "{refused:?}");
    }

    fn init(cx: &mut TestAppContext) -> Arc<AppState> {
        cx.update(|cx| {
            let app_state = AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            workspace::init(app_state.clone(), cx);
            app_state
        })
    }

    /// A question whose asker waits on it, as an SSH password's does.
    struct Question {
        focus: FocusHandle,
        gone: Rc<Cell<bool>>,
    }
    impl Drop for Question {
        fn drop(&mut self) {
            self.gone.set(true);
        }
    }
    impl EventEmitter<DismissEvent> for Question {}
    impl ModalView for Question {}
    impl Focusable for Question {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }
    impl Render for Question {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::Empty
        }
    }

    #[gpui::test]
    async fn a_question_nobody_can_answer_is_taken_down_and_so_is_a_notice(
        cx: &mut TestAppContext,
    ) {
        let app_state = init(cx);
        cx.update(refuse_questions);
        cx.update(|cx| {
            workspace::open_new(Default::default(), app_state.clone(), cx, |_, _, _| {})
        })
        .await
        .expect("a window opens");
        cx.run_until_parked();
        let window = cx.update(|cx| workspace_windows(cx)[0]);
        let gone = Rc::new(Cell::new(false));
        window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    let gone = gone.clone();
                    workspace.toggle_modal(window, cx, move |_, cx| Question {
                        focus: cx.focus_handle(),
                        gone,
                    });
                    workspace.show_toast(Toast::new(NotificationId::unique::<()>(), "Hm"), cx);
                    assert!(workspace.has_active_modal(window, cx));
                    assert!(!workspace.notification_ids().is_empty());
                })
            })
            .expect("the window is open");
        cx.run_until_parked();
        assert!(gone.get(), "whoever asked is told at once");
        cx.executor().advance_clock(NOTICE_LIFETIME);
        cx.run_until_parked();
        window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    assert!(!workspace.has_active_modal(window, cx));
                    assert!(workspace.notification_ids().is_empty());
                })
            })
            .expect("the window is open");
    }

    #[gpui::test]
    async fn the_first_signal_saves_and_ends(cx: &mut TestAppContext) {
        let app_state = init(cx);
        cx.update(|cx| {
            workspace::open_new(Default::default(), app_state.clone(), cx, |_, _, _| {})
        })
        .await
        .expect("a window opens");
        let (sender, stops) = mpsc::unbounded();
        let ended = Rc::new(Cell::new(false));
        cx.update(|cx| {
            cx.spawn({
                let ended = ended.clone();
                async move |cx| {
                    end_when_told(stops, cx).await;
                    ended.set(true);
                }
            })
            .detach();
        });
        cx.run_until_parked();
        assert!(!ended.get());
        sender.unbounded_send("SIGTERM").expect("it listens");
        cx.run_until_parked();
        assert!(ended.get());
    }
}
