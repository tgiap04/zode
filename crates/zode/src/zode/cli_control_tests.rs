use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Sender},
    time::Duration,
};

use cli::{
    CliRequest, CliResponse, CliResponseSink, ControlCommand, ControlRequest, IpcHandshake,
    ipc::IpcOneShotServer,
};
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _, WindowHandle};
use serde_json::{Value, json};
use settings::SettingsStore;
use terminal::{
    KeptTerminal, LocalProcess, RemoteBackedOptions, Terminal, TerminalBuilder,
    terminal_settings::{AlternateScroll, CursorShape},
};
use terminal_view::TerminalView;
use util::{path, paths::PathStyle};
use workspace::{AppState, MultiWorkspace, OpenOptions};

use super::*;
use crate::zode::tests::init_test;

struct Sent(Sender<CliResponse>);

impl CliResponseSink for Sent {
    fn send(&self, response: CliResponse) -> anyhow::Result<()> {
        self.0.send(response)?;
        Ok(())
    }
}

#[derive(Debug)]
struct Reply {
    status: i32,
    output: String,
    errors: String,
}

impl Reply {
    fn json(&self) -> Value {
        assert_eq!(self.status, 0, "{self:?}");
        serde_json::from_str(&self.output).expect("JSON")
    }

    fn error(&self) -> &str {
        assert_eq!(self.status, 1, "{self:?}");
        assert!(self.output.is_empty(), "{self:?}");
        &self.errors
    }
}

async fn send(app_state: &Arc<AppState>, request: String, cx: &mut TestAppContext) -> Reply {
    let (request_sender, requests) = futures::channel::mpsc::unbounded();
    let (response_sender, responses) = std::sync::mpsc::channel();
    request_sender
        .unbounded_send(CliRequest::Control { request })
        .expect("sent");
    let app_state = app_state.clone();
    cx.spawn(|mut cx| async move {
        crate::zode::handle_cli_connection(
            (requests, Box::new(Sent(response_sender))),
            app_state,
            &mut cx,
        )
        .await
    })
    .await;

    let mut reply = Reply {
        status: -1,
        output: String::new(),
        errors: String::new(),
    };
    for response in responses.try_iter() {
        match response {
            CliResponse::Ping => {}
            CliResponse::Stdout { message } => reply.output.push_str(&message),
            CliResponse::Stderr { message } => reply.errors.push_str(&message),
            CliResponse::Exit { status } => reply.status = status,
            CliResponse::PromptOpenBehavior => panic!("nothing is opened"),
        }
    }
    cx.run_until_parked();
    reply
}

async fn ask(app_state: &Arc<AppState>, command: ControlCommand, cx: &mut TestAppContext) -> Reply {
    let request = ControlRequest {
        json: true,
        command,
    };
    let request = serde_json::to_string(&request).expect("written");
    send(app_state, request, cx).await
}

fn allow(cx: &mut TestAppContext) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.cli.get_or_insert_default().allow_control = Some(true);
            });
        });
    });
}

/// A folder for one test alone. The database outlives a test, and a later one
/// that opened the same folder would have its terminal tabs restored, each with
/// a real shell.
fn root(test: &str) -> String {
    format!("{}{test}", path!("/cli-control-"))
}

async fn open_project(
    app_state: &Arc<AppState>,
    root: &str,
    tree: Value,
    cx: &mut TestAppContext,
) -> WindowHandle<MultiWorkspace> {
    let fs = app_state.fs.as_fake();
    fs.insert_tree(root, tree).await;
    let dot_git = Path::new(root).join(".git");
    fs.set_branch_name(&dot_git, Some("main"));
    fs.insert_branches(&dot_git, &["main"]);
    let opened = cx
        .update(|cx| {
            workspace::open_paths(
                &[PathBuf::from(root)],
                app_state.clone(),
                OpenOptions::default(),
                cx,
            )
        })
        .await
        .expect("opened");
    cx.run_until_parked();
    opened.window
}

