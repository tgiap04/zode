//! Who a set of numbers belongs to, told apart by hashes that name nobody.

use std::{
    ffi::OsStr,
    hash::{BuildHasher as _, RandomState},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use agent_toolkit::accounts::{self, Provider};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// Whose numbers these are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignIn {
    /// A hash of the account home's path, which carries the user's name and the
    /// account's id. `None` for the CLI's own sign-in.
    home: Option<String>,
    /// A hash of who is signed in there, `None` when that cannot be told.
    signed_in_as: Option<String>,
}

impl SignIn {
    /// A home of Zode's own is an account by itself. The CLI's own sign-in
    /// moves between accounts, so there the name has to be known.
    pub(crate) fn identifies_an_account(&self) -> bool {
        self.home.is_some() || self.signed_in_as.is_some()
    }

    /// Whether another sign-in would be told apart from this one. A home of
    /// Zode's own can be signed in again as someone else.
    pub(crate) fn names_who(&self) -> bool {
        self.signed_in_as.is_some()
    }

    /// Who is signed in at `home`, or at `own_home` for the CLI's own sign-in,
    /// hashed with the key in `key_file`. Without that key nothing is told, so
    /// that nothing is saved which a guess could be checked against. Blocking,
    /// and may wait on another process.
    pub(crate) fn read(
        provider: Provider,
        home: Option<&Path>,
        own_home: &Path,
        key_file: &Path,
        lock_file: &Path,
    ) -> Self {
        let moved = std::env::var_os(Provider::Claude.home_variable());
        static WARNED: AtomicBool = AtomicBool::new(false);
        let key = match key(key_file, lock_file) {
            Ok(key) => key,
            Err(error) => {
                if let Some(warning) = key_warning(&WARNED, &error) {
                    log::warn!("{warning}");
                }
                return Self {
                    home: None,
                    signed_in_as: None,
                };
            }
        };
        Self {
            home: home.map(|home| digest(&key, &home.to_string_lossy())),
            signed_in_as: identity(provider, home.unwrap_or(own_home), moved.as_deref())
                .map(|who| digest(&key, &who)),
        }
    }
}

/// Who is signed in at `home`. For Claude the organization counts too: one
/// address can have a plan of its own and a seat in an organization.
pub(crate) fn identity(provider: Provider, home: &Path, moved: Option<&OsStr>) -> Option<String> {
    match provider {
        Provider::Claude => {
            let contents = std::fs::read(accounts::claude_state_file(home, moved)).ok()?;
            let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&contents);
            let state: Value = serde_json::from_slice(contents).ok()?;
            let account = state.get("oauthAccount")?;
            let email = account.get("emailAddress")?.as_str()?;
            let organization = account
                .get("organizationUuid")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(format!("{email}\n{organization}"))
        }
        Provider::Codex => accounts::signed_in_as(provider, home),
    }
}

/// What to log about a key that cannot be had: once, since every read would
/// say it again, and by the kind of the error, whose text names the path and
/// with it the user.
fn key_warning(warned: &AtomicBool, error: &anyhow::Error) -> Option<String> {
    let kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    (!warned.swap(true, Ordering::Relaxed)).then(|| {
        format!(
            "agent usage: the key for the saved numbers cannot be read or made, \
             so none are saved or restored ({kind:?})"
        )
    })
}

/// This install's key, made on first use, and again where the file does not
/// hold one.
fn key(key_file: &Path, lock_file: &Path) -> Result<String> {
    if let Some(kept) = kept_key(key_file)? {
        return Ok(kept);
    }
    // Two processes starting at once must end up with one key.
    let _locked = agent_toolkit::store::lock(lock_file)?;
    if let Some(kept) = kept_key(key_file)? {
        return Ok(kept);
    }
    // The standard library seeds these from the system's random source.
    let made: String = (0..4u8)
        .map(|round| format!("{:016x}", RandomState::new().hash_one(round)))
        .collect();
    agent_toolkit::store::save(key_file, &made)?;
    Ok(made)
}

/// The key in the file, `None` where there is none or what is there is not one.
/// A file that cannot be read is an error: it may hold the key.
fn kept_key(key_file: &Path) -> Result<Option<String>> {
    let contents = match std::fs::read(key_file) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(serde_json::from_slice::<String>(&contents)
        .ok()
        .filter(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())))
}

/// One way only: enough to tell two apart, and nothing to read back.
fn digest(key: &str, value: &str) -> String {
    let hash = Sha256::new()
        .chain_update(key)
        .chain_update([0])
        .chain_update(value)
        .finalize();
    format!("{hash:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_that_cannot_be_had_is_said_once_and_names_no_path() {
        let directory = tempfile::tempdir().unwrap();
        let in_the_way = directory.path().join("in-the-way");
        std::fs::write(&in_the_way, "").unwrap();
        // A file where a directory has to be.
        let error = key(&in_the_way.join("key"), &in_the_way.join("lock")).unwrap_err();
        let warned = AtomicBool::new(false);
        let said = key_warning(&warned, &error).expect("said the first time");
        let path = directory.path().to_string_lossy().into_owned();
        assert!(!said.contains(&path), "{said}");
        assert_eq!(key_warning(&warned, &error), None, "said on every read");
    }
}
