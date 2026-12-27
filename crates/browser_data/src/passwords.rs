use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, bail};
use i18n::mark;
use ring::aead;
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::{Zeroize as _, Zeroizing};

const FORMAT_VERSION: u8 = 1;
/// Authenticated with every file, so a vault cannot be passed off as another kind.
const ASSOCIATED_DATA: &[u8] = b"zode browser passwords, version 1";
const SAVE_FAILED: &str = mark("Could not save the passwords.");
const DAMAGED: &str =
    mark("The saved passwords could not be opened. The file is damaged or its key has changed.");

#[derive(Clone, Serialize, Deserialize)]
struct StoredLogin {
    id: String,
    origin: String,
    username: String,
    password: String,
    updated_at: i64,
}

impl Drop for StoredLogin {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

#[derive(Clone, PartialEq)]
pub struct Login {
    pub id: String,
    pub origin: String,
    pub username: String,
    pub password: Zeroizing<String>,
    pub updated_at: i64,
}

impl fmt::Debug for Login {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Login")
            .field("id", &self.id)
            .field("origin", &self.origin)
            .field("username", &self.username)
            .field("updated_at", &self.updated_at)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CsvImport {
    pub added: usize,
    pub updated: usize,
    /// Saved just so already.
    pub unchanged: usize,
    /// Without a web address or a password.
    pub skipped: usize,
}

enum Change {
    Added,
    Updated,
    Unchanged,
}

pub struct Vault {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    logins: Vec<Login>,
    may_change: Box<dyn Fn() -> Result<()> + Send>,
}

impl fmt::Debug for Vault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Vault")
            .field("path", &self.path)
            .field("logins", &self.logins)
            .finish_non_exhaustive()
    }
}

impl Vault {
    pub fn open(path: PathBuf, key: [u8; 32]) -> Result<Self> {
        let key = Zeroizing::new(key);
        let logins = read(&path, &key)?;
        Ok(Self {
            path,
            key,
            logins,
            may_change: Box::new(|| Ok(())),
        })
    }

    /// Has `may_change` asked before each change, while whoever deletes the
    /// vault's file under its [`lock`](crate::lock) has to wait.
    pub fn checked(mut self, may_change: impl Fn() -> Result<()> + Send + 'static) -> Self {
        self.may_change = Box::new(may_change);
        self
    }

    pub fn new_key() -> Result<[u8; 32]> {
        crate::random_bytes()
    }

    pub fn logins(&self) -> &[Login] {
        &self.logins
    }

    pub fn for_origin(&self, origin: &str) -> Vec<&Login> {
        let Some(origin) = origin_of(origin) else {
            return Vec::new();
        };
        self.logins
            .iter()
            .filter(|login| login.origin == origin)
            .collect()
    }

    /// Replaces the password already saved for the same origin and username.
    pub fn save(&mut self, origin: &str, username: &str, password: &str) -> Result<()> {
        let origin =
            origin_of(origin).context(mark("Passwords can only be saved for web pages."))?;
        if password.is_empty() {
            bail!(mark("There is no password to save."));
        }
        self.change(|logins| {
            let mut known = places(logins);
            upsert(logins, &mut known, origin, username, password).map(drop)
        })
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.change(|logins| {
            let count = logins.len();
            logins.retain(|login| login.id != id);
            if logins.len() == count {
                bail!(mark("That password is no longer saved."));
            }
            Ok(())
        })
    }

