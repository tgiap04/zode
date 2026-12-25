//! Whose a reading is, for the agents whose sign-in or key can change between
//! two reads: a hash of the most lasting thing the sign-in says of its account.
//! A token alone would do, but each renewal would then pass for another
//! account and take good numbers with it.

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{Outcome, usage_reading::AccountKey};

/// The key of the account that `parts` tell from every other.
pub(crate) fn account_key(parts: &[&str]) -> AccountKey {
    hashed(parts).into()
}

/// The key of an account of `scope` by each of `marks` that its sign-in has, the
/// most telling first.
pub(crate) fn account_by(scope: &str, marks: [Option<&str>; 3]) -> AccountKey {
    AccountKey::by(marks.map(|mark| {
        let mark = mark.filter(|mark| !mark.is_empty())?;
        Some(hashed(&[scope, mark]))
    }))
}

fn hashed(parts: &[&str]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        // With its length, so that no two lists of parts read the same.
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

/// The account a token names as its subject, `None` for one that is no JWT.
/// The signature is not checked: nothing is granted on what it says.
pub(crate) fn subject_of(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?.trim_end_matches('=');
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let payload: Value = serde_json::from_slice(&payload).ok()?;
    ["sub", "user_id"]
        .into_iter()
        .find_map(|claim| payload.get(claim)?.as_str())
        .filter(|subject| !subject.trim().is_empty())
        .map(str::to_string)
}

impl Outcome {
    /// Names whose the reading is, or who was asked where there is none.
    pub(crate) fn of_account(self, account: AccountKey) -> Self {
        match self {
            Self::Windows(mut reading) => {
                reading.account = Some(account);
                Self::Windows(reading)
            }
            Self::Keep(failure) => Self::Keep(failure.of_account(account)),
            // Neither leaves any numbers.
            Self::Clear(_) | Self::Absent => self,
        }
    }
}
