//! Which open folder a summary says a tab or a terminal is in.

use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

use agent_ui::{AgentView, SessionIntent, SessionOrigin};
use fs::FakeFs;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use settings::Settings as _;
use workspace::{MultiWorkspace, Workspace};

use crate::agent_mirror::AgentMirror;
#[cfg(unix)]
use crate::terminal_mirror::TerminalMirror;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        project::DisableAiSettings::register(cx);
    });
}

/// A window whose one project holds `roots`, which `fs` already has.
async fn window_over<'a>(
    cx: &'a mut TestAppContext,
    fs: std::sync::Arc<FakeFs>,
    roots: &[&Path],
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let project = Project::test(fs, roots.iter().copied(), cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
    cx.run_until_parked();
    (workspace, cx)
}

fn worktree_ids(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).id().to_proto().to_string())
            .collect()
    })
}

fn open_agent(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        AgentView::open_tracked(
            workspace,
            project::CLAUDE_CODE_AGENT_ID,
            SessionOrigin::new(SessionIntent::Untracked, None),
            window,
            cx,
        );
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn a_tab_whose_cli_has_not_started_is_in_the_first_folder_of_its_project(
    cx: &mut TestAppContext,
) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/work", json!({ "zode": {}, "kit": {} }))
        .await;
    let (workspace, cx) =
        window_over(cx, fs, &[Path::new("/work/zode"), Path::new("/work/kit")]).await;
    let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
    open_agent(&workspace, cx);

    let ids = worktree_ids(&workspace, cx);
    let first_name = workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        let first = project.visible_worktrees(cx).next().expect("a folder");
        first.read(cx).root_name_str().to_string()
    });
    let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].worktree_id.as_deref(), Some(ids[0].as_str()));
    assert_eq!(summaries[0].project.as_deref(), Some(first_name.as_str()));
}

#[gpui::test]
async fn a_tab_in_a_project_with_no_folder_says_nothing_of_one(cx: &mut TestAppContext) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    let (workspace, cx) = window_over(cx, fs, &[]).await;
    let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
    open_agent(&workspace, cx);

    let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].worktree_id, None);
    assert_eq!(summaries[0].project, None);
}

/// Waits for the terminal to know the directory its shell runs in, which it
/// reads from the process once the shell has said something.
#[cfg(unix)]
async fn wait_for_directory(terminal: &Entity<terminal::Terminal>, cx: &mut VisualTestContext) {
    for _ in 0..500 {
        if terminal.read_with(cx, |terminal, _| terminal.working_directory().is_some()) {
            return;
        }
        cx.background_executor
            .timer(Duration::from_millis(10))
            .await;
        cx.run_until_parked();
    }
    panic!("the terminal never learned its directory");
}

#[cfg(unix)]
#[gpui::test]
async fn a_terminal_is_in_the_open_folder_that_holds_its_directory(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    init(cx);
    let parent = tempfile::tempdir().expect("a folder");
    let parent_path = dunce::canonicalize(parent.path()).expect("it exists");
    let (alpha, beta) = (parent_path.join("alpha"), parent_path.join("beta"));
    let elsewhere = tempfile::tempdir().expect("another folder");
    std::fs::create_dir_all(alpha.join("src")).expect("a directory");
    std::fs::create_dir_all(beta.join("src")).expect("a directory");
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        &parent_path,
        json!({ "alpha": { "src": {} }, "beta": { "src": {} } }),
    )
    .await;
    let (workspace, cx) = window_over(cx, fs, &[alpha.as_path(), beta.as_path()]).await;
    let mirror = cx.update(|_, cx| cx.new(TerminalMirror::new));

    let in_inner = crate::remote_control_tests::shell_terminal_in(
        Some(beta.join("src")),
        "echo ready; sleep 30",
        &mut cx.cx,
    )
    .await;
    let outside = crate::remote_control_tests::shell_terminal_in(
        Some(elsewhere.path().to_path_buf()),
        "echo ready; sleep 30",
        &mut cx.cx,
    )
    .await;
    wait_for_directory(&in_inner, cx).await;
    wait_for_directory(&outside, cx).await;

    let ids = worktree_ids(&workspace, cx);
    let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
    let by_terminal = |terminal: &Entity<terminal::Terminal>| {
        let id = crate::agent_mirror::terminal_id(terminal.entity_id());
        summaries
            .iter()
            .find(|summary| summary.id == id)
            .cloned()
            .expect("listed")
    };
    let inside = by_terminal(&in_inner);
    assert_eq!(inside.worktree_id.as_deref(), Some(ids[1].as_str()));
    assert_eq!(inside.project.as_deref(), Some("beta"));
    let outside = by_terminal(&outside);
    assert_eq!((outside.worktree_id, outside.project), (None, None));
}