    /// Reads the CSV that browsers and password managers export.
    pub fn import_csv(&mut self, text: &str) -> Result<CsvImport> {
        let mut records = parse_csv(text)?.into_iter();
        let header: Vec<String> = records
            .next()
            .unwrap_or_default()
            .iter()
            .map(|name| name.trim().to_lowercase())
            .collect();
        let column = |names: &[&str]| {
            header
                .iter()
                .position(|name| names.contains(&name.as_str()))
        };
        let (Some(url), Some(username), Some(password)) = (
            column(&["url", "login_uri", "website"]),
            column(&["username", "login_username"]),
            column(&["password", "login_password"]),
        ) else {
            bail!(mark(
                "That CSV file does not have url, username and password columns."
            ));
        };

        self.change(|logins| {
            let mut outcome = CsvImport::default();
            let mut known = places(logins);
            for record in records {
                // Bitwarden writes every address of a login into one cell.
                let origin = record
                    .get(url)
                    .and_then(|cell| cell.split(",http").next())
                    .and_then(|address| origin_of(address.trim()));
                let password = record.get(password).filter(|password| !password.is_empty());
                let (Some(origin), Some(username), Some(password)) =
                    (origin, record.get(username), password)
                else {
                    outcome.skipped += 1;
                    continue;
                };
                match upsert(logins, &mut known, origin, username, password)? {
                    Change::Added => outcome.added += 1,
                    Change::Updated => outcome.updated += 1,
                    Change::Unchanged => outcome.unchanged += 1,
                }
            }
            Ok(outcome)
        })
    }

    /// Changes the logins as they now are on disk, where another Zode may have
    /// saved or removed some. What was read is kept even when the change fails.
    fn change<R>(&mut self, change: impl FnOnce(&mut Vec<Login>) -> Result<R>) -> Result<R> {
        let _turn = crate::lock(&self.path).context(SAVE_FAILED)?;
        (self.may_change)()?;
        self.logins = read(&self.path, &self.key)?;
        let mut logins = self.logins.clone();
        let changed = change(&mut logins)?;
        if logins != self.logins {
            seal(&self.path, &self.key, &logins).context(SAVE_FAILED)?;
            self.logins = logins;
        }
        Ok(changed)
    }
}

fn read(path: &Path, key: &[u8; 32]) -> Result<Vec<Login>> {
    match std::fs::read(path) {
        Ok(contents) => unseal(contents, key),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).context(mark("Could not read the saved passwords.")),
    }
}

/// Where each origin and username is among `logins`.
fn places(logins: &[Login]) -> HashMap<(String, String), usize> {
    logins
        .iter()
        .enumerate()
        .map(|(index, login)| ((login.origin.clone(), login.username.clone()), index))
        .collect()
}

fn upsert(
    logins: &mut Vec<Login>,
    known: &mut HashMap<(String, String), usize>,
    origin: String,
    username: &str,
    password: &str,
) -> Result<Change> {
    let place = (origin.clone(), username.to_string());
    if let Some(login) = known.get(&place).and_then(|index| logins.get_mut(*index)) {
        if login.password.as_str() == password {
            return Ok(Change::Unchanged);
        }
        login.password = Zeroizing::new(password.to_string());
        login.updated_at = crate::unix_now();
        return Ok(Change::Updated);
    }
    known.insert(place, logins.len());
    logins.push(Login {
        id: crate::hex(&crate::random_bytes::<16>()?),
        origin,
        username: username.to_string(),
        password: Zeroizing::new(password.to_string()),
        updated_at: crate::unix_now(),
    });
    Ok(Change::Added)
}

fn cipher(key: &[u8; 32]) -> Result<aead::LessSafeKey> {
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map_err(|_| anyhow!(mark("The password key cannot be used.")))?;
    Ok(aead::LessSafeKey::new(key))
}

/// The file is the format version, a nonce, then the sealed list.
fn seal(path: &Path, key: &[u8; 32], logins: &[Login]) -> Result<()> {
    let stored: Vec<StoredLogin> = logins
        .iter()
        .map(|login| StoredLogin {
            id: login.id.clone(),
            origin: login.origin.clone(),
            username: login.username.clone(),
            password: login.password.to_string(),
            updated_at: login.updated_at,
        })
        .collect();
    let mut body = Zeroizing::new(serde_json::to_vec(&stored)?);
    let nonce = crate::random_bytes::<{ aead::NONCE_LEN }>()?;
    cipher(key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(ASSOCIATED_DATA),
            &mut *body,
        )
        .map_err(|_| anyhow!(mark("The passwords could not be encrypted.")))?;
    let contents = [&[FORMAT_VERSION][..], &nonce, body.as_slice()].concat();
    crate::write_atomically(path, &contents)
}

