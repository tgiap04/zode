//! The keys and cookies the user saves for an agent. They go to the system's
//! credential store, never into a setting, the saved numbers or a log. A dev
//! build is the exception the whole app makes: there the "credential store" is
//! the plain JSON file `development_credentials` in Zode's config folder.
//!
//! A note in the key-value store says which secrets were saved and under what
//! names, so that the credential store, which may raise a prompt or not be
//! there at all, is opened for those alone and never to find what to delete.
//! What it gave is held until it is saved or deleted anew, or its agent is
//! switched off.

use i18n::mark;
use std::sync::{Arc, atomic::Ordering};

use anyhow::{Result, anyhow};
use credentials_provider::CredentialsProvider;
use db::kvp::KeyValueStore;
use gpui::{App, AsyncApp};
use zeroize::Zeroizing;
use zode_credentials_provider::ZodeCredentialsProvider;
use zode_env_vars::ZODE_STATELESS;

use crate::{
    usage_parts::READS_THIS_MACHINE,
    usage_secret_changes::{delete_now, write_now},
    usage_secret_entries as entries,
    usage_secret_note::{self as note, Entry},
    usage_secret_slots::{Held, Id, hold, in_turn, slot},
};

pub(crate) use crate::usage_secret_slots::ask_again;
#[cfg(test)]
pub(crate) use crate::usage_secret_slots::forget_held;

pub(crate) type Secret = Zeroizing<String>;

pub(crate) const API_KEY: &str = "api-key";
pub(crate) const COOKIE: &str = "cookie";

/// What is saved of one secret, told without opening the credential store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretState {
    NotSaved,
    Saved,
    /// Deleted by the user and no longer used, but the credential store would
    /// not let it go. Deleting again tries again.
    NotRemoved,
    /// Saved, while one it replaced is still in the credential store. Saving
    /// or deleting again tries again.
    SavedOldKept,
}

#[derive(Clone)]
pub(crate) struct Stores {
    pub(crate) keychain: Arc<dyn CredentialsProvider>,
    pub(crate) notes: KeyValueStore,
    /// Whether what is noted is still there once Zode closes. With no database
    /// file, asked for so or because none could be opened, it is not.
    pub(crate) notes_last: bool,
}

/// A test's way of saying that no database file is in use.
#[cfg(test)]
pub(crate) struct NoDatabaseFile;

#[cfg(test)]
impl gpui::Global for NoDatabaseFile {}

/// The system's credential store and Zode's notes, or none where a test gave
/// none: a test build never opens the system's.
pub(crate) fn stores(cx: &App) -> Option<Stores> {
    if READS_THIS_MACHINE {
        return Some(Stores {
            keychain: zode_credentials_provider::global(cx),
            notes: KeyValueStore::global(cx),
            notes_last: !*ZODE_STATELESS && !db::ALL_FILE_DB_FAILED.load(Ordering::Acquire),
        });
    }
    #[cfg(test)]
    let notes_last = !cx.has_global::<NoDatabaseFile>();
    #[cfg(not(test))]
    let notes_last = true;
    Some(Stores {
        keychain: cx.try_global::<ZodeCredentialsProvider>()?.0.clone(),
        notes: KeyValueStore::from_app_db(cx.try_global::<db::AppDatabase>()?),
        notes_last,
    })
}

pub(crate) async fn read(
    agent: &'static str,
    name: &'static str,
    cx: &AsyncApp,
) -> Result<Option<Secret>> {
    let id = Id { agent, name };
    in_turn(id, cx, async move |cx| read_now(id, cx).await).await
}

async fn read_now(id: Id, cx: &mut AsyncApp) -> Result<Option<Secret>> {
    let Some(stores) = cx.update(|cx| stores(cx)) else {
        return Ok(None);
    };
    let noted = note::read(&stores.notes, id).inspect_err(|error| {
        log::warn!(
            "agent usage: what was saved of {} is unknown: {error:#}",
            id.agent
        )
    })?;
    let Some(current) = noted.current else {
        hold(id, Held::Unread, cx);
        return Ok(None);
    };
    let held = cx.update(|cx| match &slot(id, cx).held {
        // Another process of this channel may have saved since.
        Held::Value { generation, value } if *generation == current.generation => {
            Some(Ok(Some(value.clone())))
        }
        Held::Unread | Held::Value { .. } => None,
        Held::Refused => Some(Err(anyhow!(mark(
            "the credential store did not give it before"
        )))),
    });
    if let Some(held) = held {
        return held;
    }
    match entries::read(stores.keychain.as_ref(), id, &current, cx).await {
        Ok(value) => {
            hold_value(id, current, value.clone(), cx);
            Ok(Some(value))
        }
        Err(error) => {
            log::warn!(
                "agent usage: the saved {} of {} could not be read: {error:#}",
                id.name,
                id.agent
            );
            hold(id, Held::Refused, cx);
            Err(error)
        }
    }
}

pub(crate) fn hold_value(id: Id, entry: Entry, value: Secret, cx: &mut AsyncApp) {
    let held = Held::Value {
        generation: entry.generation,
        value,
    };
    hold(id, held, cx);
}

/// Saves `value`. Where this fails, what was saved before stays as it was.
pub(crate) async fn write(
    agent: &'static str,
    name: &'static str,
    value: &str,
    cx: &AsyncApp,
) -> Result<()> {
    let id = Id { agent, name };
    let value = Secret::new(value.to_string());
    in_turn(id, cx, async move |cx| write_now(id, &value, cx).await).await
}

/// Deletes a secret; deleting what is not saved is no error. Nothing is read
/// from the credential store for it, so a prompt left unanswered cannot pass
/// for a secret already gone. Where the store will not let it go it is no
/// longer used all the same, and this says so.
pub(crate) async fn delete(agent: &'static str, name: &'static str, cx: &AsyncApp) -> Result<()> {
    let id = Id { agent, name };
    in_turn(id, cx, async move |cx| delete_now(id, cx).await).await
}

pub(crate) fn state(agent: &'static str, name: &'static str, cx: &App) -> Result<SecretState> {
    let Some(stores) = stores(cx) else {
        return Ok(SecretState::NotSaved);
    };
    let note = note::read(&stores.notes, Id { agent, name })?;
    Ok(match (note.current, note.stale.is_empty()) {
        (Some(_), true) => SecretState::Saved,
        (Some(_), false) => SecretState::SavedOldKept,
        (None, true) => SecretState::NotSaved,
        (None, false) => SecretState::NotRemoved,
    })
}

/// Drops the copies of `agent`'s secrets held in memory, once what was asked
/// of each before is done. The next read asks the credential store again.
pub(crate) fn forget(agent: &'static str, cx: &mut App) {
    for name in [API_KEY, COOKIE] {
        let id = Id { agent, name };
        cx.spawn(async move |cx| {
            let dropped = in_turn(id, cx, async move |cx| {
                cx.update(|cx| {
                    let slot = slot(id, cx);
                    if matches!(slot.held, Held::Value { .. }) {
                        slot.held = Held::Unread;
                    }
                });
                Ok(())
            })
            .await;
            if let Err(error) = dropped {
                log::warn!("agent usage: a held secret was not dropped: {error:#}");
            }
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "usage_secrets_tests.rs"]
mod tests;
