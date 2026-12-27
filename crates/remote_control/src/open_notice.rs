//! What the screen says when a paired device opens a terminal or an agent tab
//! in one of its folders, or changes something there.

use i18n::tr;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{AnyWindowHandle, AsyncApp};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Toast, notifications::NotificationId};

use crate::session_history::{OpenRoot, clip, toast_device_name};

/// The most characters of a folder's name that go into the notice on this
/// screen.
const MAX_TOAST_PROJECT_CHARS: usize = 60;

/// Identifies the notices a device opening something puts on screen, each with
/// a number of its own so a second does not replace the first unread.
pub(crate) struct OpenedToast;

static NEXT_TOAST_NUMBER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(crate) enum Opened {
    Terminal,
    Agent,
}

/// What this screen says when a device opens something in `project`.
pub(crate) fn open_toast(device_name: &str, what: Opened, project: &str) -> String {
    let device_name = toast_device_name(device_name);
    let project = clip(project, MAX_TOAST_PROJECT_CHARS);
    match what {
        Opened::Terminal => tr!(
            "{device_name} opened a terminal in {project}",
            device_name,
            project
        ),
        Opened::Agent => tr!(
            "{device_name} opened an agent in {project}",
            device_name,
            project
        ),
    }
}

/// Identifies the notices a device changing something puts on screen: one for
/// each kind of change in each folder, so staging file after file shows one
/// notice and not a pile, and does not hide that something was merged.
pub(crate) struct ChangedToast;

/// What this screen says when a device did `what`, "committed" say, in
/// `project`.
pub(crate) fn change_toast(device_name: &str, what: &str, project: &str) -> String {
    let device_name = toast_device_name(device_name);
    let what = clip(what, MAX_TOAST_PROJECT_CHARS);
    let project = clip(project, MAX_TOAST_PROJECT_CHARS);
    tr!(
        "{device_name} {what} in {project}",
        device_name,
        what,
        project
    )
}

/// Tells the workspace `root` is open in, and the one in front of its window if
/// that is another, that a device opened something there.
pub(crate) fn tell_the_screen(root: &OpenRoot, message: String, cx: &mut AsyncApp) {
    let toast_number = NEXT_TOAST_NUMBER.fetch_add(1, Ordering::Relaxed);
    let id = NotificationId::composite::<OpenedToast>(("opened", toast_number));
    show(root, id, message, cx);
}

/// As [`tell_the_screen`], for a change of `kind`.
pub(crate) fn tell_of_a_change(
    root: &OpenRoot,
    kind: &'static str,
    message: String,
    cx: &mut AsyncApp,
) {
    let id = NotificationId::composite::<ChangedToast>((kind, root.scope.worktree_id.to_proto()));
    show(root, id, message, cx);
}

fn show(root: &OpenRoot, id: NotificationId, message: String, cx: &mut AsyncApp) {
    let workspace = root.workspace.clone();
    AnyWindowHandle::from(root.window)
        .update(cx, |window_root, _, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let in_front = window_root
                .downcast::<MultiWorkspace>()
                .ok()
                .map(|multi_workspace| multi_workspace.read(cx).workspace().clone())
                .filter(|in_front| *in_front != workspace);
            for shown_on in std::iter::once(workspace).chain(in_front) {
                shown_on.update(cx, |workspace, cx| {
                    workspace.show_toast(Toast::new(id.clone(), message.clone()).autohide(), cx);
                });
            }
        })
        .log_err();
}
