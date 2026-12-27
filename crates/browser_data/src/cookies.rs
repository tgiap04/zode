mod chromium;
mod cookie_file;
mod firefox;

use std::{
    fmt,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, bail};
use i18n::{mark, tr_message, tr_plural};
use rusqlite::{Connection, OpenFlags};
use tempfile::TempDir;

const UNREADABLE_FILE: &str = mark("Could not read that cookie file.");
const MAX_FILE_LENGTH: u64 = 64 * 1024 * 1024;
const MAX_COOKIE_LENGTH: usize = 4096;
/// Google ties these to the device that received them; copied elsewhere they
/// get the session rejected.
const DEVICE_BOUND_GOOGLE_COOKIES: [&str; 5] = [
    "SIDCC",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
    "__Secure-STRP",
    "AEC",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Lax,
    Strict,
    None,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
    /// Unix seconds; absent for a session cookie.
    pub expires: Option<i64>,
    pub same_site: Option<SameSite>,
}

impl fmt::Debug for Cookie {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Cookie")
            .field("name", &self.name)
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("http_only", &self.http_only)
            .field("secure", &self.secure)
            .field("expires", &self.expires)
            .field("same_site", &self.same_site)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Chrome,
    Edge,
    Brave,
    Chromium,
    Vivaldi,
    Firefox,
}

#[derive(Clone, Debug)]
pub struct InstalledBrowser {
    pub label: &'static str,
    pub profiles: Vec<BrowserProfile>,
    kind: Kind,
    root: PathBuf,
}

