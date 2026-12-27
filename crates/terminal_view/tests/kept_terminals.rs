//! A test program of its own: the agent host's folder is under the data
//! directory, which can be moved only before anything has asked for it, and the
//! user's real host must not be given these terminals. One test, because its
//! parts share that host.

#![cfg(unix)]

use std::{
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use agent_host::{FoundTerminal, Hosted, Launch, Replayed, Size};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use terminal::{Terminal, alacritty_terminal::term::TermMode};
use terminal_view::TerminalView;
use workspace::{
    AppState, CloseIntent, Item as _, MultiWorkspace, SaveIntent, SerializableItem as _, Workspace,
    WorkspaceDb, WorkspaceId, item::ItemEvent,
};

const LIMIT: Duration = Duration::from_secs(20);

/// Serves the host from this process, so that no program is started to be one.
fn serve_host(directory: &Path) {
    thread::spawn({
        let directory = directory.to_path_buf();
        move || agent_host::serve(&directory).expect("the host serves")
    });
    let deadline = Instant::now() + LIMIT;
    let is_socket = |entry: std::io::Result<std::fs::DirEntry>| {
        entry.is_ok_and(|entry| entry.path().extension().is_some_and(|name| name == "sock"))
    };
    while !std::fs::read_dir(directory).is_ok_and(|mut entries| entries.any(is_socket)) {
        assert!(Instant::now() < deadline, "the host opened no socket");
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until(
    failure: &str,
    cx: &mut VisualTestContext,
    mut is_so: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + LIMIT;
    loop {
        cx.run_until_parked();
        if is_so(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "{failure}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn keep_running(keeps: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                let terminal = settings.terminal.get_or_insert_default();
                terminal.keep_running = Some(keeps);
                terminal.project.shell = Some(settings::Shell::Program("/bin/sh".into()));
            });
        });
    });
}

struct Fixture {
    host: PathBuf,
    folder: PathBuf,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    workspace_id: WorkspaceId,
}

impl Fixture {
    fn terminals(&self) -> Vec<Hosted> {
        agent_host::list_terminals(&self.host)
            .expect("the host answers")
            .expect("it knows of terminals")
    }

    async fn open(&self, cx: &mut VisualTestContext) -> Entity<TerminalView> {
        let folder = self.folder.clone();
        let terminal = self
            .project
            .update(cx, |project, cx| {
                project.create_tab_terminal(Some(folder), cx)
            })
            .await
            .expect("a terminal opens");
        let workspace = self.workspace.downgrade();
        let project = self.project.downgrade();
        let id = self.workspace_id;
        cx.update(|window, cx| {
            cx.new(|cx| TerminalView::new(terminal, workspace, Some(id), project, window, cx))
        })
    }

    async fn store(&self, tab: &Entity<TerminalView>, cx: &mut VisualTestContext) -> u64 {
        let item_id = tab.entity_id().as_u64();
        let stored = self.workspace.update_in(cx, |workspace, window, cx| {
            tab.update(cx, |tab, cx| {
                tab.serialize(workspace, item_id, false, window, cx)
            })
        });
        stored
            .expect("there is something to store")
            .await
            .expect("it is stored");
        item_id
    }

    async fn restore(&self, item_id: u64, cx: &mut VisualTestContext) -> Entity<TerminalView> {
        let (project, workspace) = (self.project.clone(), self.workspace.downgrade());
        let id = self.workspace_id;
        cx.update(|window, cx| {
            TerminalView::deserialize(project, workspace, id, item_id, window, cx)
        })
        .await
        .expect("the tab comes back")
    }
}

fn terminal(tab: &Entity<TerminalView>, cx: &VisualTestContext) -> Entity<Terminal> {
    tab.read_with(cx, |tab, _| tab.terminal().clone())
}

fn kept_id(tab: &Entity<TerminalView>, cx: &VisualTestContext) -> Option<String> {
    terminal(tab, cx).read_with(cx, |terminal, _| terminal.kept_id().map(str::to_string))
}

fn folder_of(tab: &Entity<TerminalView>, cx: &VisualTestContext) -> Option<PathBuf> {
    terminal(tab, cx).read_with(cx, |terminal, _| terminal.working_directory())
}

