//! What an extension keeps per project: a few short texts in Zode's own
//! database, where neither the extension nor a project can reach them another
//! way.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use extension::ProjectStorageDelegate;
use gpui::{App, Entity};
use parking_lot::Mutex;
use project::Project;
use util::ResultExt as _;

pub(crate) const MAX_KEYS: usize = 1_000;
pub(crate) const MAX_KEY_BYTES: usize = 256;
pub(crate) const MAX_VALUE_BYTES: usize = 64 * 1024;
pub(crate) const MAX_STORAGE_BYTES: usize = 256 * 1024;

fn namespace(extension_id: &str) -> String {
    format!("extension-panels:{extension_id}")
}

/// What a damaged record is kept under, in place of being written over.
fn damaged_key(project_key: &str) -> String {
    format!("damaged:{project_key}")
}

/// The names a project may be kept under, each the machine it is on and one of
/// its folders, in the project's order. Not all of its folders at once: what is
/// kept would be out of reach as soon as a folder is added.
pub(crate) fn project_keys(project: &Entity<Project>, cx: &App) -> Vec<String> {
    let project = project.read(cx);
    let machine = project
        .remote_connection_options(cx)
        .map(|options| remote::remote_connection_identity(&options).stable_key());
    let keys: Vec<String> = project
        .visible_worktrees(cx)
        .map(|worktree| {
            let folder = worktree.read(cx).abs_path();
            serde_json::json!([machine, folder.to_string_lossy()]).to_string()
        })
        .collect();
    if keys.is_empty() {
        return vec![serde_json::json!([machine]).to_string()];
    }
    keys
}

/// Whether the extension keeps something under `project_key`.
pub(crate) fn is_kept(extension_id: &str, project_key: &str, cx: &App) -> bool {
    KeyValueStore::global(cx)
        .scoped(&namespace(extension_id))
        .read(project_key)
        .log_err()
        .flatten()
        .is_some()
}

pub(crate) struct ProjectStorage {
    extension_id: Arc<str>,
    project_key: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    values: BTreeMap<String, String>,
    bytes: usize,
    changed: bool,
    saving: bool,
    /// What was kept could not be read, so nothing may be written over it.
    unreadable: bool,
    /// A record that makes no sense, until it is kept aside.
    damaged: Option<String>,
    /// The extension was removed, and what it kept with it.
    closed: bool,
}

impl ProjectStorage {
    pub(crate) fn load(extension_id: Arc<str>, project_key: String, cx: &App) -> Self {
        let mut state = State::default();
        match KeyValueStore::global(cx)
            .scoped(&namespace(&extension_id))
            .read(&project_key)
        {
            Ok(None) => {}
            Ok(Some(saved)) => match serde_json::from_str::<BTreeMap<String, String>>(&saved) {
                Ok(values) => {
                    state.bytes = values
                        .iter()
                        .map(|(key, value)| key.len() + value.len())
                        .sum();
                    state.values = values;
                }
                Err(error) => {
                    log::error!("what {extension_id} kept for a project is damaged: {error}");
                    state.damaged = Some(saved);
                }
            },
            Err(error) => {
                log::error!("what {extension_id} kept for a project cannot be read: {error:#}");
                state.unreadable = true;
            }
        }
        Self {
            extension_id,
            project_key,
            state: Mutex::new(state),
        }
    }

    /// Whether it is worth reading again, by a new one.
    pub(crate) fn is_unreadable(&self) -> bool {
        self.state.lock().unreadable
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.state.lock().values.is_empty()
    }

    pub(crate) fn close(&self) {
        self.state.lock().closed = true;
    }

    /// Writes what changed. One write runs at a time for a project, so an older
    /// state never lands on a newer one. What could not be written is written
    /// the next time this is called.
    pub(crate) fn save(self: &Arc<Self>, cx: &mut App) {
        {
            let mut state = self.state.lock();
            if state.saving || !state.changed {
                return;
            }
            state.saving = true;
        }
        let storage = self.clone();
        let database = KeyValueStore::global(cx);
        // On the foreground, where removing the extension happens too: a write
        // is then either queued before what it kept is deleted, or not at all.
        cx.spawn(async move |_| {
            let namespace = namespace(&storage.extension_id);
            let database = database.scoped(&namespace);
            while let Some((damaged, text)) = storage.next_to_save() {
                let written = async {
                    if let Some(damaged) = damaged {
                        database
                            .write(damaged_key(&storage.project_key), damaged)
                            .await?;
                        storage.state.lock().damaged = None;
                    }
                    database.write(storage.project_key.clone(), text).await
                };
                let written = written.await.with_context(|| {
                    format!("could not write what {} keeps", storage.extension_id)
                });
                if written.log_err().is_none() {
                    let mut state = storage.state.lock();
                    state.changed = true;
                    state.saving = false;
                    return;
                }
            }
        })
        .detach();
    }

    /// A damaged record to keep aside first, and what to write in its place.
    fn next_to_save(&self) -> Option<(Option<String>, String)> {
        let mut state = self.state.lock();
        if state.closed || !state.changed {
            state.saving = false;
            return None;
        }
        state.changed = false;
        let text = serde_json::to_string(&state.values).log_err();
        state.saving = text.is_some();
        Some((state.damaged.clone(), text?))
    }
}

/// Deletes what the extension kept for every project.
pub(crate) fn delete_all(extension_id: &str, cx: &mut App) {
    let database = KeyValueStore::global(cx);
    let namespace = namespace(extension_id);
    cx.spawn(async move |_| database.scoped(&namespace).delete_all().await.log_err())
        .detach();
}

impl ProjectStorageDelegate for ProjectStorage {
    fn get(&self, key: &str) -> Option<String> {
        self.state.lock().values.get(key).cloned()
    }

    fn set(&self, key: String, value: String) -> Result<()> {
        ensure!(!key.is_empty(), "the key is empty");
        ensure!(
            key.len() <= MAX_KEY_BYTES,
            "the key is longer than {MAX_KEY_BYTES} bytes"
        );
        ensure!(
            value.len() <= MAX_VALUE_BYTES,
            "the value is longer than {MAX_VALUE_BYTES} bytes"
        );
        let mut state = self.state.lock();
        ensure!(
            !state.unreadable,
            "what was kept for this project could not be read, so nothing is written over it"
        );
        let replaced = state.values.get(&key);
        if replaced == Some(&value) {
            return Ok(());
        }
        ensure!(
            replaced.is_some() || state.values.len() < MAX_KEYS,
            "at most {MAX_KEYS} keys are kept for a project"
        );
        let freed = replaced.map_or(0, |replaced| key.len() + replaced.len());
        let bytes = state.bytes.saturating_sub(freed) + key.len() + value.len();
        ensure!(
            bytes <= MAX_STORAGE_BYTES,
            "at most {MAX_STORAGE_BYTES} bytes are kept for a project"
        );
        state.bytes = bytes;
        state.values.insert(key, value);
        state.changed = true;
        Ok(())
    }

    fn remove(&self, key: &str) {
        let mut state = self.state.lock();
        if let Some(value) = state.values.remove(key) {
            state.bytes = state.bytes.saturating_sub(key.len() + value.len());
            state.changed = true;
        }
    }

    fn keys(&self) -> Vec<String> {
        self.state.lock().values.keys().cloned().collect()
    }
}