#[derive(Clone, Debug)]
pub struct BrowserProfile {
    pub name: String,
    pub account: Option<String>,
    directory: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SiteFilter {
    All,
    Only(Vec<String>),
}

impl SiteFilter {
    fn admits(&self, domain: &str) -> bool {
        let Self::Only(sites) = self else {
            return true;
        };
        let domain = domain.trim_start_matches('.').to_ascii_lowercase();
        sites.iter().any(|site| {
            let site = site.trim().to_ascii_lowercase();
            let site = site.strip_prefix("*.").unwrap_or(&site);
            let site = site.trim_start_matches('.');
            !site.is_empty()
                && domain
                    .strip_suffix(site)
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Imported {
    pub cookies: Vec<Cookie>,
    pub skipped: Skipped,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    pub expired: usize,
    pub app_bound: usize,
    pub undecryptable: usize,
    pub device_bound: usize,
    pub partitioned: usize,
    /// From a Firefox container or private window.
    pub isolated: usize,
    pub unreadable: usize,
}

impl Skipped {
    pub fn total(&self) -> usize {
        [
            self.expired,
            self.app_bound,
            self.undecryptable,
            self.device_bound,
            self.partitioned,
            self.isolated,
            self.unreadable,
        ]
        .iter()
        .sum()
    }

    pub fn sentences(&self) -> Vec<String> {
        let mut sentences = Vec::new();
        if self.expired > 0 {
            sentences.push(tr_plural!(
                self.expired,
                "1 cookie had already expired.",
                "{count} cookies had already expired."
            ));
        }
        if self.app_bound > 0 {
            sentences.push(tr_plural!(
                self.app_bound,
                "1 cookie is locked to the browser that saved it (app-bound encryption).",
                "{count} cookies are locked to the browser that saved them (app-bound encryption)."
            ));
        }
        if self.undecryptable > 0 {
            sentences.push(tr_plural!(
                self.undecryptable,
                "1 cookie could not be decrypted.",
                "{count} cookies could not be decrypted."
            ));
        }
        if self.device_bound > 0 {
            sentences.push(tr_plural!(
                self.device_bound,
                "1 cookie is tied to the device it was issued to.",
                "{count} cookies are tied to the device they were issued to."
            ));
        }
        if self.partitioned > 0 {
            sentences.push(tr_plural!(
                self.partitioned,
                "1 cookie is partitioned by site and cannot be copied.",
                "{count} cookies are partitioned by site and cannot be copied."
            ));
        }
        if self.isolated > 0 {
            sentences.push(tr_plural!(
                self.isolated,
                "1 cookie belongs to a container or private window.",
                "{count} cookies belong to containers or private windows."
            ));
        }
        if self.unreadable > 0 {
            sentences.push(tr_plural!(
                self.unreadable,
                "1 cookie could not be read.",
                "{count} cookies could not be read."
            ));
        }
        sentences
    }
}

/// Every source hands its cookies through here, so the rules that do not depend
/// on where a cookie came from are applied once.
struct Collector<'a> {
    sites: &'a SiteFilter,
    now: i64,
    imported: Imported,
}

impl<'a> Collector<'a> {
    fn new(sites: &'a SiteFilter, now: i64) -> Self {
        Self {
            sites,
            now,
            imported: Imported::default(),
        }
    }

    /// Whether a cookie is wanted at all; asked before anything is decrypted.
    fn admit(&mut self, domain: &str, name: &str, expires: Option<i64>) -> bool {
        if domain.is_empty() {
            self.imported.skipped.unreadable += 1;
            return false;
        }
        if !self.sites.admits(domain) {
            return false;
        }
        if expires.is_some_and(|expires| expires <= self.now) {
            self.imported.skipped.expired += 1;
            return false;
        }
        let google = domain.trim_start_matches('.').to_ascii_lowercase();
        if (google == "google.com" || google.ends_with(".google.com"))
            && DEVICE_BOUND_GOOGLE_COOKIES.contains(&name)
        {
            self.imported.skipped.device_bound += 1;
            return false;
        }
        true
    }

    /// Refuses what a browser would refuse to store.
    fn push(&mut self, mut cookie: Cookie) {
        let breaks_the_header = |text: &str| {
            text.chars()
                .any(|character| character.is_control() || character == ';')
        };
        let refused = (cookie.name.is_empty() && cookie.value.is_empty())
            || breaks_the_header(&cookie.name)
            || breaks_the_header(&cookie.value)
            || cookie.name.contains('=')
            || !is_host(cookie.domain.strip_prefix('.').unwrap_or(&cookie.domain))
            || cookie.name.len() + cookie.value.len() > MAX_COOKIE_LENGTH;
        if refused {
            self.imported.skipped.unreadable += 1;
        } else {
            if !cookie.path.starts_with('/') {
                cookie.path = "/".to_string();
            }
            self.imported.cookies.push(cookie);
        }
    }
}

/// Whether `domain` is one as cookies are stored for: in ASCII, and with no
/// more than a host in it.
fn is_host(domain: &str) -> bool {
    domain.contains(|character: char| character.is_ascii_alphanumeric())
        && !domain.contains("..")
        && domain.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '.' | '-' | '_' | ':' | '[' | ']')
        })
}

const COPY_PREFIX: &str = "zode-cookies-";
/// No reading takes this long, so a copy older than this was left behind.
const COPY_IN_USE_FOR: Duration = Duration::from_secs(60 * 60);

/// Reads a private copy of another browser's database and deletes it again,
/// which has to work: Firefox keeps its cookies in plain text.
fn read_copy<R>(
    database: &Path,
    browser: &str,
    read: impl FnOnce(&Connection) -> Result<R>,
) -> Result<R> {
    delete_old_copies();
    let (connection, directory) = copy_of(database, browser)?;
    let done = read(&connection);
    drop(connection);
    delete_copy(directory, browser, remove_folder)?;
    done
}

/// Deletes the copies of cookie databases that a crash left behind.
pub fn delete_old_copies() {
    delete_old_copies_in(&std::env::temp_dir(), SystemTime::now());
}

fn delete_old_copies_in(folder: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let is_copy = entry.file_name().to_string_lossy().starts_with(COPY_PREFIX)
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        let is_old = || {
            let age = now.duration_since(entry.metadata()?.modified()?);
            std::io::Result::Ok(age.is_ok_and(|age| age > COPY_IN_USE_FOR))
        };
        if is_copy
            && is_old().unwrap_or(false)
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            log::warn!("could not delete an old copy of a cookie database: {error}");
        }
    }
}

type Delete = fn(&Path) -> std::io::Result<()>;

fn remove_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(folder)
}

/// Removes the folder of a copy, or says where it is when it cannot.
fn delete_copy(directory: TempDir, browser: &str, delete: Delete) -> Result<()> {
    // Left to be dropped, a folder that stays would go unsaid.
    let folder = directory.keep();
    crate::retry_while_busy(|| delete(&folder)).with_context(|| {
        tr_message!(
            "A copy of {browser}'s cookies could not be deleted. Delete the folder {folder} yourself.",
            browser,
            folder = folder.display()
        )
    })
}