fn unseal(contents: Vec<u8>, key: &[u8; 32]) -> Result<Vec<Login>> {
    let mut contents = Zeroizing::new(contents);
    let (version, rest) = contents.split_first_mut().context(DAMAGED)?;
    if *version != FORMAT_VERSION {
        bail!(mark(
            "The saved passwords are in a format this version of Zode does not know."
        ));
    }
    let (nonce, body) = rest
        .split_first_chunk_mut::<{ aead::NONCE_LEN }>()
        .context(DAMAGED)?;
    let plaintext = cipher(key)?
        .open_in_place(
            aead::Nonce::assume_unique_for_key(*nonce),
            aead::Aad::from(ASSOCIATED_DATA),
            body,
        )
        .map_err(|_| anyhow!(DAMAGED))?;
    // The parser's own message can quote the text it stopped at.
    let stored: Vec<StoredLogin> =
        serde_json::from_slice(plaintext).map_err(|_| anyhow!(DAMAGED))?;
    Ok(stored
        .into_iter()
        .map(|mut login| Login {
            id: std::mem::take(&mut login.id),
            origin: std::mem::take(&mut login.origin),
            username: std::mem::take(&mut login.username),
            password: Zeroizing::new(std::mem::take(&mut login.password)),
            updated_at: login.updated_at,
        })
        .collect())
}

