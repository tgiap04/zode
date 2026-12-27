use std::path::{Path, PathBuf};

use aes::cipher::{BlockDecryptMut as _, KeyIvInit as _, block_padding::Pkcs7};
use anyhow::{Context as _, Result};
use i18n::{mark, tr_message};
use ring::{aead, digest, pbkdf2};
use rusqlite::{Connection, Row, types::Value};
use zeroize::Zeroizing;

use super::{
    BrowserProfile, Collector, Cookie, InstalledBrowser, Kind, SameSite, SystemFolders, read_copy,
    unreadable_database,
};

/// Seconds from 1601, where Chromium counts from, to 1970.
const CHROMIUM_EPOCH: i64 = 11_644_473_600;
/// From this database version on, a value starts with the hash of its domain.
const HOST_HASH_VERSION: i64 = 24;

type BlockKey = Zeroizing<[u8; 16]>;

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
enum Keys {
    /// Windows: AES-256-GCM.
    Gcm(Zeroizing<Vec<u8>>),
    /// macOS and Linux: AES-128-CBC.
    Cbc {
        v10: BlockKey,
        v11: Option<BlockKey>,
        /// Linux browsers used an empty password when their keyring gave them one.
        empty_password: Option<BlockKey>,
    },
}

struct Browser {
    kind: Kind,
    label: &'static str,
    windows: &'static str,
    macos: &'static str,
    linux: &'static str,
    flatpak: &'static str,
    snap: Option<&'static str>,
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    keychain_service: &'static str,
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    keychain_account: &'static str,
    /// The `application` attributes its Linux keyring item may carry.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    applications: &'static [&'static str],
}

const BROWSERS: [Browser; 5] = [
    Browser {
        kind: Kind::Chrome,
        label: "Google Chrome",
        windows: "Google/Chrome/User Data",
        macos: "Google/Chrome",
        linux: "google-chrome",
        flatpak: "com.google.Chrome",
        snap: None,
        keychain_service: "Chrome Safe Storage",
        keychain_account: "Chrome",
        applications: &["chrome"],
    },
    Browser {
        kind: Kind::Edge,
        label: "Microsoft Edge",
        windows: "Microsoft/Edge/User Data",
        macos: "Microsoft Edge",
        linux: "microsoft-edge",
        flatpak: "com.microsoft.Edge",
        snap: None,
        keychain_service: "Microsoft Edge Safe Storage",
        keychain_account: "Microsoft Edge",
        applications: &["chromium", "microsoft-edge"],
    },
    Browser {
        kind: Kind::Brave,
        label: "Brave",
        windows: "BraveSoftware/Brave-Browser/User Data",
        macos: "BraveSoftware/Brave-Browser",
        linux: "BraveSoftware/Brave-Browser",
        flatpak: "com.brave.Browser",
        snap: Some("snap/brave/current/.config/BraveSoftware/Brave-Browser"),
        keychain_service: "Brave Safe Storage",
        keychain_account: "Brave",
        applications: &["brave"],
    },
    Browser {
        kind: Kind::Chromium,
        label: "Chromium",
        windows: "Chromium/User Data",
        macos: "Chromium",
        linux: "chromium",
        flatpak: "org.chromium.Chromium",
        snap: Some("snap/chromium/common/chromium"),
        keychain_service: "Chromium Safe Storage",
        keychain_account: "Chromium",
        applications: &["chromium"],
    },
    Browser {
        kind: Kind::Vivaldi,
        label: "Vivaldi",
        windows: "Vivaldi/User Data",
        macos: "Vivaldi",
        linux: "vivaldi",
        flatpak: "com.vivaldi.Vivaldi",
        snap: Some("snap/vivaldi/current/.config/vivaldi"),
        keychain_service: "Vivaldi Safe Storage",
        keychain_account: "Vivaldi",
        applications: &["chrome"],
    },
];

fn user_data_folder(browser: &Browser, folders: &SystemFolders) -> PathBuf {
    if cfg!(target_os = "windows") {
        folders.local_app_data.join(browser.windows)
    } else if cfg!(target_os = "macos") {
        folders
            .home
            .join("Library/Application Support")
            .join(browser.macos)
    } else {
        let native = folders.config_home.join(browser.linux);
        let flatpak = folders
            .home
            .join(".var/app")
            .join(browser.flatpak)
            .join("config")
            .join(browser.linux);
        let snap = browser.snap.map(|snap| folders.home.join(snap));
        // Whichever install was used last.
        [Some(native.clone()), Some(flatpak), snap]
            .into_iter()
            .flatten()
            .filter_map(|folder| {
                let used = folder
                    .join("Local State")
                    .metadata()
                    .ok()?
                    .modified()
                    .ok()?;
                Some((used, folder))
            })
            .max_by_key(|(used, _)| *used)
            .map_or(native, |(_, folder)| folder)
    }
}

