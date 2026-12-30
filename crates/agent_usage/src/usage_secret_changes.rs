//! Saving and deleting a secret, in an order that leaves nothing in the
//! credential store that Zode's note does not name, wherever it is cut off.
//!
//! The processes of one release channel share the note. Each change of it is
//! made under a file lock that is not held while the store is asked, which may
//! wait for the user.

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use agent_toolkit::store;
use anyhow::{Context as _, Result, anyhow};
use gpui::{App, AppContext as _, AsyncApp};
use i18n::{Message, mark, tr_message};

use crate::{
    usage_parts::READS_THIS_MACHINE,
    usage_secret_entries as entries,
    usage_secret_note::{self as note, Entry, Note},
    usage_secret_slots::{Held, Id, hold, slot},
    usage_secrets::{Secret, Stores, hold_value, stores},
};

/// Where a test's locks are, so that it takes none of the user's.
#[cfg(test)]
struct TestLocks(tempfile::TempDir);

#[cfg(test)]
impl gpui::Global for TestLocks {}

#[cfg(test)]
impl Default for TestLocks {
    fn default() -> Self {
        Self(tempfile::tempdir().expect("a temporary directory"))
    }
}

#[cfg(test)]
fn stand_in_directory(cx: &mut App) -> Option<PathBuf> {
    Some(cx.default_global::<TestLocks>().0.path().to_path_buf())
}

/// A build for other crates' tests shares its stand-ins with no process.
#[cfg(not(test))]
fn stand_in_directory(_: &mut App) -> Option<PathBuf> {
    None
}

/// The locks the processes of one release channel share, as they share the note
/// and the entries it names, in the directory of the database that holds it.
pub(crate) struct Locks(Option<PathBuf>);

impl Locks {
    pub(crate) fn of_the_channel(cx: &mut App) -> Self {
        Self(if READS_THIS_MACHINE {
            let database = db::db_path(paths::database_dir(), *db::RELEASE_CHANNEL);
            database.parent().map(Path::to_path_buf)
        } else {
            stand_in_directory(cx)
        })
    }

    pub(crate) fn note_file(&self) -> Option<PathBuf> {
        self.0
            .as_ref()
            .map(|directory| directory.join("agent_usage_secrets.lock"))
    }

    fn writing_file(&self, id: Id) -> Option<PathBuf> {
        let name = format!("agent_usage_secret-{}-{}.writing", id.agent, id.name);
        self.0.as_ref().map(|directory| directory.join(name))
    }

    /// To be held from reading the note to writing it, and over nothing that
    /// may ask the user.
    async fn note(&self, cx: &AsyncApp) -> Result<Option<File>> {
        let Some(path) = self.note_file() else {
            return Ok(None);
        };
        cx.background_spawn(async move { store::lock(&path).map(Some) })
            .await
    }

    /// Says until dropped that a save of `id` is under way. The store may ask
    /// the user meanwhile and nobody waits for this: it is shared, and only
    /// ever tried for. Taken after [`Self::note`], which made the directory.
    async fn writing(&self, id: Id, cx: &AsyncApp) -> Result<Option<File>> {
        let Some(path) = self.writing_file(id) else {
            return Ok(None);
        };
        cx.background_spawn(async move {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)?;
            file.lock_shared()?;
            Ok(Some(file))
        })
        .await
    }

    /// Whether no process is saving `id`. Asked under [`Self::note`], so that
    /// none begins before the answer is used.
    async fn nobody_writes(&self, id: Id, cx: &AsyncApp) -> Result<bool> {
        let Some(path) = self.writing_file(id) else {
            return Ok(true);
        };
        cx.background_spawn(async move { Ok(store::try_lock(&path)?.is_some()) })
            .await
    }
}

/// Deletes `retired`, which the caller took out of use itself, and, while no
/// save of `id` is under way, whatever else the note names as to be deleted;
/// another's entries could be among that until then. Strikes out of the note
/// what went. An error where anything is left.
async fn sweep(
    stores: &Stores,
    locks: &Locks,
    id: Id,
    mut retired: Vec<Entry>,
    cx: &mut AsyncApp,
) -> Result<()> {
    {
        let _locked = locks.note(cx).await?;
        if locks.nobody_writes(id, cx).await? {
            for entry in note::read_to_replace(&stores.notes, id)?.stale {
                if !retired.contains(&entry) {
                    retired.push(entry);
                }
            }
        }
    }
    if retired.is_empty() {
        return Ok(());
    }
    let mut kept = Ok(());
    let mut left = Vec::new();
    for entry in &retired {
        if let Err(error) = entries::remove(stores.keychain.as_ref(), id, entry, cx).await {
            left.push(entry.clone());
            kept = kept.and(Err(error));
        }
    }
    let noted = async {
        let _locked = locks.note(cx).await?;
        let mut note = note::read_to_replace(&stores.notes, id)?;
        // Still current where the delete that retired it could not note so.
        if note
            .current
            .as_ref()
            .is_some_and(|current| retired.contains(current))
        {
            note.current = None;
        }
        note.stale.retain(|entry| !retired.contains(entry));
        note.stale.extend(left);
        note::write(&stores.notes, id, &note).await
    }
    .await;
    kept.and(noted)
}

