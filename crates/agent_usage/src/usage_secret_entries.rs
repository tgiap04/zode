//! How one secret lies in the credential store. Windows Credential Manager
//! refuses an entry over 2560 bytes, which a browser's cookie header can pass,
//! so a secret is cut into parts, with one entry more that checks them. Every
//! save names them all anew, so what is read is the whole of one value, and
//! the names are known without reading anything (see `usage_secret_note`).

use anyhow::{Context as _, Result, anyhow};
use credentials_provider::CredentialsProvider;
use gpui::AsyncApp;
use i18n::mark;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{usage_secret_note::Entry, usage_secret_slots::Id, usage_secrets::Secret};

const PART_BYTES: usize = 2048;
pub(crate) const MAX_PARTS: usize = 16;
pub(crate) const MAX_BYTES: usize = PART_BYTES * MAX_PARTS;

#[derive(Serialize, Deserialize)]
struct Head {
    /// Refuses parts that are not the ones written.
    digest: String,
}

fn entry_url(id: Id, entry: &Entry) -> String {
    format!(
        "zode-agent-usage://{}/{}/{}",
        id.agent, id.name, entry.generation
    )
}

fn part_url(id: Id, entry: &Entry, part: usize) -> String {
    format!("{}/{part}", entry_url(id, entry))
}

fn head_url(id: Id, entry: &Entry) -> String {
    format!("{}/head", entry_url(id, entry))
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Names for the entries `value` will be saved in.
pub(crate) fn name_for(value: &Secret) -> Entry {
    Entry {
        generation: uuid::Uuid::new_v4().simple().to_string(),
        count: value.len().div_ceil(PART_BYTES),
    }
}

async fn given(
    keychain: &dyn CredentialsProvider,
    url: &str,
    cx: &AsyncApp,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
    Ok(keychain
        .read_credentials(url, cx)
        .await?
        .map(|(_, bytes)| Zeroizing::new(bytes)))
}

/// The secret, or an error for anything less than the whole of what was saved.
pub(crate) async fn read(
    keychain: &dyn CredentialsProvider,
    id: Id,
    entry: &Entry,
    cx: &AsyncApp,
) -> Result<Secret> {
    let head = given(keychain, &head_url(id, entry), cx)
        .await?
        .context(mark("the credential store did not give what was saved"))?;
    let head: Head = serde_json::from_slice(&head)
        .context(mark("what checks the saved secret is unreadable"))?;
    // Sized at once, so that no copy is left behind by growing.
    let mut bytes = Zeroizing::new(Vec::with_capacity(entry.count * PART_BYTES));
    for part in 1..=entry.count {
        let next = given(keychain, &part_url(id, entry, part), cx)
            .await?
            .context(mark("a part of the saved secret is missing"))?;
        if next.len() > PART_BYTES {
            return Err(anyhow!(mark(
                "a part of the saved secret is not what was saved"
            )));
        }
        bytes.extend_from_slice(&next);
    }
    if digest(&bytes) != head.digest {
        return Err(anyhow!(mark("the saved secret is not what was saved")));
    }
    // The error of a conversion would hold the bytes, so it is not passed on.
    let text =
        std::str::from_utf8(&bytes).map_err(|_| anyhow!(mark("the saved secret is not text")))?;
    Ok(Zeroizing::new(text.to_string()))
}

pub(crate) async fn write(
    keychain: &dyn CredentialsProvider,
    id: Id,
    entry: &Entry,
    value: &Secret,
    cx: &AsyncApp,
) -> Result<()> {
    for (index, part) in value.as_bytes().chunks(PART_BYTES).enumerate() {
        let url = part_url(id, entry, index + 1);
        keychain.write_credentials(&url, id.name, part, cx).await?;
    }
    let head = serde_json::to_vec(&Head {
        digest: digest(value.as_bytes()),
    })?;
    keychain
        .write_credentials(&head_url(id, entry), id.name, &head, cx)
        .await
}

/// Deletes everything `entry` names, going on past one that will not go. An
/// entry that was never written counts as deleted.
pub(crate) async fn remove(
    keychain: &dyn CredentialsProvider,
    id: Id,
    entry: &Entry,
    cx: &AsyncApp,
) -> Result<()> {
    let mut kept = Ok(());
    let parts = (1..=entry.count).map(|part| part_url(id, entry, part));
    for url in parts.chain([head_url(id, entry)]) {
        let deleted = keychain.delete_credentials(&url, cx).await;
        kept = kept.and(deleted);
    }
    kept
}
