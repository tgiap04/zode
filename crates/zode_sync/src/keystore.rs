use std::sync::Arc;

use credentials_provider::CredentialsProvider;
use gpui::AsyncApp;
use i18n::mark;
use zeroize::Zeroizing;

use crate::dek::{DEK_LEN, Dek};

/// The keychain entries this crate owns, one per account:
/// `zode://sync-key/<user id>`.
///
/// Separate from `zode://account` on purpose: the tokens and the encryption
/// key have different lifetimes. Signing out drops the session; it must not
/// silently destroy the key that opens data still sitting on the server.
///
/// The bare URL is the entry every account used to share. It is only read, to
/// move its owner's key into their own entry; see [`read_account_entry`].
const KEYCHAIN_URL: &str = "zode://sync-key";

/// The two keys of a recovery-key rotation that has not finished: the old
/// one, then the new one, 64 bytes. Written before the first server write and
/// removed only once everything is under the new key, so neither key can be
/// lost while something still needs it, and a second attempt continues with
/// the same new key instead of making a third. Per account, as above.
const ROTATION_KEYCHAIN_URL: &str = "zode://sync-key-rotation";

/// The entry under `base` that belongs to `user_id` alone.
///
/// Every byte outside `[a-z0-9_-]` is percent-encoded, so an id can never add
/// a path segment, a query or a fragment, and so can never name another
/// account's entry. Upper case is encoded too: Windows Credential Manager
/// compares target names without regard to case, and `Ab` and `ab` are two
/// accounts.
pub fn account_entry_url(base: &str, user_id: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        !user_id.is_empty(),
        mark("the account has no id to file a key under")
    );
    let mut url = String::with_capacity(base.len() + 1 + user_id.len() * 3);
    url.push_str(base);
    url.push('/');
    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    for byte in user_id.bytes() {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_' {
            url.push(char::from(byte));
        } else {
            url.push('%');
            url.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            url.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
    }
    Ok(url)
}

/// Reads `user_id`'s entry under `base`, `expected_len` bytes long.
///
/// When the account has no entry of its own yet, the entry every account used
/// to share (`base` itself) is read instead, and only the item this same
/// account saved there: on Linux that url can hold one item per account. Then
/// it is moved: written to the account's own entry, and the shared item
/// deleted only once that write has succeeded, so the only copy of a key is
/// never removed before another exists. Other accounts' shared items are left
/// exactly as they are: each may be its account's only copy.
///
/// A shared item found beside the account's own entry is stale -- a delete
/// that failed, or a crash between the two writes -- and is removed, so that a
/// key or rotation deleted later cannot come back from it.
///
/// A payload of the wrong length reads as no entry. `what` names the key in
/// the log.
pub async fn read_account_entry(
    credentials: &Arc<dyn CredentialsProvider>,
    base: &str,
    user_id: &str,
    expected_len: usize,
    what: &str,
    cx: &AsyncApp,
) -> anyhow::Result<Option<Zeroizing<Vec<u8>>>> {
    let url = account_entry_url(base, user_id)?;
    if let Some(own) = read_own_entry(credentials, &url, user_id, expected_len, what, cx).await? {
        forget_shared_entry(credentials, base, user_id, what, cx).await;
        return Ok(own);
    }

    let Some(payload) = credentials
        .read_credentials_for_user(base, user_id, cx)
        .await?
    else {
        return Ok(None);
    };
    let Some(payload) = checked_length(Zeroizing::new(payload), expected_len, what) else {
        return Ok(None);
    };
    // A key adopted in another window while the shared item was read is newer
    // than it, and must not be overwritten by the move.
    if let Some(own) = read_own_entry(credentials, &url, user_id, expected_len, what, cx).await? {
        forget_shared_entry(credentials, base, user_id, what, cx).await;
        return Ok(own);
    }
    match credentials
        .write_credentials(&url, user_id, &payload, cx)
        .await
    {
        Ok(()) => {
            if let Err(error) = credentials
                .delete_credentials_for_user(base, user_id, cx)
                .await
            {
                log::warn!(
                    "moved the {what} to this account's own keychain entry, but the shared one could not be removed: {error}"
                );
            }
        }
        Err(error) => log::warn!(
            "could not move the {what} to this account's own keychain entry; keeping the shared one: {error}"
        ),
    }
    Ok(Some(payload))
}