pub(super) fn installed(folders: &SystemFolders) -> Vec<InstalledBrowser> {
    BROWSERS
        .iter()
        .filter_map(|browser| {
            let root = user_data_folder(browser, folders);
            // An unset environment variable must not turn into the working directory.
            if !root.is_absolute() {
                return None;
            }
            let profiles = profiles(&root);
            (!profiles.is_empty()).then(|| InstalledBrowser {
                label: browser.label,
                profiles,
                kind: browser.kind,
                root,
            })
        })
        .collect()
}

/// The profiles that have cookies, named as the browser names them.
fn profiles(root: &Path) -> Vec<BrowserProfile> {
    let state: Option<serde_json::Value> = std::fs::read(root.join("Local State"))
        .ok()
        .and_then(|contents| serde_json::from_slice(&contents).ok());
    let known = state
        .as_ref()
        .and_then(|state| state.pointer("/profile/info_cache"))
        .and_then(|cache| cache.as_object());
    let named: Vec<(&str, Option<&str>, Option<&str>)> = match known {
        Some(known) if !known.is_empty() => known
            .iter()
            .map(|(directory, details)| {
                let text = |key: &str| {
                    details
                        .get(key)
                        .and_then(|value| value.as_str())
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                };
                (directory.as_str(), text("name"), text("user_name"))
            })
            .collect(),
        _ => vec![("Default", None, None)],
    };
    named
        .into_iter()
        // The name becomes part of a path.
        .filter(|(directory, _, _)| {
            !directory.is_empty()
                && *directory != "."
                && !directory.contains("..")
                && !directory.contains(['/', '\\', ':', '\0'])
        })
        .filter_map(|(directory, name, account)| {
            let folder = root.join(directory);
            cookie_database(&folder)?;
            Some(BrowserProfile {
                name: name.unwrap_or(directory).to_string(),
                account: account.map(str::to_string),
                directory: folder,
            })
        })
        .collect()
}

fn cookie_database(profile: &Path) -> Option<PathBuf> {
    [profile.join("Network/Cookies"), profile.join("Cookies")]
        .into_iter()
        .find(|database| database.is_file())
}

pub(super) fn read_profile(
    kind: Kind,
    root: &Path,
    profile: &Path,
    label: &str,
    collector: &mut Collector,
) -> Result<()> {
    let database = cookie_database(profile).with_context(|| {
        tr_message!(
            "{browser} has no cookies for this profile.",
            browser = label
        )
    })?;
    let browser = BROWSERS
        .iter()
        .find(|browser| browser.kind == kind)
        .context(mark("Zode does not know how to read that browser."))?;
    read_database(&database, label, collector, || platform_keys(browser, root))
}

/// A row that is wanted, with its value still sealed if it was.
struct Candidate {
    cookie: Cookie,
    sealed: Vec<u8>,
}

/// `keys` is only asked for when a value needs one, because asking can put a
/// keychain prompt in front of the person.
fn read_database(
    database: &Path,
    label: &str,
    collector: &mut Collector,
    keys: impl FnOnce() -> Result<Keys>,
) -> Result<()> {
    let (version, candidates) = read_copy(database, label, |connection| {
        let candidates =
            candidates(connection, collector).with_context(|| unreadable_database(label))?;
        Ok((database_version(connection), candidates))
    })?;
    let mut ask_for_keys = Some(keys);
    let mut keys = None;
    for Candidate { mut cookie, sealed } in candidates {
        if cookie.value.is_empty() && !sealed.is_empty() {
            if sealed.starts_with(b"v20") {
                collector.imported.skipped.app_bound += 1;
                continue;
            }
            if !sealed.starts_with(b"v10") && !sealed.starts_with(b"v11") {
                collector.imported.skipped.undecryptable += 1;
                continue;
            }
            if let Some(ask) = ask_for_keys.take() {
                keys = Some(ask()?);
            }
            let value = keys
                .as_ref()
                .and_then(|keys| decrypt(keys, &sealed, &cookie.domain, version));
            let Some(value) = value else {
                collector.imported.skipped.undecryptable += 1;
                continue;
            };
            cookie.value = value;
        }
        collector.push(cookie);
    }
    Ok(())
}

