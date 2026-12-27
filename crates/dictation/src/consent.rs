//! Remembering where the user agreed to have their speech go.

use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Task};
use util::ResultExt as _;

pub trait ConsentStore {
    fn is_given(&self, destination: &str, cx: &App) -> bool;

    fn give(&self, destination: String, cx: &mut App) -> Task<()>;
}

pub(crate) struct StoredConsent;

fn key(destination: &str) -> String {
    format!("dictation-consent:{destination}")
}

impl ConsentStore for StoredConsent {
    fn is_given(&self, destination: &str, cx: &App) -> bool {
        KeyValueStore::global(cx)
            .read_kvp(&key(destination))
            .log_err()
            .flatten()
            .is_some()
    }

    fn give(&self, destination: String, cx: &mut App) -> Task<()> {
        let store = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            store
                .write_kvp(key(&destination), "1".to_string())
                .await
                .log_err();
        })
    }
}