/// Removes `user_id`'s entry under `base`, and the item this account left in
/// the shared entry, so that what is deleted cannot be moved back from there.
/// Other accounts' shared items are left alone.
pub async fn delete_account_entry(
    credentials: &Arc<dyn CredentialsProvider>,
    base: &str,
    user_id: &str,
    cx: &AsyncApp,
) -> anyhow::Result<()> {
    let url = account_entry_url(base, user_id)?;
    credentials
        .delete_credentials_for_user(base, user_id, cx)
        .await?;
    credentials.delete_credentials(&url, cx).await
}

/// The account's own entry: `None` when it has none, `Some(None)` when it has
/// one that cannot be used.
async fn read_own_entry(
    credentials: &Arc<dyn CredentialsProvider>,
    url: &str,
    user_id: &str,
    expected_len: usize,
    what: &str,
    cx: &AsyncApp,
) -> anyhow::Result<Option<Option<Zeroizing<Vec<u8>>>>> {
    let Some((owner, payload)) = credentials.read_credentials(url, cx).await? else {
        return Ok(None);
    };
    let payload = Zeroizing::new(payload);
    if owner != user_id {
        log::info!("the {what} filed under this account names another one; treating it as absent");
        return Ok(Some(None));
    }
    Ok(Some(checked_length(payload, expected_len, what)))
}

async fn forget_shared_entry(
    credentials: &Arc<dyn CredentialsProvider>,
    base: &str,
    user_id: &str,
    what: &str,
    cx: &AsyncApp,
) {
    if let Err(error) = credentials
        .delete_credentials_for_user(base, user_id, cx)
        .await
    {
        log::debug!("could not remove this account's stale shared {what} entry: {error}");
    }
}

fn checked_length(
    payload: Zeroizing<Vec<u8>>,
    expected_len: usize,
    what: &str,
) -> Option<Zeroizing<Vec<u8>>> {
    if payload.len() == expected_len {
        return Some(payload);
    }
    log::warn!(
        "the stored {what} is {} bytes, not {expected_len}; treating it as absent",
        payload.len()
    );
    None
}

/// Reads the stored key, if there is one and it is `user_id`'s.
///
/// Follows `zode_account::storage`: an unreadable keychain means "no key", not
/// "error". A locked keychain, a Linux box with no libsecret, or a payload
/// from an older format all mean the same thing to the user — they will be
/// asked for their recovery key — and none of them should stop the editor.
/// [`load`] is the same read for a caller that has a window to show the error
/// in.
pub async fn read(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    cx: &AsyncApp,
) -> Option<Dek> {
    match load(credentials, user_id, cx).await {
        Ok(dek) => dek,
        Err(error) => {
            log::warn!("could not read the sync key from the keychain: {error}");
            None
        }
    }
}

/// Reads the stored key, reporting a keychain that could not be read.
pub async fn load(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    cx: &AsyncApp,
) -> anyhow::Result<Option<Dek>> {
    let payload =
        read_account_entry(credentials, KEYCHAIN_URL, user_id, DEK_LEN, "sync key", cx).await?;
    Ok(payload.and_then(|payload| Dek::from_slice(&payload)))
}

/// Persists the key in `user_id`'s own entry. The user id is also the keychain
/// "username" so the entry reads sensibly in Keychain Access / seahorse /
/// Credential Manager.
pub async fn write(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    dek: &Dek,
    cx: &AsyncApp,
) -> anyhow::Result<()> {
    let url = account_entry_url(KEYCHAIN_URL, user_id)?;
    credentials
        .write_credentials(&url, user_id, dek.bytes(), cx)
        .await
}

