//! How one sign-in lies in the credential store. Windows Credential Manager
//! refuses an item over 2560 bytes, which a session with two long tokens
//! passes, so a long one is cut into parts, and the item under the sign-in's
//! own name says which. A short one is that one item, as every one was before.
//!
//! The parts are named after a digest of the whole. A new value therefore
//! never writes over the parts of the one before, which stays whole, and is
//! what is read, until the item under the name is replaced.
//!
//! Parts that nothing names any more and that could not be deleted are noted
//! in an item beside it, which is read to delete them and never to read them.

use anyhow::{Context as _, Result, ensure};
use credentials_provider::CredentialsProvider;
use gpui::AsyncApp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const PART_BYTES: usize = 2048;
const MAX_PARTS: usize = 16;
/// As many as the note of them holds in one item.
const MAX_LEFT_OVER: usize = 16;

/// What the item under the name holds when the value is in parts.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    /// Names the parts, and refuses any that are not the ones written.
    parts_digest: String,
    parts: usize,
}

impl Head {
    fn of(item: &[u8]) -> Option<Self> {
        let head: Self = serde_json::from_slice(item).ok()?;
        let is_a_digest = head.parts_digest.len() == 64
            && head
                .parts_digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit());
        (is_a_digest && (2..=MAX_PARTS).contains(&head.parts)).then_some(head)
    }

    fn part_key(&self, key: &str, part: usize) -> String {
        format!("{key}/{}/{part}", self.parts_digest)
    }
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn head_at(
    credentials: &dyn CredentialsProvider,
    key: &str,
    cx: &AsyncApp,
) -> Result<Option<Head>> {
    Ok(credentials
        .read_credentials(key, cx)
        .await?
        .and_then(|(_, item)| Head::of(&item)))
}

async fn delete_parts(
    credentials: &dyn CredentialsProvider,
    key: &str,
    head: &Head,
    parts: usize,
    cx: &AsyncApp,
) -> Result<()> {
    for part in 0..parts {
        credentials
            .delete_credentials(&head.part_key(key, part), cx)
            .await?;
    }
    Ok(())
}

/// No address has a space in it, so no sign-in is kept under this name.
fn left_over_key(key: &str) -> String {
    format!("{key} left-over")
}

async fn left_over(
    credentials: &dyn CredentialsProvider,
    key: &str,
    cx: &AsyncApp,
) -> Result<Vec<Head>> {
    let Some((_, item)) = credentials
        .read_credentials(&left_over_key(key), cx)
        .await?
    else {
        return Ok(Vec::new());
    };
    serde_json::from_slice(&item).context("the note of what is left of a sign-in is not readable")
}

/// Deletes the parts of each of `heads`, but for those named after `in_use`,
/// which are the saved value's own. Gives the ones that could not be deleted.
async fn delete_unnamed(
    credentials: &dyn CredentialsProvider,
    key: &str,
    heads: Vec<Head>,
    in_use: Option<&str>,
    cx: &AsyncApp,
) -> Vec<Head> {
    let mut still_there = Vec::new();
    for head in heads {
        if in_use == Some(head.parts_digest.as_str()) {
            continue;
        }
        if let Err(error) = delete_parts(credentials, key, &head, head.parts, cx).await {
            log::warn!("parts of an earlier sign-in are left in the store: {error:#}");
            still_there.push(head);
        }
    }
    still_there
}

/// Removes what a value that was just saved replaced, and what was left before.
/// The value is in place, so nothing here fails the save.
async fn clear_after_save(
    credentials: &dyn CredentialsProvider,
    key: &str,
    username: &str,
    replaced: Option<Head>,
    in_use: Option<&str>,
    cx: &AsyncApp,
) {
    let mut heads = left_over(credentials, key, cx)
        .await
        .unwrap_or_else(|error| {
            log::warn!("looking for what is left of a sign-in: {error:#}");
            Vec::new()
        });
    let was_noted = !heads.is_empty();
    heads.extend(replaced);

    let mut still_there = delete_unnamed(credentials, key, heads, in_use, cx).await;
    let noted = if still_there.is_empty() {
        if !was_noted {
            return;
        }
        credentials
            .delete_credentials(&left_over_key(key), cx)
            .await
    } else {
        let forgotten = still_there.len().saturating_sub(MAX_LEFT_OVER);
        if forgotten > 0 {
            log::error!("{forgotten} earlier sign-ins stay in the store for good");
            still_there.drain(..forgotten);
        }
        match serde_json::to_vec(&still_there) {
            Ok(note) => {
                credentials
                    .write_credentials(&left_over_key(key), username, &note, cx)
                    .await
            }
            Err(error) => Err(error.into()),
        }
    };
    if let Err(error) = noted {
        log::error!("noting what is left of a sign-in in the store: {error:#}");
    }
}

