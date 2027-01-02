//! The encryption format, which the web viewer reads and both are held to by
//! one vector file:
//!
//! - blob = nonce (12) ‖ ciphertext ‖ tag (16), AES-256-GCM, with
//!   `zode-share/v1/<kind>` as additional data.
//! - Without a password the key is the one in the link.
//! - With one, PBKDF2-HMAC-SHA-256 of the NFC password gives 64 bytes: the
//!   first 32 (`K_pw`) stay here, the last 32 (`verifier`) are what the server
//!   checks a reader against. The key is HKDF-SHA-256 of the link key with
//!   `K_pw` as salt, so neither the link nor the password alone opens it.

use std::num::NonZeroU32;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::error::Unspecified;
use ring::hkdf;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Serialize;
use unicode_normalization::UnicodeNormalization as _;
use zeroize::Zeroizing;

use crate::ShareKind;

const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const SALT_BYTES: usize = 16;
const TAG_BYTES: usize = 16;

/// How much longer a blob is than what it holds.
pub const BLOB_OVERHEAD: usize = NONCE_BYTES + TAG_BYTES;

pub(crate) const PASSWORD_ITERATIONS: u32 = 600_000;

/// What the server is told about a password: enough to check a reader, not to
/// decrypt.
#[derive(Serialize)]
pub(crate) struct PasswordMeta {
    pub(crate) salt: String,
    pub(crate) iterations: u32,
    pub(crate) verifier: String,
}

/// An encrypted blob and the key that goes into the link. No `Debug`.
pub(crate) struct Sealed {
    pub(crate) link_key: Zeroizing<String>,
    pub(crate) blob: Vec<u8>,
    pub(crate) password: Option<PasswordMeta>,
}

struct PasswordKeys {
    password_key: Zeroizing<[u8; KEY_BYTES]>,
    verifier: [u8; KEY_BYTES],
}

fn derive_password_keys(password: &str, salt: &[u8]) -> PasswordKeys {
    // Sized up front so that no shorter copy of the password is left behind by
    // a reallocation. NFC at most triples the UTF-8 length.
    let mut normalized = Zeroizing::new(String::with_capacity(password.len() * 3));
    normalized.extend(password.nfc());
    let mut derived = Zeroizing::new([0; KEY_BYTES * 2]);
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::MIN.saturating_add(PASSWORD_ITERATIONS - 1),
        salt,
        normalized.as_bytes(),
        &mut *derived,
    );
    let mut password_key = Zeroizing::new([0; KEY_BYTES]);
    let mut verifier = [0; KEY_BYTES];
    let (first, second) = derived.split_at(KEY_BYTES);
    password_key.copy_from_slice(first);
    verifier.copy_from_slice(second);
    PasswordKeys {
        password_key,
        verifier,
    }
}

fn content_key(
    link_key: &[u8; KEY_BYTES],
    password_key: &[u8; KEY_BYTES],
) -> Result<Zeroizing<[u8; KEY_BYTES]>, Unspecified> {
    let mut key = Zeroizing::new([0; KEY_BYTES]);
    hkdf::Salt::new(hkdf::HKDF_SHA256, password_key)
        .extract(link_key)
        .expand(&[b"zode-share/v1/key"], hkdf::HKDF_SHA256)?
        .fill(&mut *key)?;
    Ok(key)
}

fn cipher(key: &[u8; KEY_BYTES]) -> Result<LessSafeKey, Unspecified> {
    UnboundKey::new(&AES_256_GCM, key).map(LessSafeKey::new)
}

fn additional_data(kind: &str) -> Aad<Vec<u8>> {
    Aad::from(format!("zode-share/v1/{kind}").into_bytes())
}