fn database_version(connection: &Connection) -> Option<i64> {
    let version = connection.query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
        row.get::<_, Value>(0)
    });
    match version {
        Ok(Value::Integer(version)) => Some(version),
        Ok(Value::Text(version)) => version.parse().ok(),
        Ok(_) => None,
        Err(error) => {
            log::debug!("the cookie database states no version: {error}");
            None
        }
    }
}

fn candidates(
    connection: &Connection,
    collector: &mut Collector,
) -> rusqlite::Result<Vec<Candidate>> {
    let partitions = connection
        .prepare("SELECT * FROM cookies LIMIT 0")?
        .column_names()
        .contains(&"top_frame_site_key");
    let partition_column = if partitions {
        "top_frame_site_key"
    } else {
        "''"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT host_key, name, value, encrypted_value, path, expires_utc, is_secure, \
         is_httponly, samesite, {partition_column} FROM cookies"
    ))?;
    let mut rows = statement.query([])?;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next()? {
        let (candidate, partition) = match candidate(row) {
            Ok(candidate) => candidate,
            Err(error) => {
                // The error names a column and its type, never what is in it.
                log::debug!("skipping an unreadable cookie row: {error}");
                collector.imported.skipped.unreadable += 1;
                continue;
            }
        };
        let cookie = &candidate.cookie;
        if !collector.admit(&cookie.domain, &cookie.name, cookie.expires) {
            continue;
        }
        if !partition.is_empty() {
            collector.imported.skipped.partitioned += 1;
            continue;
        }
        candidates.push(candidate);
    }
    Ok(candidates)
}

fn candidate(row: &Row) -> rusqlite::Result<(Candidate, String)> {
    let expires_utc: i64 = row.get(5)?;
    let cookie = Cookie {
        domain: row.get(0)?,
        name: row.get(1)?,
        value: row.get(2)?,
        path: row.get(4)?,
        expires: (expires_utc != 0).then(|| expires_utc / 1_000_000 - CHROMIUM_EPOCH),
        secure: row.get(6)?,
        http_only: row.get(7)?,
        same_site: match row.get::<_, i64>(8)? {
            0 => Some(SameSite::None),
            1 => Some(SameSite::Lax),
            2 => Some(SameSite::Strict),
            _ => None,
        },
    };
    let sealed = row.get(3)?;
    Ok((Candidate { cookie, sealed }, row.get(9)?))
}

/// `None` when the value was sealed with a key other than ours.
fn decrypt(keys: &Keys, sealed: &[u8], host: &str, version: Option<i64>) -> Option<String> {
    let (prefix, body) = sealed.split_first_chunk::<3>()?;
    let host_hash = digest::digest(&digest::SHA256, host.as_bytes());
    let hashed = version.is_none_or(|version| version >= HOST_HASH_VERSION);
    // The plaintext without its domain hash, and whether that hash proved the key.
    let strip = |plaintext: Zeroizing<Vec<u8>>| -> Option<(Vec<u8>, bool)> {
        if !hashed {
            return Some((plaintext.to_vec(), false));
        }
        match plaintext.strip_prefix(host_hash.as_ref()) {
            Some(value) => Some((value.to_vec(), true)),
            None => version.is_none().then(|| (plaintext.to_vec(), false)),
        }
    };
    let (value, proven) = match keys {
        Keys::Gcm(key) => {
            let (value, _) = strip(open_gcm(key, body)?)?;
            (value, true)
        }
        Keys::Cbc {
            v10,
            v11,
            empty_password,
        } => {
            let key = if prefix == b"v10" {
                Some(v10)
            } else {
                v11.as_ref()
            };
            let value = key.and_then(|key| open_cbc(key, body)).and_then(strip);
            match value {
                Some((value, true)) => (value, true),
                // CBC cannot tell a wrong key by itself, so the empty password
                // only counts when the domain hash confirms it.
                value => empty_password
                    .as_ref()
                    .filter(|_| hashed)
                    .and_then(|key| open_cbc(key, body))
                    .and_then(strip)
                    .filter(|(_, proven)| *proven)
                    .or(value)?,
            }
        }
    };
    match String::from_utf8(value) {
        Ok(value) => Some(value),
        // Raw octets are a real value when the key is known to be right.
        Err(error) if proven => Some(error.into_bytes().into_iter().map(char::from).collect()),
        Err(_) => None,
    }
}

