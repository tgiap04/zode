//! The note of which secrets were saved and where: the random name and the
//! number of parts of each one's entries, never a value or anything made from
//! one. Each release channel keeps its own notes, so each has its own entries,
//! and whatever may lie in the credential store is named here before it is
//! written and struck out only once it is deleted.

use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use i18n::mark;
use serde::{Deserialize, Serialize};

use crate::{usage_secret_entries::MAX_PARTS, usage_secret_slots::Id};

/// The entries of one saved value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) generation: String,
    pub(crate) count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    /// What is read; none once the user deletes.
    pub(crate) current: Option<Entry>,
    /// Entries that may lie in the credential store and are to be deleted.
    #[serde(default)]
    pub(crate) stale: Vec<Entry>,
}

fn key(id: Id) -> String {
    format!("agent-usage-secret/{}/{}", id.agent, id.name)
}

pub(crate) fn read(notes: &KeyValueStore, id: Id) -> Result<Note> {
    let Some(written) = notes.read_kvp(&key(id))? else {
        return Ok(Note::default());
    };
    parse(&written)
}

/// The note a save goes on from. One that is there and cannot be made out, as a
/// later version's may be, is replaced, or nothing could ever be saved again.
/// One the database does not give is still an error.
pub(crate) fn read_to_replace(notes: &KeyValueStore, id: Id) -> Result<Note> {
    let Some(written) = notes.read_kvp(&key(id))? else {
        return Ok(Note::default());
    };
    Ok(parse(&written).unwrap_or_else(|error| {
        log::warn!(
            "agent usage: {error:#} for {}; it is replaced, and what it named may stay in the \
             system's credential store",
            id.agent
        );
        Note::default()
    }))
}

fn parse(written: &str) -> Result<Note> {
    let note: Note =
        serde_json::from_str(written).context(mark("the note of what was saved is unreadable"))?;
    let counted = |entry: &Entry| (1..=MAX_PARTS).contains(&entry.count);
    ensure!(
        note.current.iter().chain(&note.stale).all(counted),
        mark("the note of what was saved is unreadable")
    );
    Ok(note)
}

pub(crate) async fn write(notes: &KeyValueStore, id: Id, note: &Note) -> Result<()> {
    if *note == Note::default() {
        return notes.delete_kvp(key(id)).await;
    }
    notes.write_kvp(key(id), serde_json::to_string(note)?).await
}
