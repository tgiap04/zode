//! Saving and deleting a secret, in an order that leaves nothing in the
//! credential store that Zode's note does not name, wherever it is cut off.

use anyhow::{Context as _, Result, anyhow};
use gpui::AsyncApp;
use i18n::{Message, mark, tr_message};

use crate::{
    usage_secret_entries as entries,
    usage_secret_note::{self as note, Note},
    usage_secret_slots::{Held, Id, hold, slot},
    usage_secrets::{Secret, Stores, hold_value, stores},
};

/// Deletes what `note` names as to be deleted, and strikes out of it what
/// went. An error where anything is left.
async fn sweep(stores: &Stores, id: Id, note: &mut Note, cx: &mut AsyncApp) -> Result<()> {
    let mut kept = Ok(());
    let mut left = Vec::new();
    for entry in std::mem::take(&mut note.stale) {
        if let Err(error) = entries::remove(stores.keychain.as_ref(), id, &entry, cx).await {
            left.push(entry);
            kept = kept.and(Err(error));
        }
    }
    note.stale = left;
    let noted = note::write(&stores.notes, id, note).await;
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
    let mut note = note::read_to_replace(&stores.notes, id)?;
    let entry = entries::name_for(value);
    // Noted before anything is written, so that whatever a failure or a crash
    // leaves can still be deleted.
    note.stale.push(entry.clone());
    note::write(&stores.notes, id, &note)
        .await
        .context(UNNOTED)?;
    if let Err(error) = entries::write(stores.keychain.as_ref(), id, &entry, value, cx).await {
        if let Err(error) = sweep(&stores, id, &mut note, cx).await {
            log::warn!("agent usage: parts of an unsaved secret were left: {error:#}");
        }
        return Err(error.context(UNSAVED));
    }
    // One write swaps the new value in and the old one out.
    note.stale.retain(|other| *other != entry);
    let replaced = note.current.replace(entry.clone());
    note.stale.extend(replaced);
    if let Err(error) = note::write(&stores.notes, id, &note).await {
        // The note as it was still names the new entries as to be deleted.
        if let Err(error) = entries::remove(stores.keychain.as_ref(), id, &entry, cx).await {
            log::warn!("agent usage: an unused secret was left saved: {error:#}");
        }
        return Err(error.context(UNNOTED));
    }
    hold_value(id, entry, value.clone(), cx);
    if let Err(error) = sweep(&stores, id, &mut note, cx).await {
        log::warn!("agent usage: an old secret was left saved: {error:#}");
    }
    Ok(())
}

pub(crate) async fn delete_now(id: Id, cx: &mut AsyncApp) -> Result<()> {
    let Some(stores) = cx.update(|cx| stores(cx)) else {
        return Ok(());
    };
    let mut note = note::read(&stores.notes, id).context(mark(
        "what was saved is unknown, so nothing could be deleted",
    ))?;
    hold(id, Held::Unread, cx);
    if note == Note::default() {
        return Ok(());
    }
    note.stale.extend(note.current.take());
    // Before the store is asked, so that what it keeps is used no more.
    let disowned = note::write(&stores.notes, id, &note).await;
    if let Err(error) = sweep(&stores, id, &mut note, cx).await {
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
