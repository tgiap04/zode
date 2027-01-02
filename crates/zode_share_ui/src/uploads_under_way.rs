//! Uploads that have left and whose answer has not come, written down so that
//! quitting in between is not silent: the server may then hold a link that
//! nobody has the key of. Nothing about the content or the link is kept.

use std::cell::RefCell;

use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, AsyncApp};
use i18n::t;
use util::ResultExt as _;
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::links_notice;

const NAMESPACE: &str = "share-uploads-under-way";

/// Says at the start what an earlier run left unanswered, once.
pub fn init(cx: &mut App) {
    let store = KeyValueStore::global(cx);
    let left = store.scoped(NAMESPACE).keys().log_err().unwrap_or_default();
    if left.is_empty() {
        return;
    }
    // Read before anything can be uploaded by this run, so these are never its own.
    let left = RefCell::new(Some(left));
    cx.observe_new(move |workspace: &mut Workspace, window, cx| {
        // Without a window there is nobody to tell.
        if window.is_none() {
            return;
        }
        let Some(left) = left.borrow_mut().take() else {
            return;
        };
        struct ShareUploadInterrupted;
        let toast = links_notice(
            NotificationId::unique::<ShareUploadInterrupted>(),
            t(
                "Zode closed while a share link was being created, so the link may exist. Delete it in Manage Shared Links.",
            ),
            cx.weak_entity(),
        );
        workspace.show_toast(toast, cx);
        let store = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            for key in left {
                store.scoped(NAMESPACE).delete(key).await.log_err();
            }
        })
        .detach();
    })
    .detach();
}

/// One upload, from before it leaves until its outcome has been dealt with.
pub(crate) struct UploadUnderWay {
    store: KeyValueStore,
    key: String,
}

impl UploadUnderWay {
    pub(crate) async fn note(cx: &mut AsyncApp) -> Self {
        let store = cx.update(|cx| KeyValueStore::global(cx));
        let key = uuid::Uuid::new_v4().to_string();
        // Failing to write it costs a warning after a crash, not the link.
        store
            .scoped(NAMESPACE)
            .write(key.clone(), String::new())
            .await
            .log_err();
        Self { store, key }
    }

    pub(crate) async fn settled(self) {
        self.store
            .scoped(NAMESPACE)
            .delete(self.key)
            .await
            .log_err();
    }
}