/// [`seal`] with everything random handed in, which is how the vector is
/// reproduced. Outside tests nothing may choose a key or a nonce.
fn seal_with(
    kind: ShareKind,
    plaintext: &[u8],
    link_key: &[u8; KEY_BYTES],
    nonce: [u8; NONCE_BYTES],
    password: Option<(&str, [u8; SALT_BYTES])>,
) -> Result<Sealed, Unspecified> {
    let (key, password) = match password {
        Some((password, salt)) => {
            let keys = derive_password_keys(password, &salt);
            let meta = PasswordMeta {
                salt: URL_SAFE_NO_PAD.encode(salt),
                iterations: PASSWORD_ITERATIONS,
                verifier: URL_SAFE_NO_PAD.encode(keys.verifier),
            };
            (content_key(link_key, &keys.password_key)?, Some(meta))
        }
        None => (Zeroizing::new(*link_key), None),
    };

    // Encrypted where it lies, in a buffer that already has room for the tag,
    // so the plaintext is never left behind in a reallocation.
    let mut blob = Zeroizing::new(Vec::with_capacity(plaintext.len() + BLOB_OVERHEAD));
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(plaintext);
    let tag = cipher(&key)?.seal_in_place_separate_tag(
        Nonce::assume_unique_for_key(nonce),
        additional_data(kind.as_str()),
        blob.get_mut(NONCE_BYTES..).ok_or(Unspecified)?,
    )?;
    blob.extend_from_slice(tag.as_ref());

    Ok(Sealed {
        link_key: Zeroizing::new(URL_SAFE_NO_PAD.encode(link_key)),
        blob: std::mem::take(&mut *blob),
        password,
    })
}

/// Encrypts `plaintext` under a fresh key, nonce and salt.
pub(crate) fn seal(
    kind: ShareKind,
    plaintext: &[u8],
    password: Option<&str>,
) -> Result<Sealed, Unspecified> {
    let random = SystemRandom::new();
    let mut link_key = Zeroizing::new([0; KEY_BYTES]);
    let mut nonce = [0; NONCE_BYTES];
    let mut salt = [0; SALT_BYTES];
    random.fill(&mut *link_key)?;
    random.fill(&mut nonce)?;
    random.fill(&mut salt)?;
    seal_with(
        kind,
        plaintext,
        &link_key,
        nonce,
        password.map(|password| (password, salt)),
    )
}