fn copy_of(database: &Path, browser: &str) -> Result<(Connection, TempDir)> {
    copy_into(database, browser, &std::env::temp_dir(), remove_folder)
}

fn copy_into(
    database: &Path,
    browser: &str,
    parent: &Path,
    delete: Delete,
) -> Result<(Connection, TempDir)> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(COPY_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(parent).context(mark(
        "Could not create a temporary folder for the cookie database.",
    ))?;
    match open_copy(database, browser, directory.path()) {
        Ok(connection) => Ok((connection, directory)),
        Err(error) => match delete_copy(directory, browser, delete) {
            Ok(()) => Err(error),
            Err(left) => {
                let message = format!("{error} {left}");
                Err(error.context(message))
            }
        },
    }
}

fn open_copy(database: &Path, browser: &str, folder: &Path) -> Result<Connection> {
    let copy_failed = |error: std::io::Error| {
        // 32 and 33 are Windows' sharing and lock violations.
        let locked = error.kind() == std::io::ErrorKind::PermissionDenied
            || (cfg!(target_os = "windows") && matches!(error.raw_os_error(), Some(32 | 33)));
        let message = if error.kind() == std::io::ErrorKind::NotFound {
            tr_message!("{browser} has no cookies for this profile.", browser)
        } else if locked {
            tr_message!(
                "{browser} is keeping its cookie database locked. Close {browser} and try again.",
                browser
            )
        } else {
            tr_message!("Could not copy {browser}'s cookie database.", browser)
        };
        anyhow::Error::new(error).context(message)
    };
    let copy = folder.join("cookies.sqlite");
    std::fs::copy(database, &copy).map_err(copy_failed)?;
    let mut log = database.as_os_str().to_owned();
    log.push("-wal");
    match std::fs::copy(log, folder.join("cookies.sqlite-wal")) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(copy_failed(error)),
    }
    Connection::open_with_flags(
        &copy,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| unreadable_database(browser))
}

fn unreadable_database(browser: &str) -> i18n::Message {
    tr_message!(
        "Could not read {browser}'s cookie database. Close {browser} and try again.",
        browser
    )
}

/// The folders browsers keep their profiles under.
struct SystemFolders {
    home: PathBuf,
    local_app_data: PathBuf,
    app_data: PathBuf,
    config_home: PathBuf,
}

