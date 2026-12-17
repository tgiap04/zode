//! What the screen says when a paired device opens a terminal or an agent tab
//! in one of its folders.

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

/// What this screen says when a device opens something in `project`.
pub(crate) fn open_toast(device_name: &str, what: &str, project: &str) -> String {
    let device_name = toast_device_name(device_name);
    let project = clip(project, MAX_TOAST_PROJECT_CHARS);
    format!("{device_name} opened {what} in {project}")
}

/// Tells the workspace `root` is open in, and the one in front of its window if
/// that is another, that a device opened something there.
pub(crate) fn tell_the_screen(root: &OpenRoot, message: String, cx: &mut AsyncApp) {
    let toast_number = NEXT_TOAST_NUMBER.fetch_add(1, Ordering::Relaxed);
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
                    let id = NotificationId::composite::<OpenedToast>(("opened", toast_number));
                    workspace.show_toast(Toast::new(id, message.clone()).autohide(), cx);
                });
            }
        })
        .log_err();
}