/// `scheme://host[:port]` of a web page, with the scheme's usual port left out.
pub fn origin_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str().filter(|host| !host.is_empty())?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// RFC 4180 records; blank lines are left out.
fn parse_csv(text: &str) -> Result<Vec<Vec<Zeroizing<String>>>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = Zeroizing::new(String::new());
    let mut quoted = false;
    let mut characters = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if quoted => {
                if characters.next_if_eq(&'"').is_some() {
                    field.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if field.is_empty() => quoted = true,
            ',' if !quoted => record.push(std::mem::take(&mut field)),
            '\r' if !quoted && characters.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            other => field.push(other),
        }
    }
    if quoted {
        bail!(mark("That CSV file ends inside a quoted value."));
    }
    record.push(field);
    records.push(record);
    records.retain(|record| record.len() > 1 || record.iter().any(|field| !field.is_empty()));
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const KEY: [u8; 32] = [42; 32];

    fn open(path: &Path) -> Result<Vault> {
        Vault::open(path.to_path_buf(), KEY)
    }

    fn entries(vault: &Vault) -> Vec<(&str, &str, &str)> {
        vault
            .logins()
            .iter()
            .map(|login| {
                (
                    login.origin.as_str(),
                    login.username.as_str(),
                    login.password.as_str(),
                )
            })
            .collect()
    }

    #[test]
    fn an_origin_is_the_scheme_host_and_unusual_port_of_a_web_page() {
        for (url, origin) in [
            (
                "https://Example.com/login?next=/a#b",
                Some("https://example.com"),
            ),
            ("https://example.com:443/", Some("https://example.com")),
            ("http://example.com:80", Some("http://example.com")),
            ("http://localhost:3000/x", Some("http://localhost:3000")),
            (
                "https://user:pass@example.com/",
                Some("https://example.com"),
            ),
            ("http://[::1]:8080/", Some("http://[::1]:8080")),
            ("file:///etc/passwd", None),
            ("android://hash@com.app/", None),
            ("javascript:alert(1)", None),
            ("example.com", None),
            ("", None),
        ] {
            assert_eq!(origin_of(url).as_deref(), origin, "{url}");
        }
    }

    #[test]
    fn saved_logins_are_sealed_and_open_again() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("nested").join("passwords");
        let mut vault = open(&path)?;
        assert!(vault.logins().is_empty());
        vault.save("https://example.com/login", "someone", "hunter2-password")?;
        vault.save("https://example.com:8443", "someone", "other")?;

        let first = std::fs::read(&path)?;
        assert!(!String::from_utf8_lossy(&first).contains("hunter2-password"));
        assert!(!String::from_utf8_lossy(&first).contains("example.com"));
        assert_eq!(
            entries(&open(&path)?),
            [
                ("https://example.com", "someone", "hunter2-password"),
                ("https://example.com:8443", "someone", "other")
            ]
        );
        let mut beside: Vec<_> = std::fs::read_dir(directory.path().join("nested"))?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<std::io::Result<_>>()?;
        beside.sort();
        assert_eq!(
            beside,
            ["passwords", "passwords.lock"],
            "nothing half-written"
        );

        vault.save("https://example.com:8443", "someone", "another")?;
        let second = std::fs::read(&path)?;
        // A fresh nonce for every write.
        assert_ne!(first.get(1..13), second.get(1..13));
        Ok(())
    }

    #[test]
    fn saving_the_same_origin_and_username_replaces_the_password() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("passwords");
        let mut vault = open(&path)?;
        vault.save("https://a.com", "me", "old")?;
        let id = vault.logins().first().map(|login| login.id.clone());
        vault.save("https://a.com/other/page", "me", "new")?;
        vault.save("http://a.com", "me", "insecure")?;
        vault.save("https://a.com", "you", "theirs")?;
        assert_eq!(
            entries(&vault),
            [
                ("https://a.com", "me", "new"),
                ("http://a.com", "me", "insecure"),
                ("https://a.com", "you", "theirs")
            ]
        );
        assert_eq!(vault.logins().first().map(|login| login.id.clone()), id);
        let found: Vec<&str> = vault
            .for_origin("https://a.com/sign-in")
            .into_iter()
            .map(|login| login.username.as_str())
            .collect();
        assert_eq!(found, ["me", "you"]);
        assert!(vault.for_origin("https://sub.a.com").is_empty());
        assert!(vault.for_origin("about:blank").is_empty());
        assert!(vault.save("file:///x", "me", "p").is_err());
        assert!(vault.save("https://a.com", "me", "").is_err());
        Ok(())
    }

    #[test]
    fn two_zodes_with_one_file_keep_each_others_passwords() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("vault");
        let (mut stable, mut preview) = (open(&path)?, open(&path)?);

        stable.save("https://a.test", "me", "one")?;
        preview.save("https://b.test", "me", "two")?;
        assert_eq!(open(&path)?.logins().len(), 2);
        assert_eq!(preview.logins().len(), 2, "it sees the other's as well");

        let theirs = stable.logins()[0].id.clone();
        preview.remove(&theirs)?;
        assert!(stable.remove(&theirs).is_err(), "it is gone already");
        Ok(())
    }

    #[test]
    fn a_password_another_zode_removed_leaves_the_list_once_that_is_known() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("vault");
        let mut stable = open(&path)?;
        stable.save("https://a.test", "me", "one")?;
        stable.save("https://b.test", "me", "two")?;
        let removed = stable
            .logins()
            .first()
            .map(|login| login.id.clone())
            .context("nothing was saved")?;
        open(&path)?.remove(&removed)?;

        let error = stable.remove(&removed).err().map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some("That password is no longer saved."));
        assert_eq!(entries(&stable), [("https://b.test", "me", "two")]);
        Ok(())
    }

    #[test]
    fn a_removed_login_is_gone_from_the_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("passwords");
        let mut vault = open(&path)?;
        vault.save("https://a.com", "me", "one")?;
        vault.save("https://b.com", "me", "two")?;
        let ids: Vec<String> = vault
            .logins()
            .iter()
            .map(|login| login.id.clone())
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids.first(), ids.last());
        let first = ids.first().cloned().unwrap_or_default();
        vault.remove(&first)?;
        assert!(vault.remove(&first).is_err());
        assert_eq!(entries(&open(&path)?), [("https://b.com", "me", "two")]);
        Ok(())
    }

    #[test]
    fn a_vault_that_does_not_open_is_an_error_and_stays_as_it_was() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("passwords");
        open(&path)?.save("https://a.com", "me", "secret-password")?;
        let good = std::fs::read(&path)?;
        assert!(Vault::open(path.clone(), [1; 32]).is_err());

        let mut flipped = good.clone();
        if let Some(byte) = flipped.last_mut() {
            *byte ^= 1;
        }
        let mut newer = good.clone();
        if let Some(byte) = newer.first_mut() {
            *byte = 2;
        }
        for damaged in [
            flipped,
            newer,
            good.get(..10).unwrap_or_default().to_vec(),
            Vec::new(),
        ] {
            std::fs::write(&path, &damaged)?;
            let error = open(&path).err().map(|error| format!("{error:#}"));
            assert!(error.is_some());
            assert!(!error.unwrap_or_default().contains("secret-password"));
            assert_eq!(std::fs::read(&path)?, damaged);
        }
        assert!(Vault::open(directory.path().to_path_buf(), KEY).is_err());
        Ok(())
    }

    #[test]
    fn new_keys_are_random() -> Result<()> {
        assert_ne!(Vault::new_key()?, Vault::new_key()?);
        Ok(())
    }

    #[test]
    fn a_password_is_never_printed() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut vault = open(&directory.path().join("passwords"))?;
        vault.save("https://a.com", "me", "secret-password")?;
        let printed = format!("{vault:?} {:?} {KEY:?}", vault.logins());
        assert!(printed.contains("https://a.com"), "{printed}");
        assert!(!printed.contains("secret-password"), "{printed}");
        let vault_only = format!("{vault:?}");
        assert!(!vault_only.contains("42, 42"), "{vault_only}");
        Ok(())
    }

    #[test]
    fn a_csv_export_is_imported_by_its_column_names() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("passwords");
        let mut vault = open(&path)?;
        vault.save("https://same.com", "me", "same")?;
        vault.save("https://changed.com", "me", "before")?;
        let csv = "\u{feff}name,URL,UserName,password,note\r\n\
            Quoted,https://quoted.com/login,\"last, first\",\"pa\"\"ss\nword\",\r\n\
            Same,https://same.com,me,same,\r\n\
            Changed,https://changed.com,me,after,\r\n\
            App,android://hash@com.app/,me,p,\r\n\
            Empty,https://empty.com,me,,\r\n\
            Short,https://short.com\r\n\
            \r\n";
        assert_eq!(
            vault.import_csv(csv)?,
            CsvImport {
                added: 1,
                updated: 1,
                unchanged: 1,
                skipped: 3
            }
        );
        assert_eq!(
            entries(&open(&path)?),
            [
                ("https://same.com", "me", "same"),
                ("https://changed.com", "me", "after"),
                ("https://quoted.com", "last, first", "pa\"ss\nword")
            ]
        );

        let bitwarden = "folder,login_uri,login_username,login_password\n\
            ,\"https://one.com/a,https://two.com\",me,p\n";
        assert_eq!(vault.import_csv(bitwarden)?.added, 1);
        let other = "website,username,password\nhttps://site.com,me,p";
        assert_eq!(vault.import_csv(other)?.added, 1);
        assert_eq!(
            vault
                .logins()
                .iter()
                .rev()
                .nth(1)
                .map(|login| login.origin.as_str()),
            Some("https://one.com")
        );
        Ok(())
    }

    #[test]
    fn a_csv_without_the_needed_columns_is_refused_without_quoting_it() -> Result<()> {
        const NO_COLUMNS: &str = "does not have url, username and password columns";
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("passwords");
        let mut vault = open(&path)?;
        for (text, expected) in [
            ("", NO_COLUMNS),
            ("url,username\nhttps://a.com,me", NO_COLUMNS),
            ("secret-password,second\n1,2", NO_COLUMNS),
            (
                "url,username,password\nhttps://a.com,me,\"secret-password",
                "ends inside a quoted value",
            ),
        ] {
            let error = vault
                .import_csv(text)
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_default();
            assert!(error.contains(expected), "{text:?}: {error:?}");
            assert!(!error.contains("secret-password"), "{text:?}");
        }
        assert!(vault.logins().is_empty());
        assert!(!path.exists());
        Ok(())
    }
}