impl SystemFolders {
    fn of_this_machine() -> Self {
        let variable = |name: &str| std::env::var_os(name).map_or_else(PathBuf::new, PathBuf::from);
        let home = util::paths::home_dir().clone();
        let config_home = Some(variable("XDG_CONFIG_HOME"))
            .filter(|folder| folder.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Self {
            local_app_data: variable("LOCALAPPDATA"),
            app_data: variable("APPDATA"),
            config_home,
            home,
        }
    }
}

pub fn installed_browsers() -> Vec<InstalledBrowser> {
    installed_browsers_in(&SystemFolders::of_this_machine())
}

fn installed_browsers_in(folders: &SystemFolders) -> Vec<InstalledBrowser> {
    let mut browsers = chromium::installed(folders);
    browsers.extend(firefox::installed(folders));
    browsers
}

/// Reads and decrypts one profile of another browser. Blocks, and may wait for
/// the person to unlock their keychain.
pub fn read_browser(
    browser: &InstalledBrowser,
    profile: usize,
    sites: &SiteFilter,
) -> Result<Imported> {
    let chosen = browser
        .profiles
        .get(profile)
        .context(mark("That browser profile is no longer there."))?;
    let mut collector = Collector::new(sites, crate::unix_now());
    match browser.kind {
        Kind::Firefox => {
            firefox::read_database(&chosen.directory.join(firefox::DATABASE), &mut collector)?
        }
        kind => chromium::read_profile(
            kind,
            &browser.root,
            &chosen.directory,
            browser.label,
            &mut collector,
        )?,
    }
    Ok(collector.imported)
}

/// Reads a JSON export or a Netscape `cookies.txt`.
pub fn read_file(path: &Path, sites: &SiteFilter) -> Result<Imported> {
    let file = std::fs::File::open(path).context(UNREADABLE_FILE)?;
    let text = read_text(file, MAX_FILE_LENGTH)?;
    let mut collector = Collector::new(sites, crate::unix_now());
    cookie_file::read(&text, &mut collector)?;
    Ok(collector.imported)
}

/// Counts what is read: the length a pipe or a growing file gives bounds nothing.
fn read_text(reader: impl Read, limit: u64) -> Result<String> {
    let mut contents = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut contents)
        .context(UNREADABLE_FILE)?;
    if contents.len() as u64 > limit {
        bail!(mark("That file is too large to be a cookie file."));
    }
    String::from_utf8(contents).context(UNREADABLE_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn only(sites: &[&str]) -> SiteFilter {
        SiteFilter::Only(sites.iter().map(|site| site.to_string()).collect())
    }

    #[test]
    fn a_site_matches_itself_and_its_subdomains_only() {
        let filter = only(&["Example.com", ".other.org"]);
        for domain in [
            "example.com",
            ".example.com",
            "a.b.EXAMPLE.com",
            "other.org",
            ".x.other.org",
        ] {
            assert!(filter.admits(domain), "{domain}");
        }
        for domain in [
            "badexample.com",
            "com",
            "example.com.evil.net",
            "ther.org",
            "",
        ] {
            assert!(!filter.admits(domain), "{domain}");
        }
        assert!(only(&["*.example.com"]).admits("a.example.com"));
        assert!(SiteFilter::All.admits("anything.net"));
        assert!(!only(&[""]).admits("example.com"));
    }

    #[test]
    fn a_cookie_never_shows_its_value_when_printed() {
        let cookie = Cookie {
            name: "session".into(),
            value: "very-secret-value".into(),
            domain: "example.com".into(),
            path: "/".into(),
            http_only: true,
            secure: true,
            expires: None,
            same_site: Some(SameSite::Lax),
        };
        let imported = Imported {
            cookies: vec![cookie],
            skipped: Skipped::default(),
        };
        let printed = format!("{imported:?}");
        assert!(!printed.contains("very-secret-value"), "{printed}");
        assert!(printed.contains("session"), "{printed}");
    }

    #[test]
    fn skipped_cookies_are_counted_and_said_in_plain_sentences() {
        assert_eq!(Skipped::default().total(), 0);
        assert!(Skipped::default().sentences().is_empty());
        let skipped = Skipped {
            expired: 1,
            app_bound: 2,
            undecryptable: 3,
            device_bound: 4,
            partitioned: 5,
            isolated: 6,
            unreadable: 7,
        };
        assert_eq!(skipped.total(), 28);
        let sentences = skipped.sentences();
        assert_eq!(sentences.len(), 7);
        assert_eq!(
            sentences.first().map(String::as_str),
            Some("1 cookie had already expired.")
        );
        for (sentence, count) in sentences.iter().zip(1..=7) {
            assert!(
                sentence.starts_with(&format!("{count} cookie")),
                "{sentence}"
            );
            assert!(sentence.ends_with('.'), "{sentence}");
        }
    }

    fn write(path: &Path, contents: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
        Ok(())
    }

    fn folders(base: &Path) -> SystemFolders {
        SystemFolders {
            home: base.join("home"),
            local_app_data: base.join("local"),
            app_data: base.join("roaming"),
            config_home: base.join("config"),
        }
    }

    fn chrome_root(folders: &SystemFolders) -> PathBuf {
        if cfg!(target_os = "windows") {
            folders.local_app_data.join("Google/Chrome/User Data")
        } else if cfg!(target_os = "macos") {
            folders
                .home
                .join("Library/Application Support/Google/Chrome")
        } else {
            folders.config_home.join("google-chrome")
        }
    }

    fn firefox_root(folders: &SystemFolders) -> PathBuf {
        if cfg!(target_os = "windows") {
            folders.app_data.join("Mozilla/Firefox")
        } else if cfg!(target_os = "macos") {
            folders.home.join("Library/Application Support/Firefox")
        } else {
            folders.home.join(".mozilla/firefox")
        }
    }

    /// The folder left after a copy failed: the database copies, its log cannot.
    fn database_with_an_uncopiable_log(base: &Path) -> Result<(PathBuf, PathBuf)> {
        let database = base.join("cookies.sqlite");
        write(&database, "made-up-cookie-value")?;
        fs::create_dir(base.join("cookies.sqlite-wal"))?;
        let temporary = base.join("temporary");
        fs::create_dir(&temporary)?;
        Ok((database, temporary))
    }

    #[test]
    fn a_copy_that_fails_part_way_is_removed() -> Result<()> {
        let base = tempfile::tempdir()?;
        let (database, temporary) = database_with_an_uncopiable_log(base.path())?;
        let error = copy_into(&database, "Firefox", &temporary, remove_folder)
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default();
        assert!(error.contains("Firefox"), "{error:?}");
        assert!(!error.contains("could not be deleted"), "{error:?}");
        assert!(!error.contains("made-up-cookie-value"), "{error:?}");
        assert_eq!(fs::read_dir(&temporary)?.count(), 0);
        Ok(())
    }

    #[test]
    fn a_partial_copy_that_cannot_be_removed_is_named_in_the_error() -> Result<()> {
        let base = tempfile::tempdir()?;
        let (database, temporary) = database_with_an_uncopiable_log(base.path())?;
        let error = copy_into(&database, "Firefox", &temporary, |_| {
            Err(std::io::Error::other("held"))
        })
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
        assert!(error.contains("Firefox"), "{error:?}");
        assert!(error.contains("could not be deleted"), "{error:?}");
        assert!(!error.contains("made-up-cookie-value"), "{error:?}");
        let left = fs::read_dir(&temporary)?
            .next()
            .context("the partial copy is not there")??
            .path();
        assert!(error.contains(&left.display().to_string()), "{error:?}");
        Ok(())
    }

    #[test]
    fn only_old_folders_of_copies_are_swept_away() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let copy = temporary.path().join(format!("{COPY_PREFIX}folder"));
        let other = temporary.path().join("another-program");
        let file = temporary.path().join(format!("{COPY_PREFIX}file"));
        write(&copy.join("cookies.sqlite"), "")?;
        write(&other.join("cookies.sqlite"), "")?;
        write(&file, "")?;
        let made = fs::metadata(&copy)?.modified()?;

        delete_old_copies_in(temporary.path(), made + COPY_IN_USE_FOR);
        assert!(copy.join("cookies.sqlite").is_file(), "an hour old at most");

        delete_old_copies_in(
            temporary.path(),
            made + COPY_IN_USE_FOR + Duration::from_secs(60),
        );
        assert!(!copy.exists(), "older than an hour");
        assert!(other.join("cookies.sqlite").is_file(), "not a copy");
        assert!(file.is_file(), "not a folder");
        Ok(())
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) -> Result<()> {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }

