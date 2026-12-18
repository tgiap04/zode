//! Folders a device may not open anything in: one in Restricted Mode, and one
//! that is a single file.

use collections::HashSet;
use fs::FakeFs;
use gpui::VisualTestContext;
use project::{
    Project,
    trusted_worktrees::{DbTrustedPaths, PathTrust, TrustedWorktrees},
};
use remote_relay_protocol::error_code;
use serde_json::json;
use workspace::MultiWorkspace;

use super::{
    open_requests::{add_terminal_panels, agent_open, agent_tabs, open_toasts, terminal_open},
    session_requests::{Folder, greeted, only_error, request_errors, window, worktree_id_of},
    *,
};

#[gpui::test]
async fn a_folder_in_restricted_mode_is_unsupported_until_it_is_trusted(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    // Tracked from now on, so the open folder has not been judged yet.
    cx.update(|_, cx| project::trusted_worktrees::init(DbTrustedPaths::default(), cx));
    add_terminal_panels(&workspaces, cx);
    let wanted = worktree_id_of(&workspaces[0], cx);
    let marked_restricted = |cx: &mut VisualTestContext| {
        workspaces[0].update(cx, |workspace, cx| {
            let store = workspace.project().read(cx).worktree_store();
            TrustedWorktrees::try_get_global(cx)
                .expect("trust is tracked")
                .read(cx)
                .has_restricted_worktrees(&store, cx)
        })
    };
    assert!(!marked_restricted(cx), "nobody has judged the folder yet");

    for (request_id, control) in [
        (1, terminal_open(1, &wanted)),
        (2, agent_open(2, &wanted, "claude")),
    ] {
        connected.send(&browser, &control);
        cx.run_until_parked();
        assert_eq!(
            only_error(&connected.controls(&browser)),
            (crate::session_router::UNSUPPORTED, request_id)
        );
    }
    assert!(agent_tabs(&workspaces[0], cx).is_empty());
    assert_eq!(open_toasts(&workspaces[0], cx), 0);
    assert!(
        !marked_restricted(cx),
        "a device asking does not judge the folder on the computer"
    );

    workspaces[0].update(cx, |workspace, cx| {
        let store = workspace.project().read(cx).worktree_store();
        let id = store
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .expect("a folder");
        let id = id.read(cx).id();
        TrustedWorktrees::try_get_global(cx)
            .expect("trust is tracked")
            .update(cx, |trust, cx| {
                trust.trust(&store, HashSet::from_iter([PathTrust::Worktree(id)]), cx)
            });
    });
    connected.send(&browser, &agent_open(3, &wanted, "claude"));
    cx.run_until_parked();
    assert!(request_errors(&connected.controls(&browser)).is_empty());
    assert_eq!(agent_tabs(&workspaces[0], cx).len(), 1);
}

#[gpui::test]
async fn a_folder_that_is_a_single_file_is_not_found_and_shows_no_notice(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/work", json!({ "notes.md": "hi" })).await;
    cx.update(|cx| {
        editor::init(cx);
        project::DisableAiSettings::register(cx);
    });
    let project = Project::test(fs, [std::path::Path::new("/work/notes.md")], cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
    cx.run_until_parked();
    add_terminal_panels(std::slice::from_ref(&workspace), cx);
    let wanted = worktree_id_of(&workspace, cx);

    for (request_id, control) in [
        (1, terminal_open(1, &wanted)),
        (2, agent_open(2, &wanted, "claude")),
    ] {
        connected.send(&browser, &control);
        cx.run_until_parked();
        assert_eq!(
            only_error(&connected.controls(&browser)),
            (error_code::NOT_FOUND, request_id)
        );
    }
    assert!(agent_tabs(&workspace, cx).is_empty());
    assert_eq!(open_toasts(&workspace, cx), 0);
}
