//! ZCode's sealed values, opened as its `systemCredentialCipher.ts` seals them.
//! Ported from Orca's `zcode-v2-plan-credentials.ts` (MIT).

use std::path::Path;

use aes_gcm::{Aes256Gcm, KeyInit as _, Nonce, aead::Aead as _};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    usage_machine::Machine,
    usage_secrets::Secret,
    zcode_credentials::{read_capped, user_path},
};

const SECRET_FILE_BYTES: std::ops::RangeInclusive<usize> = 32..=4096;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;

pub(crate) enum Refusal {
    Unreadable,
    OsKeychain,
}

type Key = Zeroizing<[u8; 32]>;

/// The text of `value`, which is sealed when it begins with `enc:`.
pub(crate) fn open(value: &str, machine: &Machine, folder: &Path) -> Result<Secret, Refusal> {
    if let Some(sealed) = value.strip_prefix("enc:v2:") {
        let mut parts = sealed.split(':');
        let (Some(keeper), Some(fingerprint), Some(payload), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Refusal::Unreadable);
        };
        let is_fingerprint = fingerprint.len() == 24
            && fingerprint
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !is_fingerprint || payload.is_empty() {
            return Err(Refusal::Unreadable);
        }
        match keeper {
            "env" => {}
            "os" => return Err(Refusal::OsKeychain),
            _ => return Err(Refusal::Unreadable),
        }
        let key = derived(&managed_secret(machine, folder)?);
        let own: String = Sha256::digest(*key)
            .iter()
            .take(12)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if own != fingerprint {
            return Err(Refusal::Unreadable);
        }
        return unseal(payload, &key);
    }
    if let Some(payload) = value.strip_prefix("enc:v1:") {
        return unseal(payload, &derived(&older_secret(machine)));
    }
    if value.starts_with("enc:") {
        return Err(Refusal::Unreadable);
    }
    Ok(Zeroizing::new(value.to_string()))
}

fn derived(secret: &str) -> Key {
    Zeroizing::new(Sha256::digest(secret.as_bytes()).into())
}

/// `nonce.tag.ciphertext`. Nothing is given unless the tag answers for it.
fn unseal(payload: &str, key: &Key) -> Result<Secret, Refusal> {
    let mut parts = payload.split('.').map(|part| URL_SAFE_NO_PAD.decode(part));
    let (Some(Ok(nonce)), Some(Ok(tag)), Some(Ok(mut sealed)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Refusal::Unreadable);
    };
    if nonce.len() != NONCE_BYTES || tag.len() != TAG_BYTES {
        return Err(Refusal::Unreadable);
    }
    // The cipher takes the tag at the end of the text.
    sealed.extend_from_slice(&tag);
    let plain = Aes256Gcm::new_from_slice(key.as_slice())
        .map_err(|_| Refusal::Unreadable)?
        .decrypt(Nonce::from_slice(&nonce), sealed.as_slice())
        .map(Zeroizing::new)
        .map_err(|_| Refusal::Unreadable)?;
    std::str::from_utf8(&plain)
        .map(|text| Zeroizing::new(text.to_string()))
        .map_err(|_| Refusal::Unreadable)
}

/// The secret `enc:v2:env:` values are sealed with.
fn managed_secret(machine: &Machine, folder: &Path) -> Result<Secret, Refusal> {
    let set = |name| machine.variable(name).filter(|value| !value.is_empty());
    match (
        set("ZCODE_CREDENTIAL_SECRET"),
        set("ZCODE_CREDENTIAL_SECRET_FILE"),
    ) {
        (Some(_), Some(_)) => Err(Refusal::Unreadable),
        (Some(secret), None) => Ok(secret),
        (None, named) => match named.and_then(|named| user_path(&named, &machine.home)) {
            Some(named) => secret_file(&named, false),
            None => secret_file(&folder.join("credential-secret"), true),
        },
    }
}

fn secret_file(
    path: &Path,
    #[cfg_attr(not(unix), allow(unused_variables))] must_be_private: bool,
) -> Result<Secret, Refusal> {
    // ZCode keeps its own file to its owner; one that others can read was not
    // written by it.
    #[cfg(unix)]
    if must_be_private {
        use std::os::unix::fs::PermissionsExt as _;
        let metadata = std::fs::metadata(path).map_err(|_| Refusal::Unreadable)?;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(Refusal::Unreadable);
        }
    }
    let content = read_capped(path, *SECRET_FILE_BYTES.end()).map_err(|_| Refusal::Unreadable)?;
    if !SECRET_FILE_BYTES.contains(&content.len()) {
        return Err(Refusal::Unreadable);
    }
    Ok(Zeroizing::new(
        String::from_utf8_lossy(&content).into_owned(),
    ))
}

/// What `enc:v1:` values are sealed with: a secret named in the environment,
/// else one made of facts about the machine.
fn older_secret(machine: &Machine) -> Secret {
    if let Some(named) = machine.variable("ZCODE_CREDENTIAL_SECRET")
        && !named.trim().is_empty()
    {
        return Zeroizing::new(named.trim().to_string());
    }
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    Zeroizing::new(format!(
        "zcode-credential-fallback:{platform}:{}:{}",
        machine.home.display(),
        machine.user
    ))
}
