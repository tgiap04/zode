//! Going to the folder a session of another project ran in, so that what is
//! done with the session is done there and not in the project on screen.

use agent_sessions::SessionSummary;
use gpui::{App, AppContext as _, Entity, Window};
use i18n::{mark, translate};
use util::ResultExt as _;
use workspace::{
    AppState, MultiWorkspace, OpenOptions, Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

/// What refusing to carry on a session whose folder is gone tells the reader.
pub(crate) const FOLDER_GONE: &str = mark("The folder this session ran in is gone");

/// Runs `then` in a workspace that has the folder of `session` open: this one
/// when the session ran inside it, and otherwise one that opening the folder
/// gives, by the rules any folder is opened by.
pub(crate) fn in_folder_of(
    workspace: &Entity<Workspace>,
    session: &SessionSummary,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&Entity<Workspace>, &mut Window, &mut App) + 'static,
) {
    let roots: Vec<_> = workspace
        .read(cx)
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect();
    if session.is_within(&roots) {
        then(workspace, window, cx);
        return;
    }
    let folder = session.cwd.clone();
    let requesting_window = window.window_handle().downcast::<MultiWorkspace>();
    let workspace = workspace.downgrade();
    window
        .spawn(cx, async move |cx| {
            let there = cx
                .background_spawn({
                    let folder = folder.clone();
                    async move { super::actions::directory_exists(&folder) }
                })
                .await;
            // A folder that is gone must not be opened: opening it would make
            // a workspace for an empty path, and the agent would run there.
            if !there {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_notification(
                            NotificationId::named(FOLDER_GONE.into()),
                            cx,
                            |cx| cx.new(|cx| MessageNotification::new(translate(FOLDER_GONE), cx)),
                        );
                    })
                    .log_err();
                return;
            }
            let opening = cx
                .update(|_, cx| {
                    workspace::open_paths(
                        &[folder],
                        AppState::global(cx),
                        OpenOptions {
                            requesting_window,
                            ..OpenOptions::default()
                        },
                        cx,
                    )
                })
                .log_err();
            let Some(opening) = opening else {
                return;
            };
            let opened = match opening.await {
                Ok(opened) => opened,
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| workspace.show_error(&error, cx))
                        .log_err();
                    return;
                }
            };
            let target = opened.workspace;
            opened
                .window
                .update(cx, |_, window, cx| then(&target, window, cx))
                .log_err();
        })
        .detach();
}
