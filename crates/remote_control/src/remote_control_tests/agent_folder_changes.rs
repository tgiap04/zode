//! A tab's or a terminal's folder follows the folders that are open: one
//! opened or closed is reported without the tab or the terminal doing
//! anything, in an `agent_update` or a `terminal_list`.

use agent_ui::{AgentView, SessionIntent, SessionOrigin};
use gpui::VisualTestContext;
use remote_relay_protocol::Control;
use workspace::Workspace;

use super::{
    open_requests::{add_terminal_panels, terminal_open},
    session_requests::{Folder, greeted, window, worktree_id_of},
    *,
};

/// The folder each `agent_update` among `controls` names, in order.
fn updated_folders(controls: &[Control]) -> Vec<Option<String>> {
    controls
        .iter()
        .filter_map(|control| match control {
            Control::AgentUpdate { agent } => Some(agent.worktree_id.clone()),
            _ => None,
        })
        .collect()
}

#[gpui::test]
async fn a_folder_opened_or_closed_where_a_tab_runs_moves_the_tab(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let workspace = &workspaces[0];
    let outer = worktree_id_of(workspace, cx);
    let deeper = folder.root.join("crates/ui");
    workspace.update_in(cx, |workspace, window, cx| {
        let origin = SessionOrigin::new(SessionIntent::Untracked, None).starting_in(deeper.clone());
        AgentView::open_tracked(workspace, project::CODEX_AGENT_ID, origin, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        updated_folders(&connected.controls(&browser)).last(),
        Some(&Some(outer.clone()))
    );

    let inner = add_folder(workspace, &deeper, cx).await;
    // Reported without the tab doing anything.
    assert_eq!(
        updated_folders(&connected.controls(&browser)).last(),
        Some(&Some(inner.clone())),
        "the deeper folder now holds the tab"
    );

    workspace.update(cx, |workspace, cx| {
        let id = settings::WorktreeId::from_proto(inner.parse().expect("a number"));
        workspace
            .project()
            .update(cx, |project, cx| project.remove_worktree(id, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        updated_folders(&connected.controls(&browser)).last(),
        Some(&Some(outer)),
        "and once it is closed, the outer one holds it again"
    );
}

/// The folder of each terminal in the last `terminal_list` among `controls`.
fn last_listed_folders(controls: &[Control]) -> Option<Vec<Option<String>>> {
    controls.iter().rev().find_map(|control| match control {
        Control::TerminalList { terminals } => Some(
            terminals
                .iter()
                .map(|terminal| terminal.worktree_id.clone())
                .collect(),
        ),
        _ => None,
    })
}

#[gpui::test]
async fn closing_the_folder_a_terminal_is_in_is_reported_in_the_terminal_list(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let workspace = &workspaces[0];
    add_terminal_panels(&workspaces, cx);
    let wanted = worktree_id_of(workspace, cx);
    connected.send(&browser, &terminal_open(1, &wanted));
    cx.run_until_parked();
    assert_eq!(
        last_listed_folders(&connected.controls(&browser)),
        Some(vec![Some(wanted.clone())])
    );

    workspace.update(cx, |workspace, cx| {
        let id = settings::WorktreeId::from_proto(wanted.parse().expect("a number"));
        workspace
            .project()
            .update(cx, |project, cx| project.remove_worktree(id, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        last_listed_folders(&connected.controls(&browser)),
        Some(vec![None]),
        "the terminal is listed again, in no folder"
    );
}

async fn add_folder(
    workspace: &Entity<Workspace>,
    path: &std::path::Path,
    cx: &mut VisualTestContext,
) -> String {
    let adding = workspace.update(cx, |workspace, cx| {
        workspace
            .project()
            .update(cx, |project, cx| project.create_worktree(path, true, cx))
    });
    let worktree = adding.await.expect("the folder opens");
    cx.run_until_parked();
    worktree.read_with(cx, |worktree, _| worktree.id().to_proto().to_string())
}