/// A terminal with no process, as one that Zode cannot see into.
fn add_terminal(
    window: WindowHandle<MultiWorkspace>,
    cx: &mut TestAppContext,
) -> (u64, Entity<Terminal>) {
    let builder = TerminalBuilder::new_display_only(
        CursorShape::default(),
        AlternateScroll::On,
        None,
        0,
        &cx.background_executor,
        PathStyle::local(),
    );
    add_built_terminal(window, builder.expect("a display-only terminal"), cx)
}

/// A terminal that process `pid` of this machine runs in.
fn add_terminal_of(
    pid: u32,
    window: WindowHandle<MultiWorkspace>,
    cx: &mut TestAppContext,
) -> (u64, Entity<Terminal>) {
    let (commands, _) = futures::channel::mpsc::unbounded();
    let options = RemoteBackedOptions {
        local_process: Some(LocalProcess {
            pid,
            kept: Some(KeptTerminal {
                foreground: Some(pid),
                ..KeptTerminal::default()
            }),
            ..LocalProcess::default()
        }),
        ..RemoteBackedOptions::default()
    };
    let builder = TerminalBuilder::new_remote_backed(
        commands,
        options,
        CursorShape::default(),
        AlternateScroll::On,
        None,
        0,
        &cx.background_executor,
        PathStyle::local(),
    );
    add_built_terminal(window, builder.expect("a terminal"), cx)
}

fn add_built_terminal(
    window: WindowHandle<MultiWorkspace>,
    builder: TerminalBuilder,
    cx: &mut TestAppContext,
) -> (u64, Entity<Terminal>) {
    let added = window
        .update(cx, |multi_workspace, window, cx| {
            let workspace = multi_workspace.workspace().clone();
            workspace.update(cx, |workspace, cx| {
                let terminal = cx.new(|cx| builder.subscribe(cx));
                let project = workspace.project().downgrade();
                let weak = workspace.weak_handle();
                let view = cx
                    .new(|cx| TerminalView::new(terminal.clone(), weak, None, project, window, cx));
                workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
                (view.entity_id().as_u64(), terminal)
            })
        })
        .expect("a terminal tab");
    cx.run_until_parked();
    added
}

fn print(terminal: &Entity<Terminal>, output: &str, cx: &mut TestAppContext) {
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(output.as_bytes(), cx)
    });
    cx.run_until_parked();
}

fn typed(terminal: &Entity<Terminal>, cx: &mut TestAppContext) -> String {
    let typed = terminal.update(cx, |terminal, _| terminal.take_input_log());
    String::from_utf8(typed.concat()).expect("text")
}

fn every_command(root: &str, terminal: u64) -> Vec<ControlCommand> {
    let repository = || root.to_string();
    vec![
        ControlCommand::WorktreeList {
            repository: repository(),
        },
        ControlCommand::WorktreeCreate {
            repository: repository(),
            branch: "made".into(),
            base: None,
        },
        ControlCommand::TerminalList,
        ControlCommand::TerminalOpen {
            directory: repository(),
        },
        ControlCommand::TerminalRead {
            id: terminal,
            lines: None,
        },
        ControlCommand::TerminalSend {
            id: terminal,
            text: "rm -rf .".into(),
            enter: true,
        },
        ControlCommand::AgentList,
        ControlCommand::AgentStart {
            agent: "hal".into(),
            directory: repository(),
            prompt: Some("go".into()),
        },
        ControlCommand::AgentSend {
            id: terminal,
            text: "hello".into(),
        },
        ControlCommand::AgentRead {
            id: terminal,
            lines: None,
        },
        ControlCommand::AutomationList,
        ControlCommand::AutomationRun { id: "a".into() },
    ]
}

async fn listed_worktrees(
    app_state: &Arc<AppState>,
    root: &str,
    cx: &mut TestAppContext,
) -> Vec<Value> {
    let repository = root.to_string();
    let reply = ask(app_state, ControlCommand::WorktreeList { repository }, cx).await;
    reply.json().as_array().expect("a list").clone()
}