pub(crate) async fn write_now(id: Id, value: &Secret, cx: &mut AsyncApp) -> Result<()> {
    const UNSAVED: &str = mark("the value could not be saved to the system's credential store");
    const UNNOTED: &str = mark("the value could not be noted as saved");
    let Some(stores) = cx.update(|cx| stores(cx)) else {
        return Err(anyhow!(mark("there is no credential store to save to")));
    };
    // The note alone says where the value lies, so without it nothing is written.
    if !stores.notes_last {
        return Err(anyhow!(mark(
            "Zode has no database file to note it in, so nothing was saved"
        )));
    }
    if value.is_empty() || value.len() > entries::MAX_BYTES {
        return Err(anyhow!(mark("the value is empty or too long to save")));
    }
    // A person asked, so a refusal before holds no read back any more.
    cx.update(|cx| {
        let slot = slot(id, cx);
        if matches!(slot.held, Held::Refused) {
            slot.held = Held::Unread;
        }
    });
    let locks = cx.update(|cx| Locks::of_the_channel(cx));
    let entry = entries::name_for(value);
    // Noted before anything is written, so that whatever a failure or a crash
    // leaves can still be deleted.
    let writing = {
        let _locked = locks.note(cx).await.context(UNNOTED)?;
        let writing = locks.writing(id, cx).await.context(UNNOTED)?;
        let mut note = note::read_to_replace(&stores.notes, id)?;
        note.stale.push(entry.clone());
        note::write(&stores.notes, id, &note)
            .await
            .context(UNNOTED)?;
        writing
    };
    if let Err(error) = entries::write(stores.keychain.as_ref(), id, &entry, value, cx).await {
        drop(writing);
        if let Err(error) = sweep(&stores, &locks, id, vec![entry], cx).await {
            log::warn!("agent usage: parts of an unsaved secret were left: {error:#}");
        }
        return Err(error.context(UNSAVED));
    }
    // One write swaps the new value in and the old one out. The note is read
    // again: another process may have saved or deleted meanwhile.
    let swapped = async {
        let _locked = locks.note(cx).await?;
        let mut note = note::read_to_replace(&stores.notes, id)?;
        note.stale.retain(|other| *other != entry);
        let replaced = note.current.replace(entry.clone());
        note.stale.extend(replaced.clone());
        note::write(&stores.notes, id, &note).await?;
        anyhow::Ok(replaced)
    }
    .await;
    drop(writing);
    let replaced = match swapped {
        Ok(replaced) => replaced,
        Err(error) => {
            // The note as it was still names the new entries as to be deleted.
            if let Err(error) = entries::remove(stores.keychain.as_ref(), id, &entry, cx).await {
                log::warn!("agent usage: an unused secret was left saved: {error:#}");
            }
            return Err(error.context(UNNOTED));
        }
    };
    hold_value(id, entry, value.clone(), cx);
    let replaced = replaced.into_iter().collect();
    if let Err(error) = sweep(&stores, &locks, id, replaced, cx).await {
        log::warn!("agent usage: an old secret was left saved: {error:#}");
    }
    Ok(())
}

pub(crate) async fn delete_now(id: Id, cx: &mut AsyncApp) -> Result<()> {
    const UNKNOWN: &str = mark("what was saved is unknown, so nothing could be deleted");
    let Some(stores) = cx.update(|cx| stores(cx)) else {
        return Ok(());
    };
    let locks = cx.update(|cx| Locks::of_the_channel(cx));
    let (retired, disowned) = {
        let _locked = locks.note(cx).await.context(UNKNOWN)?;
        let mut note = note::read(&stores.notes, id).context(UNKNOWN)?;
        hold(id, Held::Unread, cx);
        if note == Note::default() {
            return Ok(());
        }
        let retired: Vec<Entry> = note.current.take().into_iter().collect();
        note.stale.extend(retired.iter().cloned());
        // Before the store is asked, so that what it keeps is used no more.
        (retired, note::write(&stores.notes, id, &note).await)
    };
    if let Err(error) = sweep(&stores, &locks, id, retired, cx).await {
        if let Err(unnoted) = disowned {
            hold(id, Held::Refused, cx);
            return Err(error.context(tr_message!(
                "the secret could not be deleted and is still saved ({error})",
                error = Message::of(&unnoted)
            )));
        }
        return Err(error.context(mark(
            "the secret could not be deleted from the system's credential store; \
             Zode no longer uses it",
        )));
    }
    Ok(())
}