fn open_gcm(key: &[u8], body: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, key).ok()?);
    let (nonce, sealed) = body.split_first_chunk::<{ aead::NONCE_LEN }>()?;
    let mut buffer = Zeroizing::new(sealed.to_vec());
    let length = key
        .open_in_place(
            aead::Nonce::assume_unique_for_key(*nonce),
            aead::Aad::empty(),
            &mut buffer,
        )
        .ok()?
        .len();
    buffer.truncate(length);
    Some(buffer)
}

fn open_cbc(key: &BlockKey, body: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    cbc::Decryptor::<aes::Aes128>::new(&(**key).into(), &[b' '; 16].into())
        .decrypt_padded_vec_mut::<Pkcs7>(body)
        .ok()
        .map(Zeroizing::new)
}

fn block_key(password: &[u8], iterations: u32) -> BlockKey {
    let mut key = Zeroizing::new([0; 16]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA1,
        std::num::NonZeroU32::new(iterations).unwrap_or(std::num::NonZeroU32::MIN),
        b"saltysalt",
        password,
        key.as_mut_slice(),
    );
    key
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_keys(password: &[u8]) -> Keys {
    Keys::Cbc {
        v10: block_key(password, 1003),
        v11: None,
        empty_password: None,
    }
}

/// `v10` uses a fixed password; `v11` the one the keyring holds.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_keys(password: Option<&[u8]>) -> Keys {
    Keys::Cbc {
        v10: block_key(b"peanuts", 1),
        v11: password.map(|password| block_key(password, 1)),
        empty_password: Some(block_key(b"", 1)),
    }
}

#[cfg(target_os = "windows")]
fn platform_keys(browser: &Browser, root: &Path) -> Result<Keys> {
    windows_keys(root, browser.label)
}

#[cfg(target_os = "windows")]
fn windows_keys(root: &Path, label: &str) -> Result<Keys> {
    use base64::Engine as _;

    let failed = || {
        tr_message!(
            "Could not read {label}'s cookie key. Sign in to Windows as the person who uses \
             {label} and try again.",
            label
        )
    };
    let state = std::fs::read(root.join("Local State")).with_context(failed)?;
    let state: serde_json::Value = serde_json::from_slice(&state).with_context(failed)?;
    let wrapped = state
        .pointer("/os_crypt/encrypted_key")
        .and_then(|key| key.as_str())
        .and_then(|key| base64::engine::general_purpose::STANDARD.decode(key).ok())
        .with_context(failed)?;
    let protected = wrapped.strip_prefix(b"DPAPI").with_context(failed)?;
    let key = unprotect(protected).with_context(failed)?;
    if key.len() != 32 {
        anyhow::bail!(failed());
    }
    Ok(Keys::Gcm(key))
}

/// Undoes DPAPI, which only the Windows account that sealed the data can do.
#[cfg(target_os = "windows")]
fn unprotect(protected: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
        },
    };

    let mut protected = protected.to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(protected.len())?,
        pbData: protected.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points at `protected`, which outlives the call. On success
    // `output` describes `cbData` bytes allocated by Windows, which are copied,
    // wiped and then released once with `LocalFree`.
    let key = unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )?;
        let length = output.cbData as usize;
        let key = Zeroizing::new(std::slice::from_raw_parts(output.pbData, length).to_vec());
        std::ptr::write_bytes(output.pbData, 0, length);
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        key
    };
    Ok(key)
}

#[cfg(target_os = "macos")]
fn platform_keys(browser: &Browser, _root: &Path) -> Result<Keys> {
    let failed = || {
        tr_message!(
            "Could not read {browser}'s cookie key from the keychain. Allow access when macOS asks, \
             then try again.",
            browser = browser.label
        )
    };
    let mut command = util::command::new_command("/usr/bin/security");
    command.args([
        "find-generic-password",
        "-w",
        "-s",
        browser.keychain_service,
        "-a",
        browser.keychain_account,
    ]);
    let output = futures::executor::block_on(command.output()).with_context(failed)?;
    let printed = Zeroizing::new(output.stdout);
    if !output.status.success() {
        anyhow::bail!(failed());
    }
    let password = printed.strip_suffix(b"\n").unwrap_or(&printed);
    Ok(macos_keys(password))
}