#[gpui::test]
async fn nothing_is_done_until_the_user_allows_it(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let root = root("off");
    let window = open_project(&app_state, &root, json!({ ".git": {} }), cx).await;
    let (id, terminal) = add_terminal(window, cx);
    print(&terminal, "a secret", cx);

    for command in every_command(&root, id) {
        let reply = ask(&app_state, command.clone(), cx).await;
        let error = reply.error();
        assert!(
            error.contains(r#""allow_control": true"#),
            "{command:?}: {error}"
        );
        assert!(!error.contains("secret"), "{command:?}");
    }
    assert_eq!(typed(&terminal, cx), "", "nothing was typed");

    allow(cx);
    assert_eq!(
        listed_worktrees(&app_state, &root, cx).await.len(),
        1,
        "none was made"
    );
}

#[gpui::test]
async fn a_project_cannot_allow_it(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let window = open_project(
        &app_state,
        &root("project-settings"),
        json!({
            ".git": {},
            ".zode": {
                "settings.json": r#"{ "tab_size": 7, "cli": { "allow_control": true } }"#
            }
        }),
        cx,
    )
    .await;

    // That the project's settings were read at all.
    let tab_size = window
        .update(cx, |multi_workspace, _, cx| {
            let project = multi_workspace.workspace().read(cx).project().clone();
            let worktree = project.read(cx).visible_worktrees(cx).next().expect("one");
            let location = settings::SettingsLocation {
                worktree_id: worktree.read(cx).id(),
                path: util::rel_path::RelPath::empty(),
            };
            language::language_settings::AllLanguageSettings::get(Some(location), cx)
                .defaults
                .tab_size
                .get()
        })
        .expect("read");
    assert_eq!(tab_size, 7);

    let reply = ask(&app_state, ControlCommand::TerminalList, cx).await;
    assert!(reply.error().contains("allow_control"));
}

#[gpui::test]
async fn a_request_that_is_not_known_is_answered(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    for request in [
        r#"{"json":false,"command":{"name":"agent_stop","id":1}}"#,
        "not a request",
    ] {
        let reply = send(&app_state, request.to_string(), cx).await;
        assert!(reply.error().contains("update Zode"), "{reply:?}");
    }
}

#[gpui::test]
async fn terminals_are_listed_read_and_typed_into(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let root = root("terminals");
    let window = open_project(&app_state, &root, json!({ ".git": {} }), cx).await;
    let (id, terminal) = add_terminal_of(std::process::id(), window, cx);
    allow(cx);

    let list = ask(&app_state, ControlCommand::TerminalList, cx)
        .await
        .json();
    let entry = &list.as_array().expect("a list")[0];
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    assert_eq!(entry["id"], id);
    assert_eq!(entry["project"], root.as_str());
    assert!(
        entry["title"].is_string() && entry["directory"].is_null(),
        "{entry}"
    );

    print(&terminal, "one\r\n\x1b[31mtwo\x1b[0m\r\nthree\r\n", cx);
    let read = |lines| ControlCommand::TerminalRead { id, lines };
    let all = ask(&app_state, read(None), cx).await.json();
    assert_eq!(
        all,
        json!({ "id": id, "text": "one\ntwo\nthree", "truncated": false })
    );
    let end = ask(&app_state, read(Some(2)), cx).await.json();
    assert_eq!(
        end,
        json!({ "id": id, "text": "two\nthree", "truncated": true })
    );

    let send = |text: &str, enter| ControlCommand::TerminalSend {
        id,
        text: text.into(),
        enter,
    };
    let sent = ask(&app_state, send("ls -a", false), cx).await.json();
    assert_eq!(sent, json!({ "id": id, "submitted": false }));
    assert_eq!(typed(&terminal, cx), "ls -a");
    if cfg!(windows) {
        // What runs in a terminal cannot be told there, so Enter is never
        // pressed.
        for text in ["ls", ""] {
            let reply = ask(&app_state, send(text, true), cx).await;
            assert!(reply.error().contains("cannot tell what runs"), "{reply:?}");
            assert_eq!(typed(&terminal, cx), "", "not even the text");
        }
    } else {
        ask(&app_state, send("ls", true), cx).await.json();
        assert_eq!(typed(&terminal, cx), "ls\r");
        ask(&app_state, send("", true), cx).await.json();
        assert_eq!(typed(&terminal, cx), "\r");
    }

    let reply = ask(&app_state, send("a\nb", false), cx).await;
    assert!(reply.error().contains("--enter"), "{reply:?}");
    assert_eq!(typed(&terminal, cx), "", "each line would have run");
    print(&terminal, "\x1b[?2004h", cx);
    ask(&app_state, send("a\nb", false), cx).await.json();
    assert_eq!(typed(&terminal, cx), "\x1b[200~a\nb\x1b[201~");

    print(
        &terminal,
        "\x1b[2J\x1b[HAllow this?\r\n\u{276f} 1. Yes\r\n  2. No",
        cx,
    );
    for command in [send("1", false), send("", true)] {
        let reply = ask(&app_state, command, cx).await;
        assert!(reply.error().contains("asking"), "{reply:?}");
    }
    assert_eq!(typed(&terminal, cx), "");

    for command in [
        ControlCommand::TerminalRead {
            id: id + 1000,
            lines: None,
        },
        ControlCommand::TerminalSend {
            id: id + 1000,
            text: "x".into(),
            enter: false,
        },
    ] {
        let reply = ask(&app_state, command, cx).await;
        assert!(reply.error().contains("no terminal with id"), "{reply:?}");
    }
}

#[gpui::test]
async fn enter_is_not_pressed_at_what_cannot_be_seen(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let window = open_project(&app_state, &root("unseen"), json!({ ".git": {} }), cx).await;
    let (id, terminal) = add_terminal(window, cx);
    allow(cx);
    let send = |text: &str, enter| ControlCommand::TerminalSend {
        id,
        text: text.into(),
        enter,
    };
    for text in ["y", "", "a\nb"] {
        let reply = ask(&app_state, send(text, true), cx).await;
        assert!(reply.error().contains("cannot tell what runs"), "{reply:?}");
    }
    assert_eq!(typed(&terminal, cx), "", "not even the text");
    ask(&app_state, send("ls", false), cx).await.json();
    assert_eq!(typed(&terminal, cx), "ls", "Enter is left to the user");
}

#[gpui::test]
async fn only_text_is_typed(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let window = open_project(&app_state, &root("keys"), json!({ ".git": {} }), cx).await;
    let (id, terminal) = add_terminal_of(std::process::id(), window, cx);
    allow(cx);
    // Ctrl-C, Escape, Ctrl-D, Delete and an 8-bit control sequence.
    for text in ["\x03", "a\x1b[A", "\x04", "\x7f", "\u{9b}A", "a\nb\x03"] {
        for enter in [false, true] {
            let send = ControlCommand::TerminalSend {
                id,
                text: text.into(),
                enter,
            };
            let reply = ask(&app_state, send, cx).await;
            assert!(reply.error().contains("control character"), "{reply:?}");
        }
    }
    assert_eq!(typed(&terminal, cx), "");
    let send = ControlCommand::TerminalSend {
        id,
        text: "a\tb".into(),
        enter: false,
    };
    // zsh runs the `$(…)` of a line on Tab.
    let reply = ask(&app_state, send.clone(), cx).await;
    assert!(reply.error().contains("Tab key"), "{reply:?}");
    assert_eq!(typed(&terminal, cx), "");

    terminal.update(cx, |terminal, cx| {
        terminal.write_output(b"\x1b[?2004h", cx);
    });
    ask(&app_state, send, cx).await.json();
    assert_eq!(typed(&terminal, cx), "\x1b[200~a\tb\x1b[201~");
}

#[gpui::test]
async fn no_more_than_so_many_terminals_are_opened(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    open_project(&app_state, &root("many"), json!({ ".git": {} }), cx).await;
    allow(cx);
    let rooms: Vec<_> = cx.update(|cx| {
        (0..agent_tabs::MAX_OPENED)
            .map(|_| agent_tabs::RoomForTab::take(cx).expect("there is room"))
            .collect()
    });
    // It is not there, so that no shell is started here.
    let open = ControlCommand::TerminalOpen {
        directory: path!("/no/such/folder").into(),
    };
    let reply = ask(&app_state, open.clone(), cx).await;
    assert!(reply.error().contains("from the command line"), "{reply:?}");
    drop(rooms);
    let reply = ask(&app_state, open, cx).await;
    assert!(reply.error().contains("no folder"), "{reply:?}");
}

#[test]
fn a_folder_on_this_machine_is_in_a_project_on_this_machine() {
    let holders = |held: &[(bool, usize, &'static str)]| {
        let mut holders = Holders::new();
        for (is_local, depth, name) in held {
            holders.add(*is_local, *depth, *name);
        }
        holders
    };
    let both = [(true, 2, "here"), (false, 4, "remote"), (true, 2, "behind")];
    assert_eq!(holders(&both).choose(true), Some("here"));
    assert_eq!(holders(&both).choose(false), Some("remote"));
    let nested = [(true, 2, "outer"), (true, 3, "inner")];
    assert_eq!(holders(&nested).choose(true), Some("inner"));
    assert_eq!(holders(&nested).choose(false), Some("inner"));
    assert_eq!(
        holders(&[(false, 1, "remote")]).choose(true),
        Some("remote")
    );
    assert_eq!(holders(&[]).choose(true), None);
}

#[gpui::test]
async fn lines_are_printed_for_reading_without_json(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let window = open_project(&app_state, &root("lines"), json!({ ".git": {} }), cx).await;
    let (id, terminal) = add_terminal(window, cx);
    allow(cx);
    print(&terminal, "one\r\ntwo", cx);

    let request = |command| {
        serde_json::to_string(&ControlRequest {
            json: false,
            command,
        })
        .expect("written")
    };
    let list = send(&app_state, request(ControlCommand::TerminalList), cx).await;
    assert_eq!(list.status, 0, "{list:?}");
    assert!(list.output.starts_with(&format!("{id}\t")), "{list:?}");

    let read = request(ControlCommand::TerminalRead { id, lines: Some(1) });
    let read = send(&app_state, read, cx).await;
    assert_eq!(read.output, "two");
    assert!(read.errors.contains("left out"), "{read:?}");
}

#[gpui::test]
async fn a_terminal_needs_a_window_and_a_folder(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    allow(cx);
    let open = |directory: &str| ControlCommand::TerminalOpen {
        directory: directory.into(),
    };
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/elsewhere"), json!({}))
        .await;

    let reply = ask(&app_state, open(path!("/elsewhere")), cx).await;
    assert!(reply.error().contains("window"), "{reply:?}");

    open_project(&app_state, &root("window"), json!({ ".git": {} }), cx).await;
    let reply = ask(&app_state, open(path!("/no/such/folder")), cx).await;
    assert!(reply.error().contains("no folder"), "{reply:?}");
}

#[gpui::test]
async fn worktrees_are_listed_and_made(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let root = root("worktrees");
    open_project(&app_state, &root, json!({ ".git": {}, "src": {} }), cx).await;
    allow(cx);

    let listed = listed_worktrees(&app_state, &root, cx).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["path"], root.as_str());
    assert_eq!(listed[0]["branch"], "main");
    assert_eq!(listed[0]["is_main"], true);
    assert_eq!(listed[0]["is_missing"], false);
    assert!(listed[0]["head"].is_string());

    let create = |branch: &str, base: Option<&str>| ControlCommand::WorktreeCreate {
        repository: Path::new(&root).join("src").to_string_lossy().into_owned(),
        branch: branch.into(),
        base: base.map(Into::into),
    };
    let refused = [
        (create("../out", None), "worktree name"),
        (create("-x", None), "dash"),
        (create("new", Some("--all")), "dash"),
        (create("new", Some("nope")), "no commit"),
        (create("main", None), "already exists"),
    ];
    for (command, expected) in refused {
        let reply = ask(&app_state, command.clone(), cx).await;
        assert!(reply.error().contains(expected), "{command:?}: {reply:?}");
    }
    assert_eq!(listed_worktrees(&app_state, &root, cx).await.len(), 1);

    let made = ask(&app_state, create("fix-a", Some("main")), cx)
        .await
        .json();
    assert_eq!(made["branch"], "fix-a");
    let listed = listed_worktrees(&app_state, &root, cx).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert!(
        listed
            .iter()
            .any(|worktree| worktree["path"] == made["path"]
                && worktree["branch"] == "fix-a"
                && worktree["is_main"] == false),
        "{made} is not in {listed:?}"
    );

    let outside = ControlCommand::WorktreeList {
        repository: path!("/elsewhere").into(),
    };
    let reply = ask(&app_state, outside, cx).await;
    assert!(reply.error().contains("No repository"), "{reply:?}");
}

#[gpui::test]
async fn agents_and_automations_answer(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let root = root("agents");
    open_project(&app_state, &root, json!({ ".git": {} }), cx).await;
    allow(cx);

    let list = ask(&app_state, ControlCommand::AgentList, cx).await.json();
    assert_eq!(list, json!([]));

    // `hal` names no agent, so that no case here can start a CLI.
    let start = |directory: &str| ControlCommand::AgentStart {
        agent: "hal".into(),
        directory: directory.into(),
        prompt: None,
    };
    let cases = [
        (
            ControlCommand::AgentRead { id: 5, lines: None },
            "no agent tab",
        ),
        (
            ControlCommand::AgentSend {
                id: 5,
                text: "hi".into(),
            },
            "no agent tab",
        ),
        (start(path!("/no/such/folder")), "no folder"),
        (start(&root), "no agent called"),
        (ControlCommand::AutomationList, "not running"),
        (
            ControlCommand::AutomationRun { id: "a".into() },
            "not running",
        ),
    ];
    for (command, expected) in cases {
        let reply = ask(&app_state, command.clone(), cx).await;
        assert!(reply.error().contains(expected), "{command:?}: {reply:?}");
    }
}

#[gpui::test]
async fn it_says_that_it_is_still_working(cx: &mut TestAppContext) {
    let (sender, responses) = std::sync::mpsc::channel();
    let done = cx
        .spawn(|mut cx| async move {
            let executor = cx.background_executor().clone();
            let work = cx.background_spawn(async move {
                executor.timer(Duration::from_secs(7)).await;
                1
            });
            while_pinging(work, &Sent(sender), &mut cx).await
        })
        .await;
    assert_eq!(done, 1);
    let said: Vec<_> = responses.try_iter().collect();
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(
        said.iter()
            .all(|response| matches!(response, CliResponse::Ping))
    );
}

#[test]
fn a_request_of_a_newer_command_is_answered() {
    /// The requests of a command that has one this app has not. Those before it
    /// only hold their places.
    #[derive(serde::Serialize, serde::Deserialize)]
    #[allow(dead_code)]
    enum NewerRequest {
        Open,
        SetOpenBehavior,
        Control,
        Unheard(String),
    }

    let (server, server_name) = IpcOneShotServer::<IpcHandshake>::new().expect("a server");
    let command = std::thread::spawn(move || {
        let (_, handshake) = server.accept().expect("the app connects");
        let requests = handshake.requests.to_opaque().to::<NewerRequest>();
        requests
            .send(NewerRequest::Unheard("something new".into()))
            .expect("sent");
        let mut responses = Vec::new();
        while let Ok(response) = handshake.responses.try_recv_timeout(Duration::from_secs(5)) {
            let done = matches!(response, CliResponse::Exit { .. });
            responses.push(response);
            if done {
                break;
            }
        }
        responses
    });
    let _connection = super::super::connect_to_cli(&server_name).expect("connected");

    let responses = command.join().expect("the command ran");
    assert!(
        matches!(
            responses.as_slice(),
            [CliResponse::Stderr { message }, CliResponse::Exit { status: 1 }]
                if message.contains("update Zode")
        ),
        "{responses:?}"
    );
}