/// Saves `value` under `key`, in place of what was there.
pub(crate) async fn write(
    credentials: &dyn CredentialsProvider,
    key: &str,
    username: &str,
    value: &[u8],
    cx: &AsyncApp,
) -> Result<()> {
    let before = head_at(credentials, key, cx).await?;
    let head = (value.len() > PART_BYTES).then(|| Head {
        parts_digest: digest(value),
        parts: value.len().div_ceil(PART_BYTES),
    });
    let Some(head) = head else {
        credentials
            .write_credentials(key, username, value, cx)
            .await?;
        clear_after_save(credentials, key, username, before, None, cx).await;
        return Ok(());
    };
    ensure!(
        head.parts <= MAX_PARTS,
        "the sign-in is too long to be kept"
    );

    let is_written_already = before
        .as_ref()
        .is_some_and(|before| before.parts_digest == head.parts_digest);
    let mut written = Ok(());
    let mut parts_written = 0;
    for (part, bytes) in value.chunks(PART_BYTES).enumerate() {
        written = credentials
            .write_credentials(&head.part_key(key, part), username, bytes, cx)
            .await;
        if written.is_err() {
            break;
        }
        parts_written += 1;
    }
    if written.is_ok() {
        written = credentials
            .write_credentials(key, username, &serde_json::to_vec(&head)?, cx)
            .await;
    }
    if let Err(error) = written {
        // What was there before is still whole. Nothing names the new parts,
        // so nothing would find them again.
        if !is_written_already
            && let Err(left) = delete_parts(credentials, key, &head, parts_written, cx).await
        {
            log::error!("parts of a sign-in that was not saved are left in the store: {left:#}");
        }
        return Err(error);
    }
    let in_use = Some(head.parts_digest.as_str());
    clear_after_save(credentials, key, username, before, in_use, cx).await;
    Ok(())
}

/// What was saved under `key`, whole.
pub(crate) async fn read(
    credentials: &dyn CredentialsProvider,
    key: &str,
    cx: &AsyncApp,
) -> Result<Option<Vec<u8>>> {
    let Some((_, item)) = credentials.read_credentials(key, cx).await? else {
        return Ok(None);
    };
    let Some(head) = Head::of(&item) else {
        return Ok(Some(item));
    };
    let mut value = Vec::with_capacity(head.parts * PART_BYTES);
    for part in 0..head.parts {
        let (_, bytes) = credentials
            .read_credentials(&head.part_key(key, part), cx)
            .await?
            .context("a part of the saved sign-in is missing")?;
        value.extend(bytes);
    }
    ensure!(
        digest(&value) == head.parts_digest,
        "the saved sign-in is not what was written"
    );
    Ok(Some(value))
}