#[cfg(target_os = "linux")]
fn platform_keys(browser: &Browser, _root: &Path) -> Result<Keys> {
    // Without a keyring the `v10` cookies can still be read; the rest are counted.
    let password = match futures::executor::block_on(keyring_password(browser)) {
        Ok(password) => password,
        Err(error) => {
            log::warn!(
                "could not ask the keyring for {}'s cookie key: {error}",
                browser.label
            );
            None
        }
    };
    Ok(linux_keys(
        password.as_ref().map(|password| password.as_slice()),
    ))
}

#[cfg(target_os = "linux")]
async fn keyring_password(
    browser: &Browser,
) -> Result<Option<Zeroizing<Vec<u8>>>, oo7::dbus::Error> {
    use std::collections::HashMap;

    let service = oo7::dbus::Service::new().await?;
    let by_name = HashMap::from([
        ("service", browser.keychain_service),
        ("account", browser.keychain_account),
    ]);
    let by_application = browser
        .applications
        .iter()
        .map(|application| HashMap::from([("application", *application)]));
    let collections = service.collections().await?;
    for attributes in std::iter::once(by_name).chain(by_application) {
        for collection in &collections {
            for item in collection.search_items(&attributes).await? {
                // The person may dismiss this prompt; the other items still count.
                if item.is_locked().await? {
                    if let Err(error) = item.unlock(None).await {
                        log::warn!("a keyring item stayed locked: {error}");
                        continue;
                    }
                }
                let secret = item.secret().await?;
                if !secret.as_bytes().is_empty() {
                    return Ok(Some(Zeroizing::new(secret.as_bytes().to_vec())));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn platform_keys(_browser: &Browser, _root: &Path) -> Result<Keys> {
    Ok(linux_keys(None))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::cookies::{Imported, SameSite, SiteFilter};
    use aes::cipher::{BlockEncryptMut as _, block_padding::Pkcs7};
    use ring::{aead, digest, pbkdf2};
    use rusqlite::Connection;

    const NOW: i64 = 1_800_000_000;
    const CHROMIUM_EPOCH: i64 = 11_644_473_600;

    pub(in crate::cookies) struct Row {
        pub host: String,
        pub name: String,
        pub value: String,
        pub encrypted: Vec<u8>,
        pub expires_utc: i64,
        pub same_site: i64,
        pub top_frame_site_key: String,
    }

    impl Row {
        pub(in crate::cookies) fn new(host: &str, name: &str) -> Self {
            Self {
                host: host.into(),
                name: name.into(),
                value: String::new(),
                encrypted: Vec::new(),
                expires_utc: 0,
                same_site: -1,
                top_frame_site_key: String::new(),
            }
        }
    }

    fn insert(connection: &Connection, row: &Row) -> Result<()> {
        connection.execute(
            "INSERT INTO cookies (host_key, top_frame_site_key, name, value, encrypted_value, path, \
             expires_utc, is_secure, is_httponly, samesite) \
             VALUES (?1, ?2, ?3, ?4, ?5, '/app', ?6, 1, 0, ?7)",
            rusqlite::params![
                row.host,
                row.top_frame_site_key,
                row.name,
                row.value,
                row.encrypted,
                row.expires_utc,
                row.same_site
            ],
        )?;
        Ok(())
    }

    pub(in crate::cookies) fn database(
        path: &Path,
        version: &str,
        rows: &[Row],
    ) -> Result<Connection> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "CREATE TABLE meta(key TEXT NOT NULL UNIQUE PRIMARY KEY, value TEXT);
             CREATE TABLE cookies(host_key TEXT NOT NULL, top_frame_site_key TEXT NOT NULL,
                 name TEXT NOT NULL, value TEXT NOT NULL, encrypted_value BLOB NOT NULL,
                 path TEXT NOT NULL, expires_utc INTEGER NOT NULL, is_secure INTEGER NOT NULL,
                 is_httponly INTEGER NOT NULL, samesite INTEGER NOT NULL);",
        )?;
        connection.execute("INSERT INTO meta VALUES ('version', ?1)", [version])?;
        for row in rows {
            insert(&connection, row)?;
        }
        Ok(connection)
    }

    pub(in crate::cookies) fn with_host_hash(host: &str, value: &[u8]) -> Vec<u8> {
        let mut bytes = digest::digest(&digest::SHA256, host.as_bytes())
            .as_ref()
            .to_vec();
        bytes.extend_from_slice(value);
        bytes
    }

    pub(in crate::cookies) fn gcm_seal(
        key: &[u8; 32],
        version: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let key = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, key)
                .map_err(|_| anyhow::anyhow!("bad test key"))?,
        );
        let nonce = [3u8; 12];
        let mut body = plaintext.to_vec();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut body,
        )
        .map_err(|_| anyhow::anyhow!("sealing failed"))?;
        Ok([version, &nonce, &body].concat())
    }

    fn block_key(password: &[u8], iterations: u32) -> Result<[u8; 16]> {
        let mut key = [0u8; 16];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA1,
            std::num::NonZeroU32::new(iterations).ok_or_else(|| anyhow::anyhow!("zero"))?,
            b"saltysalt",
            password,
            &mut key,
        );
        Ok(key)
    }

    fn cbc_seal(key: &[u8; 16], version: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let body = cbc::Encryptor::<aes::Aes128>::new(key.into(), &[b' '; 16].into())
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext);
        [version, &body].concat()
    }

    fn collect(
        database: &Path,
        sites: &SiteFilter,
        keys: impl FnOnce() -> Result<Keys>,
    ) -> Result<Imported> {
        let mut collector = Collector::new(sites, NOW);
        read_database(database, "Google Chrome", &mut collector, keys)?;
        Ok(collector.imported)
    }

    fn values(imported: &Imported) -> Vec<(&str, &str)> {
        imported
            .cookies
            .iter()
            .map(|cookie| (cookie.name.as_str(), cookie.value.as_str()))
            .collect()
    }

    fn gcm(key: [u8; 32]) -> impl FnOnce() -> Result<Keys> {
        move || Ok(Keys::Gcm(Zeroizing::new(key.to_vec())))
    }

    fn no_key() -> Result<Keys> {
        anyhow::bail!("Could not read the key.")
    }

    #[test]
    fn gcm_values_are_decrypted_and_the_domain_hash_is_checked_and_removed() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let key = [9u8; 32];
        let sealed =
            |host: &str, value: &[u8]| gcm_seal(&key, b"v10", &with_host_hash(host, value));
        database(
            &path,
            "24",
            &[
                Row {
                    encrypted: sealed("a.com", b"good")?,
                    ..Row::new("a.com", "good")
                },
                Row {
                    encrypted: sealed("evil.com", b"moved")?,
                    ..Row::new("a.com", "other-domain")
                },
                Row {
                    encrypted: gcm_seal(&[1u8; 32], b"v10", &with_host_hash("a.com", b"x"))?,
                    ..Row::new("a.com", "other-key")
                },
                Row {
                    encrypted: b"v99whatever".to_vec(),
                    ..Row::new("a.com", "unknown-version")
                },
                Row {
                    encrypted: b"v10".to_vec(),
                    ..Row::new("a.com", "truncated")
                },
                Row {
                    value: "plain".into(),
                    ..Row::new("a.com", "unencrypted")
                },
                Row {
                    encrypted: sealed("a.com", &[0x66, 0xff])?,
                    ..Row::new("a.com", "raw-octets")
                },
            ],
        )?;
        let imported = collect(&path, &SiteFilter::All, gcm(key))?;
        assert_eq!(
            values(&imported),
            [
                ("good", "good"),
                ("unencrypted", "plain"),
                ("raw-octets", "f\u{ff}")
            ]
        );
        assert_eq!(imported.skipped.undecryptable, 4);
        assert_eq!(imported.skipped.total(), 4);
        Ok(())
    }

    #[test]
    fn app_bound_cookies_are_counted_without_asking_for_a_key() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        database(
            &path,
            "24",
            &[Row {
                encrypted: b"v20somethingsealed".to_vec(),
                ..Row::new("a.com", "bound")
            }],
        )?;
        let imported = collect(&path, &SiteFilter::All, no_key)?;
        assert!(imported.cookies.is_empty());
        assert_eq!(imported.skipped.app_bound, 1);
        Ok(())
    }

    #[test]
    fn a_key_that_cannot_be_read_is_an_error() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        database(
            &path,
            "24",
            &[Row {
                encrypted: b"v10somethingsealed".to_vec(),
                ..Row::new("a.com", "sealed")
            }],
        )?;
        let error = collect(&path, &SiteFilter::All, no_key)
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some("Could not read the key."));
        Ok(())
    }

    #[test]
    fn linux_values_use_the_fixed_keyring_and_empty_passwords() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let fixed = block_key(b"peanuts", 1)?;
        let keyring = block_key(b"from-the-keyring", 1)?;
        let empty = block_key(b"", 1)?;
        let hashed = |value: &[u8]| with_host_hash("a.com", value);
        database(
            &path,
            "24",
            &[
                Row {
                    encrypted: cbc_seal(&fixed, b"v10", &hashed(b"ten")),
                    ..Row::new("a.com", "ten")
                },
                Row {
                    encrypted: cbc_seal(&keyring, b"v11", &hashed(b"eleven")),
                    ..Row::new("a.com", "eleven")
                },
                Row {
                    encrypted: cbc_seal(&empty, b"v10", &hashed(b"ten-empty")),
                    ..Row::new("a.com", "ten-empty")
                },
                Row {
                    encrypted: cbc_seal(&empty, b"v11", &hashed(b"eleven-empty")),
                    ..Row::new("a.com", "eleven-empty")
                },
            ],
        )?;
        let imported = collect(&path, &SiteFilter::All, || {
            Ok(linux_keys(Some(b"from-the-keyring")))
        })?;
        assert_eq!(
            values(&imported),
            [
                ("ten", "ten"),
                ("eleven", "eleven"),
                ("ten-empty", "ten-empty"),
                ("eleven-empty", "eleven-empty")
            ]
        );

        let without_keyring = collect(&path, &SiteFilter::All, || Ok(linux_keys(None)))?;
        assert_eq!(
            values(&without_keyring),
            [
                ("ten", "ten"),
                ("ten-empty", "ten-empty"),
                ("eleven-empty", "eleven-empty")
            ]
        );
        assert_eq!(without_keyring.skipped.undecryptable, 1);
        Ok(())
    }

    #[test]
    fn the_fixed_linux_key_is_the_one_chromium_uses() {
        // Chromium's published derivation of "peanuts".
        let expected: [u8; 16] = [
            0xfd, 0x62, 0x1f, 0xe5, 0xa2, 0xb4, 0x02, 0x53, 0x9d, 0xfa, 0x14, 0x7c, 0xa9, 0x27,
            0x27, 0x78,
        ];
        let key = match linux_keys(None) {
            Keys::Cbc { v10, .. } => Some(*v10),
            Keys::Gcm(_) => None,
        };
        assert_eq!(key, Some(expected));
    }

    #[test]
    fn macos_values_use_the_keychain_password_stretched_1003_times() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let key = block_key(b"made-up", 1003)?;
        database(
            &path,
            "23",
            &[Row {
                encrypted: cbc_seal(&key, b"v10", b"old-schema-has-no-hash"),
                ..Row::new("a.com", "mac")
            }],
        )?;
        let imported = collect(&path, &SiteFilter::All, || Ok(macos_keys(b"made-up")))?;
        assert_eq!(values(&imported), [("mac", "old-schema-has-no-hash")]);
        let wrong = collect(&path, &SiteFilter::All, || Ok(macos_keys(b"another")))?;
        assert!(wrong.cookies.is_empty());
        assert_eq!(wrong.skipped.undecryptable, 1);
        Ok(())
    }

    #[test]
    fn rows_that_must_not_travel_are_counted_by_reason() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let plain = |host: &str, name: &str| Row {
            value: "v".into(),
            ..Row::new(host, name)
        };
        let connection = database(
            &path,
            "24",
            &[
                Row {
                    expires_utc: (NOW - 1 + CHROMIUM_EPOCH) * 1_000_000,
                    ..plain("a.com", "old")
                },
                Row {
                    top_frame_site_key: "https://top.com".into(),
                    ..plain("a.com", "partitioned")
                },
                plain(".google.com", "SIDCC"),
                plain("accounts.google.com", "__Secure-1PSIDCC"),
                plain("a.com", "SIDCC"),
                plain(".google.com", "SID"),
                plain("a.com", "bad;name"),
                plain("outside.net", "elsewhere"),
                Row {
                    expires_utc: (NOW - 1 + CHROMIUM_EPOCH) * 1_000_000,
                    ..plain("outside.net", "old-elsewhere")
                },
            ],
        )?;
        connection.execute(
            "INSERT INTO cookies VALUES (x'00ff', '', 'blob-host', 'v', x'', '/', 0, 0, 0, 0)",
            [],
        )?;
        drop(connection);
        let filter = SiteFilter::Only(vec!["a.com".into(), "google.com".into()]);
        let imported = collect(&path, &filter, no_key)?;
        assert_eq!(values(&imported), [("SIDCC", "v"), ("SID", "v")]);
        assert_eq!(imported.skipped.expired, 1);
        assert_eq!(imported.skipped.partitioned, 1);
        assert_eq!(imported.skipped.device_bound, 2);
        assert_eq!(imported.skipped.unreadable, 2);
        assert_eq!(imported.skipped.total(), 6);
        Ok(())
    }

    #[test]
    fn every_field_of_a_row_is_carried_over() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let row = |name: &str, same_site: i64| Row {
            value: "v".into(),
            same_site,
            expires_utc: (NOW + 60 + CHROMIUM_EPOCH) * 1_000_000,
            ..Row::new(".a.com", name)
        };
        database(
            &path,
            "24",
            &[
                row("none", 0),
                row("lax", 1),
                row("strict", 2),
                Row {
                    expires_utc: 0,
                    ..row("unset", -1)
                },
            ],
        )?;
        let imported = collect(&path, &SiteFilter::All, no_key)?;
        let first = imported
            .cookies
            .first()
            .ok_or_else(|| anyhow::anyhow!("empty"))?;
        assert_eq!(
            (
                first.domain.as_str(),
                first.path.as_str(),
                first.secure,
                first.http_only
            ),
            (".a.com", "/app", true, false)
        );
        let carried: Vec<_> = imported
            .cookies
            .iter()
            .map(|cookie| (cookie.same_site, cookie.expires))
            .collect();
        assert_eq!(
            carried,
            [
                (Some(SameSite::None), Some(NOW + 60)),
                (Some(SameSite::Lax), Some(NOW + 60)),
                (Some(SameSite::Strict), Some(NOW + 60)),
                (None, None),
            ]
        );
        Ok(())
    }

    #[test]
    fn rows_still_in_the_write_ahead_log_are_read_and_the_source_is_left_alone() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let connection = database(&path, "24", &[])?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")?;
        insert(
            &connection,
            &Row {
                value: "fresh".into(),
                ..Row::new("a.com", "in-log")
            },
        )?;
        let imported = collect(&path, &SiteFilter::All, no_key)?;
        assert_eq!(values(&imported), [("in-log", "fresh")]);
        assert!(directory.path().join("Cookies-wal").metadata()?.len() > 0);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_locked_database_asks_to_close_the_browser() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt as _;

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        drop(database(&path, "24", &[])?);
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)?;
        let error = collect(&path, &SiteFilter::All, no_key)
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some(
                "Google Chrome is keeping its cookie database locked. Close Google Chrome and try again."
            )
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    pub(in crate::cookies) fn write_local_state(root: &Path, key: &[u8; 32]) -> Result<()> {
        use base64::Engine as _;
        use windows::Win32::{
            Foundation::{HLOCAL, LocalFree},
            Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData},
        };

        let mut input = key.to_vec();
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(input.len())?,
            pbData: input.as_mut_ptr(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` points at a live buffer of the stated length, and the
        // buffer Windows returns is copied before it is freed with `LocalFree`.
        let wrapped = unsafe {
            CryptProtectData(&input, None, None, None, None, 0, &mut output)?;
            let wrapped =
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(Some(HLOCAL(output.pbData.cast())));
            wrapped
        };
        let encoded = base64::engine::general_purpose::STANDARD
            .encode([b"DPAPI", wrapped.as_slice()].concat());
        std::fs::write(
            root.join("Local State"),
            serde_json::json!({"os_crypt": {"encrypted_key": encoded}}).to_string(),
        )?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_windows_key_is_unwrapped_from_local_state() -> Result<()> {
        let root = tempfile::tempdir()?;
        let key = [5u8; 32];
        write_local_state(root.path(), &key)?;
        let read = match windows_keys(root.path(), "Google Chrome")? {
            Keys::Gcm(read) => Some(read.to_vec()),
            Keys::Cbc { .. } => None,
        };
        assert_eq!(read, Some(key.to_vec()));
        for damaged in [
            "{}",
            r#"{"os_crypt":{"encrypted_key":"bm90IGRwYXBp"}}"#,
            r#"{"os_crypt":{"encrypted_key":"RFBBUElub3QgYSBibG9i"}}"#,
        ] {
            std::fs::write(root.path().join("Local State"), damaged)?;
            let error = windows_keys(root.path(), "Google Chrome")
                .err()
                .map(|error| error.to_string());
            assert!(
                error.is_some_and(|error| error.contains("Google Chrome's cookie key")),
                "{damaged}"
            );
        }
        Ok(())
    }
}