/// Removes `user_id`'s key, here and in the entry accounts used to share.
///
/// Unlike `read`, a failure here IS returned. Deleting the key is how a user
/// revokes local access to their synced data, and reporting success when the
/// key is still in the keychain would be a lie with security consequences.
pub async fn delete(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    cx: &AsyncApp,
) -> anyhow::Result<()> {
    delete_account_entry(credentials, KEYCHAIN_URL, user_id, cx).await
}

/// The unfinished rotation's `(old, new)` keys, if there is one and it is
/// `user_id`'s.
///
/// Unlike [`read`], a keychain that could not be read is an error, not "no
/// rotation": the caller would otherwise start a new rotation over a pending
/// one whose new key may already seal data.
pub async fn read_rotation(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    cx: &AsyncApp,
) -> anyhow::Result<Option<(Dek, Dek)>> {
    let Some(payload) = read_account_entry(
        credentials,
        ROTATION_KEYCHAIN_URL,
        user_id,
        2 * DEK_LEN,
        "key rotation",
        cx,
    )
    .await?
    else {
        return Ok(None);
    };
    let (old, new) = payload.split_at(DEK_LEN);
    Ok(Dek::from_slice(old).zip(Dek::from_slice(new)))
}

/// Keeps both keys of a rotation about to start. A failure is returned: a
/// rotation must not begin with a new key this machine could lose.
pub async fn write_rotation(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    old: &Dek,
    new: &Dek,
    cx: &AsyncApp,
) -> anyhow::Result<()> {
    let url = account_entry_url(ROTATION_KEYCHAIN_URL, user_id)?;
    let mut payload = Zeroizing::new(Vec::with_capacity(2 * DEK_LEN));
    payload.extend_from_slice(old.bytes());
    payload.extend_from_slice(new.bytes());
    credentials
        .write_credentials(&url, user_id, &payload, cx)
        .await
}

