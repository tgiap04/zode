//! Opening a terminal or an agent tab in an open folder, as a paired browser
//! asks for it: the real session, the real encryption, windows over fake
//! disks, and shells started in real temporary folders.

use std::{any::TypeId, path::Path};

use agent_ui::AgentView;
use fs::FakeFs;
use gpui::VisualTestContext;
use project::Project;
use remote_relay_protocol::{Control, error_code};
use serde_json::json;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use workspace::{MultiWorkspace, Workspace, notifications::NotificationId};

use super::{
    session_requests::{Folder, greeted, only_error, request_errors, window, worktree_id_of},
    *,
};
use crate::{
    agent_mirror::terminal_id,
    open_notice::{Opened, OpenedToast, open_toast},
};

pub(super) fn terminal_open(request_id: u32, worktree_id: &str) -> Control {
    Control::TerminalOpen {
        request_id,
        worktree_id: worktree_id.to_string(),
    }
}

pub(super) fn agent_open(request_id: u32, worktree_id: &str, agent: &str) -> Control {
    Control::AgentOpen {
        request_id,
        worktree_id: worktree_id.to_string(),
        agent: agent.to_string(),
    }
}

/// Gives each workspace the terminal panel the app gives it.
pub(super) fn add_terminal_panels(workspaces: &[Entity<Workspace>], cx: &mut VisualTestContext) {
    for workspace in workspaces {
        workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
            workspace.add_panel(panel, window, cx);
        });
    }
    cx.run_until_parked();
}

/// The terminals in `workspace`'s terminal panel.
pub(super) fn panel_terminals(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<terminal::Terminal>> {
    workspace.read_with(cx, |workspace, cx| {
        let Some(panel) = workspace.panel::<TerminalPanel>(cx) else {
            return Vec::new();
        };
        panel
            .read(cx)
            .panes()
            .into_iter()
            .flat_map(|pane| pane.read(cx).items_of_type::<TerminalView>())
            .map(|view| view.read(cx).terminal().clone())
            .collect()
    })
}

pub(super) fn agent_tabs(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<AgentView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<AgentView>(cx).collect()
    })
}

pub(super) fn open_toasts(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .iter()
            .filter(|id| {
                matches!(id, NotificationId::Composite(kind, _) if *kind == TypeId::of::<OpenedToast>())
            })
            .count()
    })
}

#[test]
fn the_notice_names_the_device_what_it_opened_and_the_folder() {
    assert_eq!(
        open_toast("Pixel 9", Opened::Terminal, "zode"),
        "Pixel 9 opened a terminal in zode"
    );
    assert_eq!(
        open_toast("  ", Opened::Agent, "zode"),
        "A device opened an agent in zode"
    );
    let long = open_toast("phone", Opened::Terminal, &"x".repeat(500));
    assert!(long.chars().count() < 100, "{long}");
}

#[gpui::test]
async fn a_terminal_opens_in_the_panel_of_the_workspace_that_holds_the_folder(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (_rig, browser, mut connected) = greeted(cx).await;
    let behind = Folder::new();
    let in_front = Folder::new();
    let (workspaces, cx) = window(cx, &[&behind, &in_front]).await;
    add_terminal_panels(&workspaces, cx);
    let (behind_workspace, front_workspace) = (&workspaces[0], &workspaces[1]);
    let wanted = worktree_id_of(behind_workspace, cx);

    connected.send(&browser, &terminal_open(5, &wanted));
    cx.run_until_parked();
    let controls = connected.controls(&browser);

    let opened = panel_terminals(behind_workspace, cx);
    assert_eq!(opened.len(), 1, "{controls:?}");
    assert!(panel_terminals(front_workspace, cx).is_empty());
    assert!(
        controls.contains(&Control::TerminalOpened {
            request_id: 5,
            terminal_id: terminal_id(opened[0].entity_id()),
        }),
        "the id is the one the terminal is listed under: {controls:?}"
    );
    assert_eq!(open_toasts(behind_workspace, cx), 1);
    assert_eq!(
        open_toasts(front_workspace, cx),
        1,
        "the one in front is told too"
    );
}

#[gpui::test]
async fn an_agent_tab_opens_in_the_workspace_that_holds_the_folder(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let behind = Folder::new();
    let in_front = Folder::new();
    let (workspaces, cx) = window(cx, &[&behind, &in_front]).await;
    let (behind_workspace, front_workspace) = (&workspaces[0], &workspaces[1]);
    // The second folder, so the first one open is not taken by accident.
    let wanted = worktree_id_of(front_workspace, cx);

    connected.send(&browser, &agent_open(6, &wanted, "codex"));
    cx.run_until_parked();
    let controls = connected.controls(&browser);

    let tabs = agent_tabs(front_workspace, cx);
    assert_eq!(tabs.len(), 1, "{controls:?}");
    assert!(agent_tabs(behind_workspace, cx).is_empty());
    let Some(agent_id) = controls.iter().find_map(|control| match control {
        Control::AgentOpened {
            request_id: 6,
            agent_id,
        } => Some(agent_id.clone()),
        _ => None,
    }) else {
        panic!("no agent_opened: {controls:?}");
    };
    let listed = controls.iter().any(|control| {
        matches!(control, Control::AgentUpdate { agent }
            if agent.id == agent_id
                && agent.agent.as_deref() == Some("codex")
                && agent.worktree_id.as_deref() == Some(wanted.as_str())
                && agent.project.as_deref() == Some(in_front.name().as_str()))
    });
    assert!(listed, "the tab is announced under that id: {controls:?}");
    assert_eq!(
        open_toasts(front_workspace, cx),
        1,
        "told once, in the workspace in front that got the tab"
    );
    assert_eq!(open_toasts(behind_workspace, cx), 0);
}

