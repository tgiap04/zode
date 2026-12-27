//! What a worktree's folder takes on disk, counted only when asked for.

use std::cell::RefCell;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use fs::Fs;
use futures::channel::oneshot;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, AsyncWindowContext, SharedString, WeakEntity};
use i18n::{t, tr};
use util::ResultExt as _;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderSize {
    pub(crate) bytes: u64,
    /// Something in the folder could not be read, so there is more.
    pub(crate) partial: bool,
}

impl FolderSize {
    pub(crate) fn label(self) -> String {
        let size = util::size::format_file_size(self.bytes, false);
        if self.partial {
            tr!("at least {size}", size)
        } else {
            size
        }
    }
}

/// The bytes of the files under `folder`. Links are not followed, and a `.git`
/// directory is left out: its objects are shared by every worktree.
pub(crate) async fn folder_size(fs: Arc<dyn Fs>, folder: PathBuf) -> FolderSize {
    let mut size = FolderSize::default();
    let mut folders = vec![folder];
    while let Some(folder) = folders.pop() {
        let Some(mut entries) = fs.read_dir(&folder).await.log_err() else {
            size.partial = true;
            continue;
        };
        while let Some(entry) = entries.next().await {
            let Some(path) = entry.log_err() else {
                size.partial = true;
                continue;
            };
            match fs.metadata(&path).await {
                Ok(Some(metadata)) if metadata.is_symlink => {}
                Ok(Some(metadata)) if metadata.is_dir => {
                    if path.file_name().is_none_or(|name| name != ".git") {
                        folders.push(path);
                    }
                }
                Ok(Some(metadata)) => size.bytes = size.bytes.saturating_add(metadata.len),
                // Gone since it was listed.
                Ok(None) => {}
                Err(error) => {
                    log::debug!("not counting {}: {error:#}", path.display());
                    size.partial = true;
                }
            }
        }
    }
    size
}

/// Measures `folders` off the main thread, with a notice that can call it off.
/// `None` when it was.
pub(crate) async fn measure(
    workspace: &WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    folders: Vec<PathBuf>,
    what: SharedString,
    cx: &mut AsyncWindowContext,
) -> Option<Vec<FolderSize>> {
    struct Measuring;
    let id = NotificationId::composite::<Measuring>(what.clone());
    let (call_off, called_off) = oneshot::channel::<()>();
    let call_off = RefCell::new(Some(call_off));
    workspace
        .update(cx, |workspace, cx| {
            let toast = Toast::new(id.clone(), tr!("Measuring {what}\u{2026}", what)).on_click(
                t("Cancel"),
                move |_, _| {
                    if let Some(call_off) = call_off.borrow_mut().take() {
                        call_off.send(()).ok();
                    }
                },
            );
            workspace.show_toast(toast, cx);
        })
        .log_err()?;

    let measuring = cx.background_spawn(async move {
        let mut sizes = Vec::with_capacity(folders.len());
        for folder in folders {
            sizes.push(folder_size(fs.clone(), folder).await);
        }
        sizes
    });
    // The notice going away by itself does not call anything off.
    let called_off = async move {
        if called_off.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let sizes = unless(called_off, measuring).await;
    workspace
        .update(cx, |workspace, cx| workspace.dismiss_toast(&id, cx))
        .log_err();
    sizes
}

/// The outcome of `work`, which is dropped when `called_off` comes first.
async fn unless<T>(
    called_off: impl Future<Output = ()>,
    work: impl Future<Output = T>,
) -> Option<T> {
    let called_off = called_off.fuse();
    let work = work.fuse();
    futures::pin_mut!(called_off, work);
    futures::select_biased! {
        () = called_off => None,
        outcome = work => Some(outcome),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;
    use util::path;

    #[gpui::test]
    async fn files_are_counted_without_links_or_shared_objects(cx: &mut TestAppContext) {
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/tree"),
            json!({
                "a": "12345",
                "deep": { "er": { "b": "123" } },
                ".git": { "objects": { "pack": "a great many bytes of history" } },
                "submodule": { ".git": "gitdir: x" },
            }),
        )
        .await;
        fs.insert_tree(path!("/outside"), json!({ "big": "0123456789" }))
            .await;
        fs.create_symlink(path!("/tree/link").as_ref(), path!("/outside").into())
            .await
            .expect("a link");

        let size = folder_size(fs.clone(), path!("/tree").into()).await;
        assert_eq!(
            size,
            FolderSize {
                bytes: 5 + 3 + 9,
                partial: false
            }
        );
        let missing = folder_size(fs, path!("/nothing").into()).await;
        assert!(missing.partial);
        assert_eq!(missing.label(), "at least 0B");
    }

    #[gpui::test]
    async fn calling_it_off_drops_the_work(_cx: &mut TestAppContext) {
        assert_eq!(unless(async {}, async { 1 }).await, None);
        assert_eq!(unless(std::future::pending(), async { 1 }).await, Some(1));
    }
}
