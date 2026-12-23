use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result};
use rusqlite::{Connection, Row};

use super::{
    BrowserProfile, Collector, Cookie, InstalledBrowser, Kind, SameSite, SystemFolders, read_copy,
    unreadable_database,
};

pub(super) const DATABASE: &str = "cookies.sqlite";
const LABEL: &str = "Firefox";

/// Where a `profiles.ini` can be. Linux has one per way of installing Firefox.
fn roots(folders: &SystemFolders) -> Vec<PathBuf> {
    if cfg!(target_os = "windows") {
        vec![folders.app_data.join("Mozilla/Firefox")]
    } else if cfg!(target_os = "macos") {
        vec![folders.home.join("Library/Application Support/Firefox")]
    } else {
        let flatpak = folders.home.join(".var/app/org.mozilla.firefox");
        vec![
            folders.home.join(".mozilla/firefox"),
            folders.config_home.join("mozilla/firefox"),
            folders.home.join("snap/firefox/common/.mozilla/firefox"),
            flatpak.join(".mozilla/firefox"),
            flatpak.join("config/mozilla/firefox"),
        ]
    }
}

pub(super) fn installed(folders: &SystemFolders) -> Option<InstalledBrowser> {
    let mut found = None;
    let mut profiles: Vec<BrowserProfile> = Vec::new();
    for root in roots(folders) {
        if !root.is_absolute() {
            continue;
        }
        let here = profiles_in(&root);
        if !here.is_empty() {
            found.get_or_insert(root);
            profiles.extend(here);
        }
    }
    // The profile Firefox itself makes for everyday use comes first.
    profiles.sort_by_key(|profile| {
        let folder = profile.directory.to_string_lossy();
        if folder.contains("default-release") {
            0
        } else if folder.contains("default") {
            1
        } else {
            2
        }
    });
    Some(InstalledBrowser {
        label: LABEL,
        profiles,
        kind: Kind::Firefox,
        root: found?,
    })
}

fn profiles_in(root: &Path) -> Vec<BrowserProfile> {
    let Ok(text) = std::fs::read_to_string(root.join("profiles.ini")) else {
        return Vec::new();
    };
    let mut sections: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            sections.push((name, Vec::new()));
        } else if let Some((key, value)) = line.split_once('=')
            && let Some((_, entries)) = sections.last_mut()
        {
            entries.push((key.trim(), value.trim()));
        }
    }
    sections
        .into_iter()
        .filter(|(section, _)| section.starts_with("Profile"))
        .filter_map(|(_, entries)| {
            let value = |wanted: &str| {
                entries
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(wanted))
                    .map(|(_, value)| *value)
                    .filter(|value| !value.is_empty())
            };
            let path = Path::new(value("Path")?);
            let directory = if value("IsRelative") == Some("1") {
                let stays_inside = path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)));
                stays_inside.then(|| root.join(path))?
            } else {
                path.is_absolute().then(|| path.to_path_buf())?
            };
            if !directory.join(DATABASE).is_file() {
                return None;
            }
            let folder_name = directory.file_name()?.to_string_lossy().into_owned();
            Some(BrowserProfile {
                name: value("Name").map_or(folder_name, str::to_string),
                account: None,
                directory,
            })
        })
        .collect()
}

#[derive(PartialEq)]
enum Origin {
    Own,
    Partitioned,
    /// A container, a private window or first-party isolation: logins the
    /// person's ordinary pages never see.
    Isolated,
}

/// Reads `originAttributes`, such as `^userContextId=2&partitionKey=...`.
fn origin(attributes: &str) -> Origin {
    if attributes.is_empty() {
        return Origin::Own;
    }
    let Some(attributes) = attributes.strip_prefix('^') else {
        return Origin::Isolated;
    };
    let mut origin = Origin::Own;
    for attribute in attributes.split('&') {
        match attribute.split_once('=') {
            Some((_, "" | "0")) => {}
            Some(("partitionKey", _)) => origin = Origin::Partitioned,
            _ => return Origin::Isolated,
        }
    }
    origin
}

pub(super) fn read_database(database: &Path, collector: &mut Collector) -> Result<()> {
    read_copy(database, LABEL, |connection| {
        rows(connection, collector).with_context(|| unreadable_database(LABEL))
    })
}