/// What a reader does with a link: the editor never opens one, so this exists
/// to test what was sealed. `None` when the key, the password or the blob is
/// wrong.
#[cfg(any(test, feature = "test-support"))]
pub fn open(
    kind: &str,
    link_key: &str,
    password: Option<(&str, &str)>,
    blob: &[u8],
) -> Option<Vec<u8>> {
    let link_key: [u8; KEY_BYTES] = URL_SAFE_NO_PAD.decode(link_key).ok()?.try_into().ok()?;
    let key = match password {
        Some((password, salt)) => {
            let salt = URL_SAFE_NO_PAD.decode(salt).ok()?;
            let keys = derive_password_keys(password, &salt);
            content_key(&link_key, &keys.password_key).ok()?
        }
        None => Zeroizing::new(link_key),
    };
    let (nonce, sealed) = blob.split_at_checked(NONCE_BYTES)?;
    let mut buffer = sealed.to_vec();
    let length = cipher(&key)
        .ok()?
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).ok()?,
            additional_data(kind),
            &mut buffer,
        )
        .ok()?
        .len();
    buffer.truncate(length);
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const VECTOR: &[u8] = include_bytes!("../tests/vectors/share-v1.json");
    /// The same constant the web repository asserts, so editing one copy of
    /// the vector turns a test red.
    const VECTOR_SHA_256: &str = "7d80bd4c3623f7a124accc4a7443338e15b9dcba00ac02dd9fed49270df848fd";

    fn vector() -> Value {
        serde_json::from_slice(VECTOR).expect("the vector is JSON")
    }

    fn text<'a>(value: &'a Value, name: &str) -> &'a str {
        value[name].as_str().expect("a string in the vector")
    }

    fn bytes<const LENGTH: usize>(value: &Value, name: &str) -> [u8; LENGTH] {
        URL_SAFE_NO_PAD
            .decode(text(value, name))
            .expect("base64url")
            .try_into()
            .expect("the expected length")
    }

    fn sealed_as_the_vector(name: &str, password_field: Option<&str>) -> Sealed {
        let vector = vector();
        let case = &vector[name];
        let password = password_field.map(|field| (text(case, field), bytes(case, "salt")));
        seal_with(
            ShareKind::Query,
            text(&vector, "plaintext").as_bytes(),
            &bytes(case, "linkKey"),
            bytes(case, "nonce"),
            password,
        )
        .expect("seals")
    }

    #[test]
    fn the_vector_file_is_the_shared_one() {
        let digest = ring::digest::digest(&ring::digest::SHA256, VECTOR);
        let hex: String = digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hex, VECTOR_SHA_256);
    }

    #[test]
    fn sealing_without_a_password_gives_the_vectors_blob_and_link_key() {
        let vector = vector();
        let sealed = sealed_as_the_vector("plain", None);
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&sealed.blob),
            text(&vector["plain"], "blob")
        );
        assert_eq!(*sealed.link_key, text(&vector["plain"], "linkKey"));
        assert!(sealed.password.is_none());
    }

    #[test]
    fn the_password_derivation_matches_the_vector() {
        let vector = vector();
        let case = &vector["password"];
        let keys = derive_password_keys(text(case, "password"), &bytes::<16>(case, "salt"));
        assert_eq!(*keys.password_key, bytes(case, "passwordKey"));
        assert_eq!(keys.verifier, bytes(case, "verifier"));
        let key = content_key(&bytes(case, "linkKey"), &keys.password_key).expect("derives");
        assert_eq!(*key, bytes(case, "contentKey"));
    }

    #[test]
    fn a_password_typed_decomposed_is_the_same_password() {
        let vector = vector();
        let case = &vector["password"];
        assert_ne!(text(case, "password"), text(case, "passwordDecomposed"));
        for field in ["password", "passwordDecomposed"] {
            let sealed = sealed_as_the_vector("password", Some(field));
            assert_eq!(URL_SAFE_NO_PAD.encode(&sealed.blob), text(case, "blob"));
            let meta = sealed.password.expect("told to the server");
            assert_eq!(meta.salt, text(case, "salt"));
            assert_eq!(meta.iterations, 600_000);
            assert_eq!(meta.verifier, text(case, "verifier"));
        }
    }

    #[test]
    fn the_vector_blobs_open_back_to_the_plaintext() {
        let vector = vector();
        let plaintext = text(&vector, "plaintext").as_bytes();
        let blob = |name: &str| {
            URL_SAFE_NO_PAD
                .decode(text(&vector[name], "blob"))
                .expect("base64url")
        };
        let plain = &vector["plain"];
        assert_eq!(
            open("query", text(plain, "linkKey"), None, &blob("plain")).as_deref(),
            Some(plaintext)
        );
        let case = &vector["password"];
        let password = Some((text(case, "password"), text(case, "salt")));
        assert_eq!(
            open("query", text(case, "linkKey"), password, &blob("password")).as_deref(),
            Some(plaintext)
        );
    }

    #[test]
    fn nothing_but_the_right_key_kind_password_and_bytes_opens_a_blob() {
        let sealed = seal(ShareKind::Query, b"rows", None).expect("seals");
        let key = sealed.link_key.as_str();
        assert_eq!(
            open("query", key, None, &sealed.blob).as_deref(),
            Some(b"rows".as_slice())
        );
        let other = seal(ShareKind::Query, b"rows", None).expect("seals");
        assert_eq!(open("query", &other.link_key, None, &sealed.blob), None);
        assert_eq!(open("patch", key, None, &sealed.blob), None);
        for index in [0, 12, sealed.blob.len().saturating_sub(1)] {
            let mut tampered = sealed.blob.clone();
            if let Some(byte) = tampered.get_mut(index) {
                *byte ^= 1;
            }
            assert_eq!(open("query", key, None, &tampered), None, "byte {index}");
        }

        let locked = seal(ShareKind::Query, b"rows", Some("right")).expect("seals");
        let meta = locked.password.as_ref().expect("told to the server");
        let open_with = |password| open("query", &locked.link_key, password, &locked.blob);
        assert_eq!(
            open_with(Some(("right", meta.salt.as_str()))).as_deref(),
            Some(b"rows".as_slice())
        );
        assert_eq!(open_with(Some(("wrong", meta.salt.as_str()))), None);
        assert_eq!(open_with(None), None, "the link alone must not open it");
    }

    #[test]
    fn every_link_gets_its_own_key_nonce_and_salt() {
        let first = seal(ShareKind::Query, b"rows", Some("same")).expect("seals");
        let second = seal(ShareKind::Query, b"rows", Some("same")).expect("seals");
        assert_ne!(*first.link_key, *second.link_key);
        assert_ne!(first.blob.get(..12), second.blob.get(..12));
        let salt = |sealed: &Sealed| sealed.password.as_ref().map(|meta| meta.salt.clone());
        assert_ne!(salt(&first), salt(&second));
        assert_eq!(first.blob.len(), 4 + BLOB_OVERHEAD);
    }
}