#[gpui::test]
async fn an_agent_opened_in_a_projects_second_folder_starts_there(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/work", json!({ "alpha": {}, "beta": {} }))
        .await;
    cx.update(|cx| {
        editor::init(cx);
        project::DisableAiSettings::register(cx);
    });
    let project = Project::test(fs, [Path::new("/work/alpha"), Path::new("/work/beta")], cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
    cx.run_until_parked();
    let (second_id, second_name) = workspace.read_with(cx, |workspace, cx| {
        let worktree = workspace
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .nth(1)
            .expect("two folders");
        let worktree = worktree.read(cx);
        (
            worktree.id().to_proto().to_string(),
            worktree.root_name_str().to_string(),
        )
    });

    connected.send(&browser, &agent_open(7, &second_id, "claude"));
    cx.run_until_parked();
    let controls = connected.controls(&browser);

    let tabs = agent_tabs(&workspace, cx);
    assert_eq!(tabs.len(), 1, "{controls:?}");
    let start_in = tabs[0].read_with(cx, |tab, _| tab.start_in().map(Path::to_path_buf));
    assert_eq!(
        start_in.as_deref().and_then(Path::file_name),
        Some(std::ffi::OsStr::new(second_name.as_str()))
    );
    assert!(
        controls
            .iter()
            .any(|control| matches!(control, Control::AgentUpdate { agent }
            if agent.worktree_id.as_deref() == Some(second_id.as_str()))),
        "listed in the folder it was opened in: {controls:?}"
    );
}

#[gpui::test]
async fn a_folder_that_is_not_open_is_not_found_and_nothing_opens(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    add_terminal_panels(&workspaces, cx);

    for (request_id, control) in [
        (1, terminal_open(1, "999999")),
        (2, agent_open(2, "999999", "claude")),
        (3, terminal_open(3, "0123456789ab:1")),
        (4, agent_open(4, "not-a-number", "claude")),
    ] {
        connected.send(&browser, &control);
        cx.run_until_parked();
        assert_eq!(
            only_error(&connected.controls(&browser)),
            (error_code::NOT_FOUND, request_id)
        );
    }
    assert!(panel_terminals(&workspaces[0], cx).is_empty());
    assert!(agent_tabs(&workspaces[0], cx).is_empty());
    assert_eq!(open_toasts(&workspaces[0], cx), 0);
}

#[gpui::test]
async fn a_second_open_sent_before_the_first_is_answered_is_rate_limited(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);

    connected.send(&browser, &agent_open(1, &wanted, "claude"));
    connected.send(&browser, &agent_open(2, &wanted, "claude"));
    cx.run_until_parked();
    let controls = connected.controls(&browser);

    assert_eq!(
        request_errors(&controls),
        [(error_code::RATE_LIMITED, 2)],
        "{controls:?}"
    );
    assert_eq!(agent_tabs(&workspaces[0], cx).len(), 1);

    connected.send(&browser, &agent_open(3, &wanted, "claude"));
    cx.run_until_parked();
    assert!(
        request_errors(&connected.controls(&browser)).is_empty(),
        "once the first is answered the next may start"
    );
    assert_eq!(agent_tabs(&workspaces[0], cx).len(), 2);
}

/// What the app follows a new tab by: once its CLI's terminal starts, the tab
/// is listed under the terminal's id, in the same folder and for the same agent.
#[cfg(unix)]
#[gpui::test]
async fn an_opened_agent_is_listed_again_under_its_terminal_in_the_same_folder(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);

    connected.send(&browser, &agent_open(8, &wanted, "codex"));
    cx.run_until_parked();
    let opened_as = connected
        .controls(&browser)
        .into_iter()
        .find_map(|control| match control {
            Control::AgentOpened { agent_id, .. } => Some(agent_id),
            _ => None,
        })
        .expect("agent_opened");
    assert!(opened_as.starts_with("agent-"), "{opened_as}");

    let terminal =
        super::shell_terminal_in(Some(folder.root.clone()), "sleep 30", &mut cx.cx).await;
    let tab = agent_tabs(&workspaces[0], cx).pop().expect("the tab");
    workspaces[0].update_in(cx, |workspace, window, cx| {
        let view = cx.new(|cx| {
            TerminalView::new(
                terminal.clone(),
                workspace.weak_handle(),
                workspace.database_id(),
                workspace.project().downgrade(),
                window,
                cx,
            )
        });
        tab.update(cx, |tab, cx| tab.simulate_terminal(view, cx));
    });
    cx.run_until_parked();
    let controls = connected.controls(&browser);

    let listed_as = terminal_id(terminal.entity_id());
    let relisted = controls.iter().any(|control| {
        matches!(control, Control::AgentList { agents }
            if agents.iter().all(|agent| agent.id != opened_as)
                && agents.iter().any(|agent| agent.id == listed_as))
    });
    assert!(relisted, "{controls:?}");
    let updated = controls.iter().any(|control| {
        matches!(control, Control::AgentUpdate { agent }
            if agent.id == listed_as
                && agent.agent.as_deref() == Some("codex")
                && agent.worktree_id.as_deref() == Some(wanted.as_str()))
    });
    assert!(updated, "{controls:?}");
}