/// What is on the screen, without what wrapping puts between words.
fn screen(tab: &Entity<TerminalView>, cx: &VisualTestContext) -> String {
    let content = terminal(tab, cx).read_with(cx, |terminal, _| terminal.get_content());
    content.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn modes(tab: &Entity<TerminalView>, cx: &mut VisualTestContext) -> TermMode {
    terminal(tab, cx).update_in(cx, |terminal, window, cx| {
        terminal.sync(window, cx);
        terminal.last_content.mode
    })
}

fn type_line(tab: &Entity<TerminalView>, line: &str, cx: &mut VisualTestContext) {
    let line = format!("{line}\r").into_bytes();
    terminal(tab, cx).update(cx, |terminal, _| terminal.input(line));
}

/// What a window that closes does to its tabs.
fn drop_tab(tab: Entity<TerminalView>, cx: &mut VisualTestContext) {
    let gone = tab.downgrade();
    drop(tab);
    cx.update(|_, _| {});
    cx.run_until_parked();
    assert!(gone.upgrade().is_none(), "something still holds the tab");
}

fn close_tab(tab: Entity<TerminalView>, cx: &mut VisualTestContext) {
    tab.update(cx, |tab, cx| tab.on_removed(cx));
    drop_tab(tab, cx);
}

#[gpui::test]
async fn a_terminal_tab_outlives_the_app_when_that_is_asked_for(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().expect("a folder");
    let folder = tempfile::tempdir().expect("a folder");
    let host =
        paths::set_custom_data_dir(data.path().to_str().expect("a plain path")).join("agent_host");
    serve_host(&host);
    // The output comes from threads the test scheduler cannot see.
    cx.executor().allow_parking();
    let app_state = cx.update(AppState::test);
    cx.update(|cx| {
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        terminal_view::init(cx);
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("a workspace");
    let workspaces = cx.update(|cx| WorkspaceDb::global(cx));
    let workspace_id = workspaces.next_id().await.expect("a row for the workspace");
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let fixture = Fixture {
        host,
        folder: folder.path().canonicalize().expect("the folder"),
        project,
        workspace,
        workspace_id,
    };

    // Not asked for: nothing is given to the host.
    keep_running(false, cx);
    let ordinary = fixture.open(cx).await;
    assert_eq!(kept_id(&ordinary, cx), None);
    wait_until("nothing is to be stored", cx, |cx| {
        folder_of(&ordinary, cx).is_some()
    });
    tab_changed(&ordinary, cx);
    let stored = fixture.store(&ordinary, cx).await;
    drop_tab(ordinary, cx);
    let ordinary = fixture.restore(stored, cx).await;
    assert_eq!(kept_id(&ordinary, cx), None);
    assert!(!screen(&ordinary, cx).contains("new shell"));
    assert!(fixture.terminals().is_empty());
    drop_tab(ordinary, cx);

    // Asked for: the window goes, the shell stays, and its tab finds it again
    // even though the setting has been turned off since.
    keep_running(true, cx);
    let tab = fixture.open(cx).await;
    let id = kept_id(&tab, cx).expect("it is kept running");
    type_line(&tab, "kept=still-here; printf 'be%s\\n' fore", cx);
    wait_until("the shell printed nothing", cx, |cx| {
        screen(&tab, cx).contains("before")
    });
    wait_until("its folder is not known", cx, |cx| {
        folder_of(&tab, cx).as_ref() == Some(&fixture.folder)
    });
    let stored = fixture.store(&tab, cx).await;
    let pid = fixture.terminals()[0].pid;
    drop_tab(tab, cx);
    wait_until("the tab still has it", cx, |_| {
        fixture
            .terminals()
            .iter()
            .all(|terminal| !terminal.attached)
    });
    assert_eq!(fixture.terminals().len(), 1);

    keep_running(false, cx);
    let tab = fixture.restore(stored, cx).await;
    assert_eq!(kept_id(&tab, cx).as_deref(), Some(id.as_str()));
    assert_eq!(fixture.terminals()[0].pid, pid);
    assert_eq!(folder_of(&tab, cx).as_ref(), Some(&fixture.folder));
    assert!(screen(&tab, cx).contains("before"), "{}", screen(&tab, cx));
    assert!(!screen(&tab, cx).contains("new shell"));
    type_line(&tab, "echo \"[$kept]\"", cx);
    wait_until("it is another shell", cx, |cx| {
        screen(&tab, cx).contains("[still-here]")
    });

    // A reset is still one when the tab comes back.
    let stuck = TermMode::ALT_SCREEN | TermMode::MOUSE_REPORT_CLICK;
    type_line(&tab, "printf '\\033[?1049h\\033[?1000h'", cx);
    wait_until("it was not left stuck", cx, |cx| {
        modes(&tab, cx).contains(stuck)
    });
    terminal(&tab, cx).update(cx, |terminal, cx| terminal.reset_modes(cx));
    let stored = fixture.store(&tab, cx).await;
    drop_tab(tab, cx);
    wait_until("the reset was not recorded", cx, |_| {
        // What a reset begins with; the shell writes nothing like it.
        let reset = b"\x1b[<65535u";
        matches!(
            agent_host::attach_terminal(&fixture.host, id.clone()),
            Ok(FoundTerminal::Attached(found)) if found.replay.iter().any(|piece| matches!(
                piece,
                Replayed::Output(bytes) if bytes.windows(reset.len()).any(|at| at == reset)
            ))
        )
    });
    wait_until("the look at it still has it", cx, |_| {
        fixture
            .terminals()
            .iter()
            .all(|terminal| !terminal.attached)
    });
    let tab = fixture.restore(stored, cx).await;
    assert!(!modes(&tab, cx).intersects(stuck), "{:?}", modes(&tab, cx));

    // One that is shown is not shown twice.
    keep_running(true, cx);
    let second = fixture.restore(stored, cx).await;
    let second_id = kept_id(&second, cx).expect("it is kept running");
    assert_ne!(second_id, id);
    assert!(screen(&second, cx).contains("is open in another window"));
    assert_eq!(fixture.terminals().len(), 2);

    // Closing a tab ends its terminal and no other.
    close_tab(second, cx);
    wait_until("a closed tab's terminal went on", cx, |_| {
        fixture.terminals().iter().all(|terminal| terminal.id == id)
    });
    assert_eq!(fixture.terminals().len(), 1);

    // Quitting asks nothing, though the tabs have something to show and
    // nothing left to store.
    let beside = fixture.open(cx).await;
    let beside_id = kept_id(&beside, cx).expect("it is kept running");
    for tab in [&tab, &beside] {
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.set_database_id(workspace_id);
            workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
        });
        wait_until("its folder is not known", cx, |cx| {
            folder_of(tab, cx).as_ref() == Some(&fixture.folder)
        });
        type_line(tab, "printf '\\a'", cx);
        wait_until("the bell did not ring", cx, |cx| {
            tab.read_with(cx, |tab, _| tab.has_bell())
        });
    }
    wait_until("the tabs are not stored", cx, |cx| {
        cx.executor().advance_clock(Duration::from_secs(1));
        let is_stored = |tab: &Entity<TerminalView>| {
            tab.read_with(cx, |tab, _| !tab.should_serialize(&ItemEvent::UpdateTab))
        };
        is_stored(&tab) && is_stored(&beside)
    });
    let closing = fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.prepare_to_close(CloseIntent::Quit, window, cx)
    });
    wait_until("it cannot quit", cx, |cx| {
        assert!(!cx.has_pending_prompt(), "it was asked about");
        closing.is_ready()
    });
    assert!(closing.await.expect("it may quit"));
    assert_eq!(fixture.terminals().len(), 2);

    // Closed in its pane, as the user closes it.
    let close = fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.active_pane().update(cx, |pane, cx| {
            pane.close_item_by_id(beside.entity_id(), SaveIntent::Close, window, cx)
        })
    });
    drop(beside);
    close.await.expect("the tab closes");
    wait_until("a closed tab's terminal went on", cx, |_| {
        fixture
            .terminals()
            .iter()
            .all(|terminal| terminal.id != beside_id)
    });
    assert_eq!(fixture.terminals().len(), 1);

    // One that ended while no tab showed it.
    let other = fixture.open(cx).await;
    let other_id = kept_id(&other, cx).expect("it is kept running");
    wait_until("its folder is not known", cx, |cx| {
        folder_of(&other, cx).as_ref() == Some(&fixture.folder)
    });
    let stored = fixture.store(&other, cx).await;
    drop_tab(other, cx);
    agent_host::kill(&fixture.host, other_id.clone()).expect("it is told to end");
    wait_until("it did not end", cx, |_| {
        fixture
            .terminals()
            .iter()
            .all(|terminal| terminal.id != other_id)
    });
    let other = fixture.restore(stored, cx).await;
    assert!(screen(&other, cx).contains("has ended. This is a new shell"));
    wait_until("the new shell is in another folder", cx, |cx| {
        folder_of(&other, cx).as_ref() == Some(&fixture.folder)
    });

    // One that is stopped while its tab is there leaves the tab, and says so.
    let other_id = kept_id(&other, cx).expect("it is kept running");
    agent_host::kill(&fixture.host, other_id).expect("it is told to end");
    wait_until("the tab does not say it was stopped", cx, |cx| {
        screen(&other, cx).contains("This terminal has ended")
    });
    close_tab(other, cx);

    // With no place left for another, a terminal still opens.
    let mut fillers = Vec::new();
    let refused = loop {
        let launch = Launch {
            program: "/bin/cat".into(),
            args: Vec::new(),
            env: std::env::vars().collect(),
            working_directory: None,
            size: Size {
                columns: 80,
                rows: 24,
            },
            escape_args: false,
            label: "cat".into(),
            note: String::new(),
        };
        let id = format!("filler-{}", fillers.len());
        let no_program = Path::new("/nonexistent");
        match agent_host::start_terminal(&fixture.host, no_program, id.clone(), launch) {
            Ok(_) => fillers.push(id),
            Err(error) => break error,
        }
        assert!(fillers.len() < 1000, "there is no limit");
    };
    assert!(
        refused.to_string().contains("too many terminals"),
        "{refused:#}"
    );
    let ordinary = fixture.open(cx).await;
    assert_eq!(kept_id(&ordinary, cx), None);
    assert!(screen(&ordinary, cx).contains("will end with Zode"));
    drop_tab(ordinary, cx);

    for id in fillers.into_iter().chain([id]) {
        agent_host::kill(&fixture.host, id).expect("it is told to end");
    }
    wait_until("something was left running", cx, |_| {
        fixture.terminals().is_empty()
    });
    assert!(matches!(
        agent_host::attach_terminal(&fixture.host, "filler-0".into()),
        Ok(FoundTerminal::Ended)
    ));
}

/// Has an ordinary tab store itself, which it does once something changed.
fn tab_changed(tab: &Entity<TerminalView>, cx: &mut VisualTestContext) {
    tab.update(cx, |tab, cx| tab.set_custom_title(Some("named".into()), cx));
}