    #[cfg(windows)]
    fn link_folder(target: &Path, link: &Path) -> Result<()> {
        // A junction, unlike a symlink, needs no privilege.
        let output = futures::executor::block_on(
            util::command::new_command("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output(),
        )?;
        anyhow::ensure!(output.status.success(), "no junction: {output:?}");
        Ok(())
    }

    #[test]
    fn a_link_named_like_a_copy_is_not_followed() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        write(&elsewhere.path().join("kept"), "")?;
        let link = temporary.path().join(format!("{COPY_PREFIX}link"));
        link_folder(elsewhere.path(), &link)?;

        let next_day = SystemTime::now() + Duration::from_secs(24 * 60 * 60);
        delete_old_copies_in(temporary.path(), next_day);
        assert!(elsewhere.path().join("kept").is_file());
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "the link was taken for a copy"
        );
        Ok(())
    }

    #[test]
    fn a_cookie_file_is_read_no_further_than_its_limit() -> Result<()> {
        const TOO_LARGE: &str = "That file is too large to be a cookie file.";
        assert_eq!(read_text("12345678".as_bytes(), 8)?, "12345678");

        // A pipe, or a file still growing, holds more than any length it gave.
        let mut longer = std::io::repeat(b'a').take(1000);
        let error = read_text(&mut longer, 8)
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some(TOO_LARGE));
        assert_eq!(
            longer.limit(),
            991,
            "one byte past the limit is enough to know"
        );

        // Cut inside a character, it is still too large rather than unreadable.
        let error = read_text("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}".as_bytes(), 8)
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some(TOO_LARGE));

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cookies.txt");
        fs::File::create(&path)?.set_len(MAX_FILE_LENGTH + 1)?;
        let error = read_file(&path, &SiteFilter::All)
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some(TOO_LARGE));
        Ok(())
    }

    #[test]
    fn browsers_are_found_with_the_names_of_their_profiles() -> Result<()> {
        let base = tempfile::tempdir()?;
        let folders = folders(base.path());
        assert!(installed_browsers_in(&folders).is_empty());

        let chrome = chrome_root(&folders);
        write(
            &chrome.join("Local State"),
            r#"{"profile":{"info_cache":{
                "Default":{"name":"Personal","user_name":"someone@example.com"},
                "Profile 2":{"name":"  ","user_name":""},
                "../outside":{"name":"Escape"},
                "Profile 3":{"name":"Never used"}}}}"#,
        )?;
        write(&chrome.join("Default/Network/Cookies"), "")?;
        write(&chrome.join("Profile 2/Cookies"), "")?;
        write(&chrome.join("../outside/Cookies"), "")?;

        let firefox = firefox_root(&folders);
        write(
            &firefox.join("profiles.ini"),
            "[General]\nVersion=2\n\n[Profile0]\nName=work\nIsRelative=1\nPath=Profiles/aa.work\n\n[Profile1]\nName=main\nIsRelative=1\nPath=Profiles/bb.default-release\n\n[Profile2]\nName=escape\nIsRelative=1\nPath=../escape\n\n[Profile3]\nName=empty\nIsRelative=1\nPath=Profiles/cc.empty\n",
        )?;
        write(&firefox.join("Profiles/aa.work/cookies.sqlite"), "")?;
        write(
            &firefox.join("Profiles/bb.default-release/cookies.sqlite"),
            "",
        )?;
        write(&firefox.join("../escape/cookies.sqlite"), "")?;

        let browsers = installed_browsers_in(&folders);
        let listed: Vec<(&str, Vec<(&str, Option<&str>)>)> = browsers
            .iter()
            .map(|browser| {
                (
                    browser.label,
                    browser
                        .profiles
                        .iter()
                        .map(|profile| (profile.name.as_str(), profile.account.as_deref()))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            vec![
                (
                    "Google Chrome",
                    vec![
                        ("Personal", Some("someone@example.com")),
                        ("Profile 2", None)
                    ]
                ),
                ("Firefox", vec![("main", None), ("work", None)]),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_browser_profile_is_read_through_the_public_call() -> Result<()> {
        let base = tempfile::tempdir()?;
        let folders = folders(base.path());
        let firefox = firefox_root(&folders);
        write(
            &firefox.join("profiles.ini"),
            "[Profile0]\nName=main\nIsRelative=1\nPath=main\n",
        )?;
        fs::create_dir_all(firefox.join("main"))?;
        firefox::tests::database(
            &firefox.join("main/cookies.sqlite"),
            16,
            &[firefox::tests::Row::new(".example.com", "session", "value")],
        )?;
        let browsers = installed_browsers_in(&folders);
        let browser = browsers
            .first()
            .ok_or_else(|| anyhow::anyhow!("no browser found"))?;
        let imported = read_browser(browser, 0, &SiteFilter::All)?;
        assert_eq!(imported.cookies.len(), 1);
        let error = read_browser(browser, 7, &SiteFilter::All)
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("That browser profile is no longer there.")
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_chromium_profile_is_decrypted_with_the_key_in_local_state() -> Result<()> {
        use chromium::tests::{Row, database, gcm_seal, with_host_hash, write_local_state};

        let base = tempfile::tempdir()?;
        let folders = folders(base.path());
        let chrome = chrome_root(&folders);
        let key = [7u8; 32];
        fs::create_dir_all(chrome.join("Default/Network"))?;
        write_local_state(&chrome, &key)?;
        database(
            &chrome.join("Default/Network/Cookies"),
            "24",
            &[Row {
                encrypted: gcm_seal(
                    &key,
                    b"v10",
                    &with_host_hash(".example.com", b"from-chrome"),
                )?,
                ..Row::new(".example.com", "session")
            }],
        )?;
        let browsers = installed_browsers_in(&folders);
        let browser = browsers
            .first()
            .ok_or_else(|| anyhow::anyhow!("no browser found"))?;
        let imported = read_browser(browser, 0, &SiteFilter::All)?;
        assert_eq!(
            imported.cookies.first().map(|cookie| cookie.value.as_str()),
            Some("from-chrome")
        );
        Ok(())
    }
}