/// Forgets `user_id`'s finished (or abandoned) rotation keys.
pub async fn delete_rotation(
    credentials: &Arc<dyn CredentialsProvider>,
    user_id: &str,
    cx: &AsyncApp,
) -> anyhow::Result<()> {
    delete_account_entry(credentials, ROTATION_KEYCHAIN_URL, user_id, cx).await
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;

    use gpui::TestAppContext;

    use super::*;

    /// One keychain entry per URL, the way the OS keychains hold them.
    #[derive(Default)]
    struct FakeKeychain {
        entries: Mutex<Vec<(String, String, Vec<u8>)>>,
        unreadable: bool,
        refuses_writes: bool,
        /// Written the moment the shared entry is read, as a recovery key
        /// typed in another window would be.
        written_during_shared_read: Mutex<Option<(String, String, Vec<u8>)>>,
    }

    impl FakeKeychain {
        fn holding(url: &str, owner: &str, payload: &[u8]) -> Arc<dyn CredentialsProvider> {
            let keychain = Self::default();
            keychain
                .entries
                .lock()
                .expect("the fake keychain is not poisoned")
                .push((url.into(), owner.into(), payload.to_vec()));
            Arc::new(keychain)
        }

        fn unreadable() -> Arc<dyn CredentialsProvider> {
            Arc::new(Self {
                unreadable: true,
                ..Self::default()
            })
        }

        fn entry(&self, url: &str) -> Option<(String, Vec<u8>)> {
            self.entries
                .lock()
                .expect("the fake keychain is not poisoned")
                .iter()
                .find(|(entry_url, _, _)| entry_url == url)
                .map(|(_, owner, payload)| (owner.clone(), payload.clone()))
        }
    }

    impl CredentialsProvider for FakeKeychain {
        fn read_credentials<'a>(
            &'a self,
            url: &'a str,
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>> {
            Box::pin(async move {
                if self.unreadable {
                    anyhow::bail!("the keychain is locked");
                }
                if url == KEYCHAIN_URL
                    && let Some(entry) = self
                        .written_during_shared_read
                        .lock()
                        .expect("the fake keychain is not poisoned")
                        .take()
                {
                    let mut entries = self
                        .entries
                        .lock()
                        .expect("the fake keychain is not poisoned");
                    entries.retain(|(entry_url, _, _)| *entry_url != entry.0);
                    entries.push(entry);
                }
                Ok(self
                    .entries
                    .lock()
                    .expect("the fake keychain is not poisoned")
                    .iter()
                    .find(|(entry_url, _, _)| entry_url == url)
                    .map(|(_, owner, payload)| (owner.clone(), payload.clone())))
            })
        }

        fn write_credentials<'a>(
            &'a self,
            url: &'a str,
            username: &'a str,
            password: &'a [u8],
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
            Box::pin(async move {
                if self.refuses_writes {
                    anyhow::bail!("the keychain refused the write");
                }
                let mut entries = self
                    .entries
                    .lock()
                    .expect("the fake keychain is not poisoned");
                entries.retain(|(entry_url, _, _)| entry_url != url);
                entries.push((url.into(), username.into(), password.to_vec()));
                Ok(())
            })
        }

        fn delete_credentials<'a>(
            &'a self,
            url: &'a str,
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
            Box::pin(async move {
                self.entries
                    .lock()
                    .expect("the fake keychain is not poisoned")
                    .retain(|(entry_url, _, _)| entry_url != url);
                Ok(())
            })
        }
    }

    const FAKE_KEY: [u8; DEK_LEN] = [0x5a; DEK_LEN];

    #[gpui::test]
    async fn the_signed_in_account_reads_its_own_key(cx: &mut TestAppContext) {
        let keychain = FakeKeychain::holding(KEYCHAIN_URL, "user-a", &FAKE_KEY);
        let async_cx = cx.to_async();

        let dek = read(&keychain, "user-a", &async_cx).await;

        assert_eq!(
            dek.map(|dek| dek.kid()),
            Some(Dek::from_bytes(FAKE_KEY).kid())
        );
    }

    /// The bug this guards: user B's key, left in the one keychain entry after
    /// B signed out, adopted as user A's.
    #[gpui::test]
    async fn another_account_s_key_reads_as_no_key(cx: &mut TestAppContext) {
        let keychain = FakeKeychain::holding(KEYCHAIN_URL, "user-b", &FAKE_KEY);
        let async_cx = cx.to_async();

        assert!(read(&keychain, "user-a", &async_cx).await.is_none());
        assert!(matches!(
            load(&keychain, "user-a", &async_cx).await,
            Ok(None)
        ));
    }

    #[gpui::test]
    async fn another_account_s_unfinished_rotation_is_ignored(cx: &mut TestAppContext) {
        let pair = [FAKE_KEY, [0x6b; DEK_LEN]].concat();
        let keychain = FakeKeychain::holding(ROTATION_KEYCHAIN_URL, "user-b", &pair);
        let async_cx = cx.to_async();

        assert!(
            read_rotation(&keychain, "user-a", &async_cx)
                .await
                .expect("the fake keychain is readable")
                .is_none()
        );
        assert!(
            read_rotation(&keychain, "user-b", &async_cx)
                .await
                .expect("the fake keychain is readable")
                .is_some()
        );
    }

    /// `read` keeps the editor going; `load` lets a window say why there is no
    /// key instead of waiting for one.
    #[gpui::test]
    async fn an_unreadable_keychain_is_an_error_only_to_load(cx: &mut TestAppContext) {
        let keychain = FakeKeychain::unreadable();
        let async_cx = cx.to_async();

        assert!(read(&keychain, "user-a", &async_cx).await.is_none());
        let error = load(&keychain, "user-a", &async_cx)
            .await
            .expect_err("a locked keychain must be reported");
        assert!(error.to_string().contains("locked"), "{error}");
    }

    #[gpui::test]
    async fn an_unreadable_rotation_is_an_error_not_no_rotation(cx: &mut TestAppContext) {
        let keychain = FakeKeychain::unreadable();
        let async_cx = cx.to_async();

        let error = read_rotation(&keychain, "user-a", &async_cx)
            .await
            .err()
            .expect("a locked keychain must be reported");
        assert!(error.to_string().contains("locked"), "{error}");
    }

    #[gpui::test]
    async fn a_key_written_for_an_account_is_read_back_by_it(cx: &mut TestAppContext) {
        let keychain: Arc<dyn CredentialsProvider> = Arc::new(FakeKeychain::default());
        let async_cx = cx.to_async();
        let dek = Dek::from_bytes(FAKE_KEY);

        write(&keychain, "user-a", &dek, &async_cx)
            .await
            .expect("the fake keychain takes writes");

        assert!(read(&keychain, "user-a", &async_cx).await.is_some());
        assert!(read(&keychain, "user-b", &async_cx).await.is_none());
    }

    const OTHER_KEY: [u8; DEK_LEN] = [0x7c; DEK_LEN];

    fn kid_of(dek: Option<Dek>) -> Option<[u8; crate::KID_LEN]> {
        dek.map(|dek| dek.kid())
    }

    /// The bug: one entry served every account, so signing in as B and
    /// creating B's key overwrote A's only local copy.
    #[gpui::test]
    async fn two_accounts_each_keep_their_own_key(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain::default());
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        write(
            &credentials,
            "user-a",
            &Dek::from_bytes(FAKE_KEY),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");
        let a_before = keychain.entry("zode://sync-key/user-a");
        write(
            &credentials,
            "user-b",
            &Dek::from_bytes(OTHER_KEY),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");

        assert_eq!(
            kid_of(read(&credentials, "user-a", &async_cx).await),
            Some(Dek::from_bytes(FAKE_KEY).kid()),
            "writing B's key lost A's"
        );
        assert_eq!(
            kid_of(read(&credentials, "user-b", &async_cx).await),
            Some(Dek::from_bytes(OTHER_KEY).kid())
        );
        assert!(a_before.is_some(), "A's key has an entry of its own");
        assert_eq!(keychain.entry("zode://sync-key/user-a"), a_before);
    }

    /// A key saved before entries were per account is moved to the account's
    /// own entry the first time it is read, and the shared one goes.
    #[gpui::test]
    async fn the_shared_entry_is_moved_to_its_owner_s_own_entry(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain::default());
        keychain
            .entries
            .lock()
            .expect("the fake keychain is not poisoned")
            .push((KEYCHAIN_URL.into(), "user-a".into(), FAKE_KEY.to_vec()));
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        assert_eq!(
            kid_of(read(&credentials, "user-a", &async_cx).await),
            Some(Dek::from_bytes(FAKE_KEY).kid())
        );
        assert_eq!(
            keychain.entry("zode://sync-key/user-a"),
            Some(("user-a".into(), FAKE_KEY.to_vec()))
        );
        assert_eq!(keychain.entry(KEYCHAIN_URL), None);
    }

    /// Another account's key in the shared entry is neither used nor removed:
    /// it may be that account's only copy.
    #[gpui::test]
    async fn another_account_s_shared_entry_is_left_alone(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain::default());
        keychain
            .entries
            .lock()
            .expect("the fake keychain is not poisoned")
            .push((KEYCHAIN_URL.into(), "user-b".into(), FAKE_KEY.to_vec()));
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        assert!(read(&credentials, "user-a", &async_cx).await.is_none());
        write(
            &credentials,
            "user-a",
            &Dek::from_bytes(OTHER_KEY),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");

        assert_eq!(
            keychain.entry(KEYCHAIN_URL),
            Some(("user-b".into(), FAKE_KEY.to_vec())),
            "B's key was touched by A"
        );
        assert_eq!(keychain.entry("zode://sync-key/user-b"), None);
    }

    /// The shared entry is removed only once the account's own entry holds the
    /// key. A keychain that refuses the write keeps it where it was.
    #[gpui::test]
    async fn a_move_the_keychain_refuses_keeps_the_shared_entry(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain {
            refuses_writes: true,
            ..FakeKeychain::default()
        });
        keychain
            .entries
            .lock()
            .expect("the fake keychain is not poisoned")
            .push((KEYCHAIN_URL.into(), "user-a".into(), FAKE_KEY.to_vec()));
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        assert_eq!(
            kid_of(read(&credentials, "user-a", &async_cx).await),
            Some(Dek::from_bytes(FAKE_KEY).kid()),
            "the key still opens this run"
        );
        assert_eq!(
            keychain.entry(KEYCHAIN_URL),
            Some(("user-a".into(), FAKE_KEY.to_vec())),
            "the only copy was deleted before a new one was kept"
        );
    }

    #[gpui::test]
    async fn rotations_are_kept_per_account(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain::default());
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();
        let (old, new) = (Dek::from_bytes(FAKE_KEY), Dek::from_bytes(OTHER_KEY));

        write_rotation(&credentials, "user-a", &old, &new, &async_cx)
            .await
            .expect("the fake keychain takes writes");
        write_rotation(&credentials, "user-b", &new, &old, &async_cx)
            .await
            .expect("the fake keychain takes writes");

        let (a_old, _) = read_rotation(&credentials, "user-a", &async_cx)
            .await
            .expect("the fake keychain is readable")
            .expect("A's rotation is still there");
        assert_eq!(a_old.kid(), old.kid());
        assert!(keychain.entry("zode://sync-key-rotation/user-a").is_some());
    }

    /// An id cannot add a path segment, a query or a fragment to the entry's
    /// URL, and so cannot name another account's entry.
    #[gpui::test]
    async fn an_account_id_cannot_reshape_the_entry_url(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain::default());
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        write(
            &credentials,
            "a/../b?c#d",
            &Dek::from_bytes(FAKE_KEY),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");

        assert!(
            keychain
                .entry("zode://sync-key/a%2F%2E%2E%2Fb%3Fc%23d")
                .is_some(),
            "{:?}",
            keychain
                .entries
                .lock()
                .expect("the fake keychain is not poisoned")
                .iter()
                .map(|(url, _, _)| url.clone())
                .collect::<Vec<_>>()
        );
    }

    /// The Linux secret service: one item per url *and* username, where a read
    /// or a delete by url alone acts on whichever item comes first.
    #[derive(Default)]
    struct SecretServiceKeyring {
        items: Mutex<Vec<(String, String, Vec<u8>)>>,
    }

    impl SecretServiceKeyring {
        fn holding(items: &[(&str, &str, &[u8])]) -> Arc<Self> {
            let keyring = Self::default();
            keyring
                .items
                .lock()
                .expect("the fake keyring is not poisoned")
                .extend(items.iter().map(|(url, owner, secret)| {
                    (url.to_string(), owner.to_string(), secret.to_vec())
                }));
            Arc::new(keyring)
        }

        fn item(&self, url: &str, owner: &str) -> Option<Vec<u8>> {
            self.items
                .lock()
                .expect("the fake keyring is not poisoned")
                .iter()
                .find(|(item_url, item_owner, _)| item_url == url && item_owner == owner)
                .map(|(_, _, secret)| secret.clone())
        }
    }

    impl CredentialsProvider for SecretServiceKeyring {
        fn read_credentials<'a>(
            &'a self,
            url: &'a str,
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>> {
            let first = self
                .items
                .lock()
                .expect("the fake keyring is not poisoned")
                .iter()
                .find(|(item_url, _, _)| item_url == url)
                .map(|(_, owner, secret)| (owner.clone(), secret.clone()));
            Box::pin(async move { Ok(first) })
        }

        fn write_credentials<'a>(
            &'a self,
            url: &'a str,
            username: &'a str,
            password: &'a [u8],
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
            let mut items = self.items.lock().expect("the fake keyring is not poisoned");
            items.retain(|(item_url, owner, _)| !(item_url == url && owner == username));
            items.push((url.into(), username.into(), password.to_vec()));
            Box::pin(async { Ok(()) })
        }

        fn delete_credentials<'a>(
            &'a self,
            url: &'a str,
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
            let mut items = self.items.lock().expect("the fake keyring is not poisoned");
            if let Some(first) = items.iter().position(|(item_url, _, _)| item_url == url) {
                items.remove(first);
            }
            Box::pin(async { Ok(()) })
        }

        fn read_credentials_for_user<'a>(
            &'a self,
            url: &'a str,
            username: &'a str,
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Vec<u8>>>> + 'a>> {
            let found = self.item(url, username);
            Box::pin(async move { Ok(found) })
        }

        fn delete_credentials_for_user<'a>(
            &'a self,
            url: &'a str,
            username: &'a str,
            _cx: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
            self.items
                .lock()
                .expect("the fake keyring is not poisoned")
                .retain(|(item_url, owner, _)| !(item_url == url && owner == username));
            Box::pin(async { Ok(()) })
        }
    }

    /// On Linux the shared url can hold an item per account. A's read must
    /// find A's item even when B's comes first, and moving it must remove A's
    /// item, not B's.
    #[gpui::test]
    async fn on_linux_the_shared_entry_is_read_and_removed_by_owner(cx: &mut TestAppContext) {
        let keyring = SecretServiceKeyring::holding(&[
            (KEYCHAIN_URL, "user-b", &OTHER_KEY),
            (KEYCHAIN_URL, "user-a", &FAKE_KEY),
        ]);
        let credentials: Arc<dyn CredentialsProvider> = keyring.clone();
        let async_cx = cx.to_async();

        assert_eq!(
            kid_of(read(&credentials, "user-a", &async_cx).await),
            Some(Dek::from_bytes(FAKE_KEY).kid()),
            "B's item, first under the shared url, hid A's key"
        );
        assert_eq!(
            keyring.item(KEYCHAIN_URL, "user-b"),
            Some(OTHER_KEY.to_vec()),
            "moving A's key deleted B's"
        );
        assert_eq!(keyring.item(KEYCHAIN_URL, "user-a"), None);
        assert_eq!(
            keyring.item("zode://sync-key/user-a", "user-a"),
            Some(FAKE_KEY.to_vec())
        );
    }

    fn with_shared_entry(url: &str, owner: &str, payload: &[u8]) -> Arc<FakeKeychain> {
        let keychain = Arc::new(FakeKeychain::default());
        keychain
            .entries
            .lock()
            .expect("the fake keychain is not poisoned")
            .push((url.into(), owner.into(), payload.to_vec()));
        keychain
    }

    /// A rotation pair left in the shared entry by an earlier crash must not
    /// come back once a later rotation has finished: it would "continue" a
    /// rotation that never happened and show its key as new.
    #[gpui::test]
    async fn a_finished_rotation_does_not_come_back_from_the_shared_entry(cx: &mut TestAppContext) {
        let leftover = [FAKE_KEY, OTHER_KEY].concat();
        let keychain = with_shared_entry(ROTATION_KEYCHAIN_URL, "user-a", &leftover);
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        write_rotation(
            &credentials,
            "user-a",
            &Dek::from_bytes(OTHER_KEY),
            &Dek::from_bytes([0x11; DEK_LEN]),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");
        delete_rotation(&credentials, "user-a", &async_cx)
            .await
            .expect("the fake keychain takes deletes");

        assert!(
            read_rotation(&credentials, "user-a", &async_cx)
                .await
                .expect("the fake keychain is readable")
                .is_none(),
            "the finished rotation came back from the shared entry"
        );
    }

    #[gpui::test]
    async fn a_forgotten_key_does_not_come_back_from_the_shared_entry(cx: &mut TestAppContext) {
        let keychain = with_shared_entry(KEYCHAIN_URL, "user-a", &FAKE_KEY);
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        write(
            &credentials,
            "user-a",
            &Dek::from_bytes(OTHER_KEY),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");
        delete(&credentials, "user-a", &async_cx)
            .await
            .expect("the fake keychain takes deletes");

        assert!(
            read(&credentials, "user-a", &async_cx).await.is_none(),
            "the forgotten key came back"
        );
    }

    /// A shared entry the account already moved away from is stale, and is
    /// removed when found beside the account's own.
    #[gpui::test]
    async fn a_stale_shared_entry_beside_the_account_s_own_is_removed(cx: &mut TestAppContext) {
        let keychain = with_shared_entry(KEYCHAIN_URL, "user-a", &FAKE_KEY);
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();
        write(
            &credentials,
            "user-a",
            &Dek::from_bytes(OTHER_KEY),
            &async_cx,
        )
        .await
        .expect("the fake keychain takes writes");

        assert_eq!(
            kid_of(read(&credentials, "user-a", &async_cx).await),
            Some(Dek::from_bytes(OTHER_KEY).kid())
        );
        assert_eq!(
            keychain.entry(KEYCHAIN_URL),
            None,
            "the stale entry is still there"
        );
    }

    /// A key adopted in another window while the shared entry was being read
    /// is newer than the shared one, and the move must not overwrite it.
    #[gpui::test]
    async fn moving_the_shared_entry_does_not_overwrite_a_newer_key(cx: &mut TestAppContext) {
        let keychain = with_shared_entry(KEYCHAIN_URL, "user-a", &FAKE_KEY);
        *keychain
            .written_during_shared_read
            .lock()
            .expect("the fake keychain is not poisoned") = Some((
            "zode://sync-key/user-a".into(),
            "user-a".into(),
            OTHER_KEY.to_vec(),
        ));
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        let dek = read(&credentials, "user-a", &async_cx).await;

        assert_eq!(
            keychain.entry("zode://sync-key/user-a"),
            Some(("user-a".into(), OTHER_KEY.to_vec())),
            "the newer key was overwritten by the shared one"
        );
        assert_eq!(kid_of(dek), Some(Dek::from_bytes(OTHER_KEY).kid()));
    }

    /// Windows Credential Manager compares target names without regard to
    /// case, so ids that differ only in case must not share an entry.
    #[gpui::test]
    async fn ids_that_differ_only_in_case_get_different_entries(cx: &mut TestAppContext) {
        let keychain = Arc::new(FakeKeychain::default());
        let credentials: Arc<dyn CredentialsProvider> = keychain.clone();
        let async_cx = cx.to_async();

        write(&credentials, "Ab", &Dek::from_bytes(FAKE_KEY), &async_cx)
            .await
            .expect("the fake keychain takes writes");
        write(&credentials, "ab", &Dek::from_bytes(OTHER_KEY), &async_cx)
            .await
            .expect("the fake keychain takes writes");

        let urls: Vec<String> = keychain
            .entries
            .lock()
            .expect("the fake keychain is not poisoned")
            .iter()
            .map(|(url, _, _)| url.to_ascii_lowercase())
            .collect();
        assert_eq!(urls.len(), 2);
        assert_ne!(urls[0], urls[1], "{urls:?} collide on Windows");
        assert!(keychain.entry("zode://sync-key/%41b").is_some(), "{urls:?}");
    }
}
