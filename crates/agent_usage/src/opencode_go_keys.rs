//! Where OpenCode keeps a Go key of its own: its database from version 2 on,
//! the sign-ins it is handed in a variable, `auth.json` before that, and last
//! the variable that names a key. Read, never written.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    usage_machine::{Machine, one_line},
    usage_secrets::Secret,
};

const INTEGRATION_ID: &str = "opencode-go";
/// What OpenCode reads instead of `auth.json` when it is set.
const INLINE_VARIABLE: &str = "OPENCODE_AUTH_CONTENT";
const API_KEY_VARIABLE: &str = "OPENCODE_API_KEY";
const MAX_AUTH_FILE_BYTES: u64 = 1_000_000;

/// opencode's own order for picking among several stored credentials.
const CREDENTIAL_QUERY: &str = "select value from credential where integration_id = ?1 \
     order by active desc, time_created desc, id desc limit 8";

/// Where opencode keeps its data.
pub(crate) fn data_directory(home: &Path, var: impl Fn(&str) -> Option<String>) -> PathBuf {
    var("XDG_DATA_HOME")
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local").join("share"))
        .join("opencode")
}

/// A Go key from one stored credential's JSON value.
fn key_from_credential(value: &str, key_type: &str) -> Option<Secret> {
    let value: Value = serde_json::from_str(value).ok()?;
    if value.get("type")?.as_str()? != key_type {
        return None;
    }
    one_line(value.get("key")?.as_str()?)
}

/// The Go key in opencode's database, if it has one.
pub(crate) fn key_from_database(path: &Path) -> Option<Secret> {
    if !path.is_file() {
        return None;
    }
    // Read-only, so "nothing is written here" is sqlite's guarantee: opencode
    // may be running and writing to this file right now.
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| log::debug!("opencode go usage: the database could not be opened: {error}"))
    .ok()?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(|error| log::debug!("opencode go usage: {error}"))
        .ok()?;
    let mut statement = connection
        .prepare(CREDENTIAL_QUERY)
        .map_err(|error| log::debug!("opencode go usage: no credential table: {error}"))
        .ok()?;
    let values = statement
        .query_map([INTEGRATION_ID], |row| row.get::<_, String>(0))
        .ok()?;
    values
        .filter_map(Result::ok)
        .find_map(|value| key_from_credential(&value, "key"))
}

/// The Go key in what `auth.json` holds, if it has one.
pub(crate) fn key_from_auth_file(auth: &str) -> Option<Secret> {
    let auth: Value = serde_json::from_str(auth).ok()?;
    let record = auth.get(INTEGRATION_ID)?;
    key_from_credential(&record.to_string(), "api")
}

fn read_auth_file(path: &Path) -> Option<Secret> {
    std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.len() <= MAX_AUTH_FILE_BYTES)
        .and_then(|_| std::fs::read_to_string(path).ok())
        .and_then(|auth| key_from_auth_file(&Zeroizing::new(auth)))
}

/// The key of OpenCode's on `machine`. Blocking.
pub(crate) fn of_opencode(machine: &Machine) -> Option<Secret> {
    let data = data_directory(&machine.home, |name| {
        machine.variable(name).map(|value| value.to_string())
    });
    key_from_database(&data.join("opencode.db"))
        .or_else(|| {
            let inline = machine.variable(INLINE_VARIABLE)?;
            key_from_auth_file(&inline)
        })
        .or_else(|| read_auth_file(&data.join("auth.json")))
        .or_else(|| one_line(&machine.variable(API_KEY_VARIABLE)?))
}