/// The same folder open in two workspaces of a window, as two projects: each
/// holds it under a worktree id of its own.
async fn same_folder_twice<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Vec<Entity<Workspace>>, &'a mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(root, json!({ "src": {} })).await;
    let first = Project::test(fs.clone(), [root], cx).await;
    let second = Project::test(fs, [root], cx).await;
    let (multi, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(first, window, cx));
    let mut workspaces = vec![multi.read_with(cx, |multi, _| multi.workspace().clone())];
    multi.update_in(cx, |multi, window, cx| {
        multi.test_enable_background_retention(cx);
        workspaces.push(multi.test_add_workspace(second, window, cx));
    });
    cx.run_until_parked();
    (workspaces, cx)
}

#[gpui::test]
async fn a_tab_names_the_copy_of_a_folder_open_in_its_own_workspace(cx: &mut TestAppContext) {
    init(cx);
    let root = Path::new("/work/zode");
    let (workspaces, cx) = same_folder_twice(cx, root).await;
    let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
    let mut expected = Vec::new();
    for workspace in &workspaces {
        expected.push(worktree_ids(workspace, cx)[0].clone());
        // Started in a folder of its own, so the folder is found by directory.
        workspace.update_in(cx, |workspace, window, cx| {
            let origin =
                SessionOrigin::new(SessionIntent::Untracked, None).starting_in(root.join("src"));
            AgentView::open_tracked(workspace, project::CLAUDE_CODE_AGENT_ID, origin, window, cx);
        });
        cx.run_until_parked();
    }
    assert_ne!(expected[0], expected[1]);

    let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
    let named: Vec<_> = summaries
        .iter()
        .map(|summary| summary.worktree_id.clone().expect("a folder"))
        .collect();
    assert_eq!(named, expected, "in the order the tabs were opened");
}

#[cfg(unix)]
#[gpui::test]
async fn a_terminal_names_the_copy_of_a_folder_open_in_its_own_workspace(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    init(cx);
    let directory = tempfile::tempdir().expect("a folder");
    let root = dunce::canonicalize(directory.path()).expect("it exists");
    std::fs::create_dir_all(root.join("src")).expect("a directory");
    let (workspaces, cx) = same_folder_twice(cx, &root).await;
    let mirror = cx.update(|_, cx| cx.new(TerminalMirror::new));
    for workspace in &workspaces {
        let expected = worktree_ids(workspace, cx)[0].clone();
        let opening = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx
                .new(|cx| terminal_view::terminal_panel::TerminalPanel::new(workspace, window, cx));
            workspace.add_panel(panel.clone(), window, cx);
            panel.update(cx, |panel, cx| {
                panel.add_terminal_shell(
                    Some(root.join("src")),
                    task::RevealStrategy::NoFocus,
                    window,
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let terminal = opening
            .await
            .expect("a shell")
            .upgrade()
            .expect("it is open");
        wait_for_directory(&terminal, cx).await;

        let id = crate::agent_mirror::terminal_id(terminal.entity_id());
        let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
        let summary = summaries
            .iter()
            .find(|summary| summary.id == id)
            .expect("listed");
        assert_eq!(summary.worktree_id.as_deref(), Some(expected.as_str()));
    }
}