fn rows(connection: &Connection, collector: &mut Collector) -> rusqlite::Result<()> {
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    // Schema 16 (Firefox 142) started counting expiry in milliseconds.
    let unit = if version >= 16 { 1000 } else { 1 };
    let empty = connection.prepare("SELECT * FROM moz_cookies LIMIT 0")?;
    let columns = empty.column_names();
    let column = |name: &'static str, otherwise: &'static str| {
        if columns.contains(&name) {
            name
        } else {
            otherwise
        }
    };
    let mut statement = connection.prepare(&format!(
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, sameSite, {}, {} \
         FROM moz_cookies",
        column("originAttributes", "''"),
        column("isPartitionedAttributeSet", "0"),
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (cookie, origin) = match cookie(row, unit) {
            Ok(read) => read,
            Err(error) => {
                log::debug!("skipping an unreadable cookie row: {error}");
                collector.imported.skipped.unreadable += 1;
                continue;
            }
        };
        if !collector.admit(&cookie.domain, &cookie.name, cookie.expires) {
            continue;
        }
        match origin {
            Origin::Own => collector.push(cookie),
            Origin::Partitioned => collector.imported.skipped.partitioned += 1,
            Origin::Isolated => collector.imported.skipped.isolated += 1,
        }
    }
    Ok(())
}

fn cookie(row: &Row, expiry_unit: i64) -> rusqlite::Result<(Cookie, Origin)> {
    let expiry: i64 = row.get(4)?;
    let cookie = Cookie {
        domain: row.get(0)?,
        name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        value: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        path: row.get(3)?,
        expires: (expiry > 0).then(|| expiry / expiry_unit),
        secure: row.get(5)?,
        http_only: row.get(6)?,
        same_site: match row.get::<_, i64>(7)? {
            0 => Some(SameSite::None),
            1 => Some(SameSite::Lax),
            2 => Some(SameSite::Strict),
            _ => None,
        },
    };
    let mut origin = origin(&row.get::<_, String>(8)?);
    if origin == Origin::Own && row.get::<_, bool>(9)? {
        origin = Origin::Partitioned;
    }
    Ok((cookie, origin))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::cookies::{Imported, SameSite, SiteFilter};
    use rusqlite::Connection;

    const NOW: i64 = 1_800_000_000;

    pub(in crate::cookies) struct Row {
        host: String,
        name: String,
        value: String,
        expiry: i64,
        same_site: i64,
        origin: String,
        partitioned_attribute: i64,
    }

    impl Row {
        pub(in crate::cookies) fn new(host: &str, name: &str, value: &str) -> Self {
            Self {
                host: host.into(),
                name: name.into(),
                value: value.into(),
                expiry: 0,
                same_site: 256,
                origin: String::new(),
                partitioned_attribute: 0,
            }
        }
    }

    pub(in crate::cookies) fn database(
        path: &Path,
        version: i64,
        rows: &[Row],
    ) -> Result<Connection> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "CREATE TABLE moz_cookies(id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL,
                 name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER, isSecure INTEGER,
                 isHttpOnly INTEGER, sameSite INTEGER, isPartitionedAttributeSet INTEGER);",
        )?;
        connection.pragma_update(None, "user_version", version)?;
        for row in rows {
            connection.execute(
                "INSERT INTO moz_cookies (originAttributes, name, value, host, path, expiry, \
                 isSecure, isHttpOnly, sameSite, isPartitionedAttributeSet) \
                 VALUES (?1, ?2, ?3, ?4, '/', ?5, 0, 1, ?6, ?7)",
                rusqlite::params![
                    row.origin,
                    row.name,
                    row.value,
                    row.host,
                    row.expiry,
                    row.same_site,
                    row.partitioned_attribute
                ],
            )?;
        }
        Ok(connection)
    }

    fn collect(database: &Path, sites: &SiteFilter) -> Result<Imported> {
        let mut collector = Collector::new(sites, NOW);
        read_database(database, &mut collector)?;
        Ok(collector.imported)
    }

    fn names(imported: &Imported) -> Vec<&str> {
        imported
            .cookies
            .iter()
            .map(|cookie| cookie.name.as_str())
            .collect()
    }

    #[test]
    fn expiry_is_in_seconds_before_schema_16_and_milliseconds_from_it_on() -> Result<()> {
        let directory = tempfile::tempdir()?;
        for (version, unit) in [(15, 1), (16, 1000)] {
            let path = directory.path().join(format!("cookies-{version}.sqlite"));
            database(
                &path,
                version,
                &[
                    Row {
                        expiry: (NOW + 60) * unit,
                        ..Row::new("a.com", "later", "v")
                    },
                    Row {
                        expiry: (NOW - 60) * unit,
                        ..Row::new("a.com", "gone", "v")
                    },
                    Row::new("a.com", "session", "v"),
                ],
            )?;
            let imported = collect(&path, &SiteFilter::All)?;
            let expires: Vec<_> = imported
                .cookies
                .iter()
                .map(|cookie| cookie.expires)
                .collect();
            assert_eq!(expires, [Some(NOW + 60), None], "schema {version}");
            assert_eq!(imported.skipped.expired, 1);
        }
        Ok(())
    }

    #[test]
    fn partitions_and_containers_are_counted_and_left_behind() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cookies.sqlite");
        let origin = |origin: &str, name: &str| Row {
            origin: origin.into(),
            ..Row::new("a.com", name, "v")
        };
        database(
            &path,
            16,
            &[
                origin("", "kept"),
                origin("^userContextId=0", "kept-too"),
                origin("^partitionKey=%28https%2Ctop.com%29", "partitioned"),
                Row {
                    partitioned_attribute: 1,
                    ..origin("", "partitioned-without-key")
                },
                origin("^userContextId=2", "container"),
                origin("^privateBrowsingId=1", "private"),
                origin("^firstPartyDomain=top.com", "isolated"),
                origin("garbled", "unknown"),
                Row::new("other.net", "elsewhere", "v"),
            ],
        )?;
        let imported = collect(&path, &SiteFilter::Only(vec!["a.com".into()]))?;
        assert_eq!(names(&imported), ["kept", "kept-too"]);
        assert_eq!(imported.skipped.partitioned, 2);
        assert_eq!(imported.skipped.isolated, 4);
        assert_eq!(imported.skipped.total(), 6);
        Ok(())
    }

    #[test]
    fn every_field_is_carried_over() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cookies.sqlite");
        let row = |name: &str, same_site: i64| Row {
            same_site,
            ..Row::new(".a.com", name, "the-value")
        };
        database(
            &path,
            16,
            &[
                row("none", 0),
                row("lax", 1),
                row("strict", 2),
                row("unset", 256),
            ],
        )?;
        let imported = collect(&path, &SiteFilter::All)?;
        let same_site: Vec<_> = imported
            .cookies
            .iter()
            .map(|cookie| cookie.same_site)
            .collect();
        assert_eq!(
            same_site,
            [
                Some(SameSite::None),
                Some(SameSite::Lax),
                Some(SameSite::Strict),
                None
            ]
        );
        let first = imported
            .cookies
            .first()
            .ok_or_else(|| anyhow::anyhow!("empty"))?;
        assert_eq!(
            (
                first.domain.as_str(),
                first.value.as_str(),
                first.path.as_str()
            ),
            (".a.com", "the-value", "/")
        );
        assert!(first.http_only && !first.secure);
        Ok(())
    }

    #[test]
    fn rows_in_the_write_ahead_log_are_read_and_an_old_schema_works() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cookies.sqlite");
        let connection = Connection::open(&path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE moz_cookies(name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER,
                 isSecure INTEGER, isHttpOnly INTEGER, sameSite INTEGER);
             INSERT INTO moz_cookies VALUES ('old', 'v', 'a.com', '/', 0, 1, 0, 1);",
        )?;
        let imported = collect(&path, &SiteFilter::All)?;
        assert_eq!(names(&imported), ["old"]);
        Ok(())
    }

    #[test]
    fn a_file_that_is_not_a_database_says_so_without_its_content() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cookies.sqlite");
        std::fs::write(&path, "secret-value that is not a database")?;
        let error = collect(&path, &SiteFilter::All)
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default();
        assert!(error.contains("Close Firefox"), "{error}");
        assert!(!error.contains("secret-value"), "{error}");
        let missing = collect(&directory.path().join("none.sqlite"), &SiteFilter::All)
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            missing.as_deref(),
            Some("Firefox has no cookies for this profile.")
        );
        Ok(())
    }
}