/// Removes what was saved under `key`, and what is left of earlier values. The
/// parts go first: while one cannot be removed, the item that names them is
/// still there to try again with. What is left of earlier values fails
/// nothing: the sign-in is gone by then, and they stay noted for the next try.
pub(crate) async fn delete(
    credentials: &dyn CredentialsProvider,
    key: &str,
    cx: &AsyncApp,
) -> Result<()> {
    if let Some(head) = head_at(credentials, key, cx).await? {
        delete_parts(credentials, key, &head, head.parts, cx).await?;
    }
    credentials.delete_credentials(key, cx).await?;

    let heads = match left_over(credentials, key, cx).await {
        Ok(heads) => heads,
        Err(error) => {
            log::warn!("looking for what is left of a sign-in: {error:#}");
            return Ok(());
        }
    };
    if heads.is_empty() {
        return Ok(());
    }
    let still_there = delete_unnamed(credentials, key, heads, None, cx).await;
    if still_there.is_empty()
        && let Err(error) = credentials
            .delete_credentials(&left_over_key(key), cx)
            .await
    {
        log::warn!("forgetting the note of what was left of a sign-in: {error:#}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::shared_sign_in::tests::{FakeStore, LARGEST_ITEM};

    const KEY: &str = "zode-agent-mcp:https://mcp.example.com/mcp";
    const NAME: &str = "agent-mcp";

    fn value(length: usize, first: u8) -> Vec<u8> {
        (0..length)
            .map(|index| first.wrapping_add((index % 23) as u8))
            .collect()
    }

    #[gpui::test]
    async fn a_value_of_any_length_is_read_as_it_was_written(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        for (length, items) in [
            (0, 1),
            (1, 1),
            (PART_BYTES, 1),
            (PART_BYTES + 1, 3),
            (PART_BYTES * 2, 3),
            (PART_BYTES * 2 + 1, 4),
            (PART_BYTES * MAX_PARTS, MAX_PARTS + 1),
            (LARGEST_ITEM + 1, 3),
            (7, 1),
        ] {
            let written = value(length, b'a');
            write(&store, KEY, NAME, &written, &cx).await.unwrap();
            assert_eq!(store.items.lock().len(), items, "{length} bytes");
            assert_eq!(
                read(&store, KEY, &cx).await.unwrap(),
                Some(written),
                "{length} bytes"
            );
        }

        let longest = value(PART_BYTES * MAX_PARTS, b'a');
        write(&store, KEY, NAME, &longest, &cx).await.unwrap();
        let too_long = value(PART_BYTES * MAX_PARTS + 1, b'b');
        assert!(write(&store, KEY, NAME, &too_long, &cx).await.is_err());
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), Some(longest));

        delete(&store, KEY, &cx).await.unwrap();
        assert!(store.items.lock().is_empty());
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), None);
        delete(&store, KEY, &cx).await.unwrap();
    }

    #[gpui::test]
    async fn a_value_written_again_keeps_its_parts(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        let long = value(PART_BYTES * 3, b'a');
        write(&store, KEY, NAME, &long, &cx).await.unwrap();
        write(&store, KEY, NAME, &long, &cx).await.unwrap();
        assert_eq!(store.items.lock().len(), 4);
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), Some(long));
    }

    #[gpui::test]
    async fn a_write_that_fails_part_way_leaves_what_was_there(cx: &mut TestAppContext) {
        let cx = cx.to_async();
        for before in [value(PART_BYTES * 2, b'a'), value(7, b'a')] {
            let store = FakeStore::default();
            write(&store, KEY, NAME, &before, &cx).await.unwrap();
            let items_before = store.items.lock().clone();

            for writes_left in 0..=3 {
                *store.writes_left.lock() = Some(writes_left);
                let failed = write(&store, KEY, NAME, &value(PART_BYTES * 3, b'b'), &cx).await;
                assert!(failed.is_err(), "after {writes_left} writes");
                assert_eq!(
                    *store.items.lock(),
                    items_before,
                    "after {writes_left} writes"
                );
                assert_eq!(
                    read(&store, KEY, &cx).await.unwrap().as_ref(),
                    Some(&before)
                );
            }
        }
    }

    #[gpui::test]
    async fn parts_other_than_the_ones_written_are_refused(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        let long = value(PART_BYTES * 2 + 5, b'a');
        write(&store, KEY, NAME, &long, &cx).await.unwrap();
        let last_part = store
            .items
            .lock()
            .keys()
            .find(|name| name.ends_with("/2"))
            .cloned()
            .expect("three parts");

        let whole = store.items.lock().insert(last_part.clone(), vec![b'x'; 5]);
        assert!(read(&store, KEY, &cx).await.is_err());
        store.items.lock().remove(&last_part);
        assert!(read(&store, KEY, &cx).await.is_err());

        // A sign-out still clears what is left of it, and a save replaces it.
        delete(&store, KEY, &cx).await.unwrap();
        assert!(store.items.lock().is_empty());
        store
            .items
            .lock()
            .extend(whole.map(|part| (last_part, part)));
        write(&store, KEY, NAME, &long, &cx).await.unwrap();
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), Some(long));
    }

    fn refuse_deleting_parts(store: &FakeStore, refuse: bool) {
        *store.refuses_deletes_of.lock() = refuse.then(|| format!("{KEY}/"));
    }

    #[gpui::test]
    async fn parts_that_cannot_be_deleted_do_not_fail_the_save(cx: &mut TestAppContext) {
        let cx = cx.to_async();
        for (new, items_in_the_end) in [
            (value(PART_BYTES * 2, b'b'), 3),
            (value(PART_BYTES * 4, b'b'), 5),
            (value(7, b'b'), 1),
        ] {
            let store = FakeStore::default();
            write(&store, KEY, NAME, &value(PART_BYTES * 3, b'a'), &cx)
                .await
                .unwrap();

            refuse_deleting_parts(&store, true);
            for _ in 0..2 {
                write(&store, KEY, NAME, &new, &cx).await.unwrap();
                assert_eq!(read(&store, KEY, &cx).await.unwrap().as_ref(), Some(&new));
                assert!(store.items.lock().len() > items_in_the_end);
            }

            refuse_deleting_parts(&store, false);
            write(&store, KEY, NAME, &new, &cx).await.unwrap();
            assert_eq!(store.items.lock().len(), items_in_the_end);
            assert_eq!(read(&store, KEY, &cx).await.unwrap(), Some(new));
        }
    }

    #[gpui::test]
    async fn what_is_left_of_several_values_goes_at_the_next_save(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        write(&store, KEY, NAME, &value(PART_BYTES * 3, b'a'), &cx)
            .await
            .unwrap();
        refuse_deleting_parts(&store, true);
        for first in [b'b', b'c'] {
            write(&store, KEY, NAME, &value(PART_BYTES * 2, first), &cx)
                .await
                .unwrap();
        }
        refuse_deleting_parts(&store, false);
        write(&store, KEY, NAME, &value(7, b'd'), &cx)
            .await
            .unwrap();
        assert_eq!(store.items.lock().len(), 1);
    }

    #[gpui::test]
    async fn left_over_parts_that_are_in_use_again_are_kept(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        let long = value(PART_BYTES * 3, b'a');
        write(&store, KEY, NAME, &long, &cx).await.unwrap();
        refuse_deleting_parts(&store, true);
        write(&store, KEY, NAME, &value(7, b'b'), &cx)
            .await
            .unwrap();
        refuse_deleting_parts(&store, false);

        write(&store, KEY, NAME, &long, &cx).await.unwrap();
        assert_eq!(store.items.lock().len(), 4);
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), Some(long));
    }

    #[gpui::test]
    async fn a_sign_out_removes_what_is_left_over(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        write(&store, KEY, NAME, &value(PART_BYTES * 3, b'a'), &cx)
            .await
            .unwrap();
        refuse_deleting_parts(&store, true);
        write(&store, KEY, NAME, &value(7, b'b'), &cx)
            .await
            .unwrap();

        // Still refused: the sign-in is gone, which is what was asked for, and
        // what could not go stays noted for another try.
        let signed_out = delete(&store, KEY, &cx).await;
        assert!(signed_out.is_ok(), "{signed_out:?}");
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), None);
        assert!(store.items.lock().contains_key(&left_over_key(KEY)));

        refuse_deleting_parts(&store, false);
        delete(&store, KEY, &cx).await.unwrap();
        assert!(store.items.lock().is_empty());
    }

    #[gpui::test]
    async fn a_sign_out_stands_when_the_note_of_what_is_left_cannot_be_read(
        cx: &mut TestAppContext,
    ) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        write(&store, KEY, NAME, &value(7, b'a'), &cx)
            .await
            .unwrap();
        store
            .items
            .lock()
            .insert(left_over_key(KEY), b"not a note".to_vec());

        let signed_out = delete(&store, KEY, &cx).await;
        assert!(signed_out.is_ok(), "{signed_out:?}");
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), None);
    }

    #[gpui::test]
    async fn a_save_stands_when_what_is_left_over_cannot_be_noted(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        write(&store, KEY, NAME, &value(PART_BYTES * 3, b'a'), &cx)
            .await
            .unwrap();
        refuse_deleting_parts(&store, true);
        // The value and nothing more.
        *store.writes_left.lock() = Some(1);
        let new = value(7, b'b');
        write(&store, KEY, NAME, &new, &cx).await.unwrap();
        assert_eq!(read(&store, KEY, &cx).await.unwrap(), Some(new));
    }

    #[gpui::test]
    async fn what_only_looks_like_parts_is_the_value_itself(cx: &mut TestAppContext) {
        let store = FakeStore::default();
        let cx = cx.to_async();
        for item in [
            r#"{"parts_digest":"abc","parts":2}"#,
            r#"{"parts_digest":"0000000000000000000000000000000000000000000000000000000000000000","parts":1}"#,
            r#"{"parts_digest":"0000000000000000000000000000000000000000000000000000000000000000","parts":17}"#,
            r#"{"parts_digest":"0000000000000000000000000000000000000000000000000000000000000000","parts":2,"more":1}"#,
        ] {
            write(&store, KEY, NAME, item.as_bytes(), &cx)
                .await
                .unwrap();
            assert_eq!(
                read(&store, KEY, &cx).await.unwrap().as_deref(),
                Some(item.as_bytes())
            );
        }
    }
}
