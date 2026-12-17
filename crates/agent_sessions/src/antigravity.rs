use crate::{
    AgentCommand, AgentKind, Availability, Deletion, Fork, SessionCounts, SessionProvider,
    SessionSummary,
};
use anyhow::{Context as _, Result};
use rusqlite::{Connection, OpenFlags};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use util::ResultExt as _;

const DB_NAME: &str = "conversation_summaries.db";

/// A conversation with a parent is one a subagent ran inside another; the
/// person had the parent.
const LIST_QUERY: &str = "select conversation_id, title, preview, last_modified_time, \
     workspace_uris from conversation_summaries where parent_conversation_id = '' \
     order by last_modified_time desc";

const FIND_QUERY: &str = "select conversation_id, title, preview, last_modified_time, \
     workspace_uris from conversation_summaries where conversation_id = ?1 limit 1";

const SUBAGENT_COUNT_QUERY: &str =
    "select count(*) from conversation_summaries where parent_conversation_id = ?1";

const SUBAGENTS_QUERY: &str =
    "select conversation_id from conversation_summaries where parent_conversation_id = ?1";

/// `agy` 1.5.6 also links a subagent to its parent here; an older store
/// lacks the table.
const PARENTS_QUERY: &str = "select conversation_id from conversation_parents where parent_id = ?1";

const WORKSPACES_QUERY: &str =
    "select workspace_uris from conversation_summaries where conversation_id = ?1";

/// The tables of `conversation_summaries.db` that hold a conversation's own
/// rows under its id: the summary, the full-text search chunks of its steps,
/// and its link to a parent. A table an older `agy` lacks is skipped.
const ROW_TABLES: [&str; 3] = [
    "conversation_summaries",
    "conversations_fts",
    "conversation_parents",
];

/// The folders that keep one entry per conversation, named by its id plus a
/// suffix. Nothing else under the root is named by a conversation but the
/// presence lock, which is removed last (see [`PresenceLocks`]).
const CONVERSATION_ENTRIES: [(&str, &str); 6] = [
    ("conversations", ".db"),
    ("conversations", ".db-wal"),
    ("conversations", ".db-shm"),
    ("conversations", ".db-journal"),
    ("brain", ""),
    ("annotations", ".pbtxt"),
];

const PRESENCE_FOLDER: &str = "presence";

/// How long a delete waits for `agy` to finish a write of its own before it
/// gives up and changes nothing.
const DELETE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// The conversation list `agy` keeps in
/// `~/.gemini/antigravity-cli/conversation_summaries.db`.
///
/// Every read is read-only; the one write is a confirmed delete of one
/// conversation (see [`Self::remove_conversation`]). Only the summary table is
/// read. Each conversation's steps sit in a
/// database of their own as undocumented binary blobs, so there is no
/// transcript here, only a history list.
pub struct AntigravityProvider {
    root: PathBuf,
}

impl AntigravityProvider {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn default_root() -> PathBuf {
        util::paths::home_dir()
            .join(".gemini")
            .join("antigravity-cli")
    }

    fn database_path(&self) -> PathBuf {
        self.root.join(DB_NAME)
    }

    /// Removes one conversation and the subagent conversations it ran (one
    /// level down; theirs are not listed on their own): rows first, then files,
    /// then the presence locks.
    ///
    /// Nothing changes while `agy` has any of them open: each one's presence
    /// lock is taken first, and one held elsewhere refuses the whole delete.
    /// Rows next because the summary row is what makes the conversation exist,
    /// to `agy`'s own list and to this editor's. The write lock is taken before
    /// anything changes, so a busy store refuses with nothing touched; once the
    /// rows are committed, a file that fails to go is an unlisted leftover, and
    /// a second delete removes it. The reverse order would leave a listed
    /// conversation whose files are gone whenever the database write failed.
    fn remove_conversation(&self, id: &str, busy_timeout: Duration) -> Result<()> {
        anyhow::ensure!(
            is_valid_conversation_id(id),
            "refusing to delete {id:?}: it is not an Antigravity conversation id"
        );
        let root = std::fs::canonicalize(&self.root)
            .with_context(|| format!("{} is not readable", self.root.display()))?;
        // A read-only probe first: a summary table of a shape this reader does
        // not know is not one to delete from.
        let subagents = self
            .with_connection(|connection| {
                connection.prepare(FIND_QUERY).map(drop)?;
                subagent_ids(connection, id)
            })
            .context("the conversation list is not one Zode knows; nothing was deleted")?;
        let ids: Vec<&str> = std::iter::once(id)
            .chain(subagents.iter().map(String::as_str))
            .collect();

        let locks = PresenceLocks::take(&root, &ids)?;
        if let Err(error) = self.delete_rows(&ids, busy_timeout) {
            locks.give_up();
            return Err(error);
        }
        let entries: Vec<PathBuf> = ids
            .iter()
            .flat_map(|id| conversation_entries(&root, id))
            .collect();
        let mut failures = remove_entries(&entries);
        failures.extend(locks.remove());
        anyhow::ensure!(
            failures.is_empty(),
            "the conversation is gone from the list, but these files stayed: {}",
            failures.join("; ")
        );
        Ok(())
    }

    /// Deletes the conversations' rows from every table keyed by their ids, in
    /// one write transaction on a connection opened read-write for this alone.
    fn delete_rows(&self, ids: &[&str], busy_timeout: Duration) -> Result<()> {
        let path = self.database_path();
        let mut connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .with_context(|| format!("{} cannot be opened for writing", path.display()))?;
        connection.busy_timeout(busy_timeout)?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(store_in_use)?;
        for table in ROW_TABLES {
            let exists: bool = transaction.query_row(
                "select exists(select 1 from sqlite_master where name = ?1)",
                [table],
                |row| row.get(0),
            )?;
            if !exists {
                continue;
            }
            let mut statement = transaction
                .prepare(&format!("delete from {table} where conversation_id = ?1"))
                .with_context(|| format!("deleting from {table} failed; nothing was deleted"))?;
            for id in ids {
                statement.execute([id]).with_context(|| {
                    format!("deleting from {table} failed; nothing was deleted")
                })?;
            }
        }
        transaction.commit().map_err(store_in_use)
    }

    /// A store that is not there means the CLI was never run here: that is no
    /// reason for a warning on every sweep. A store that is there and still
    /// cannot be read is.
    fn report_unreadable(&self, error: &anyhow::Error) {
        if self.database_path().is_file() {
            log::warn!("Antigravity conversation list unreadable: {error:#}");
        } else {
            log::debug!("Antigravity conversation list unreadable: {error:#}");
        }
    }

    /// Read-only, so the CLI writing beside it is never locked out. A busy
    /// database is an `Err` here, and the next sweep reads it again.
    fn with_connection<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let path = self.database_path();
        let connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("{} is not readable", path.display()))?;
        read(&connection)
    }
}

impl SessionProvider for AntigravityProvider {
    fn agent(&self) -> AgentKind {
        AgentKind::Antigravity
    }

    fn availability(&self) -> Availability {
        let path = self.database_path();
        if !path.is_file() {
            return Availability::Unavailable(format!("no {DB_NAME} in {}", self.root.display()));
        }
        match self.with_connection(|connection| Ok(connection.prepare(LIST_QUERY).map(drop)?)) {
            Ok(()) => Availability::Ready,
            Err(error) => Availability::Unavailable(format!(
                "{} is not an Antigravity conversation list: {error:#}",
                path.display()
            )),
        }
    }

    fn list(&self) -> Result<Vec<SessionSummary>> {
        let rows = self.with_connection(|connection| {
            let mut statement = connection.prepare(LIST_QUERY)?;
            let rows = statement
                .query_map([], Row::from_sqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        });
        match rows {
            Ok(rows) => Ok(rows.into_iter().filter_map(Row::into_summary).collect()),
            Err(error) => {
                self.report_unreadable(&error);
                Ok(Vec::new())
            }
        }
    }

    fn find(&self, id: &str) -> Result<Option<SessionSummary>> {
        if !is_valid_conversation_id(id) {
            return Ok(None);
        }
        let id = id.to_string();
        let found = self.with_connection(move |connection| {
            let mut statement = connection.prepare(FIND_QUERY)?;
            let mut rows = statement.query_map([&id], Row::from_sqlite)?;
            Ok(rows.next().transpose()?)
        });
        match found {
            Ok(found) => Ok(found.and_then(Row::into_summary)),
            Err(error) => {
                self.report_unreadable(&error);
                Ok(None)
            }
        }
    }

    fn new_session_command(&self, _id: &str, _cwd: &Path) -> Option<AgentCommand> {
        // `agy` mints its own conversation id and takes none from outside.
        None
    }

    fn counts(&self, session: &SessionSummary) -> Result<SessionCounts> {
        let id = session.id.to_string();
        let subagents = self.with_connection(move |connection| {
            let count: i64 = connection.query_row(SUBAGENT_COUNT_QUERY, [&id], |row| row.get(0))?;
            Ok(count)
        });
        match subagents {
            Ok(count) => Ok(SessionCounts {
                // The table counts steps, which are not messages.
                messages: None,
                subagents: count.max(0) as usize,
            }),
            Err(error) => {
                self.report_unreadable(&error);
                Ok(SessionCounts::default())
            }
        }
    }

    /// `agy --conversation <id>`. `agy` has no flag to branch a conversation.
    fn resume_command(&self, session: &SessionSummary, fork: Fork) -> Option<AgentCommand> {
        match fork {
            Fork::Continue => Some(AgentCommand {
                program: "agy".to_string(),
                args: vec!["--conversation".to_string(), session.id.to_string()],
                cwd: session.cwd.clone(),
            }),
            Fork::New => None,
        }
    }

    /// `agy` 1.5.6 lists no command that deletes a conversation, so this
    /// provider removes it: see [`Self::remove_from_store`].
    fn deletion(&self, _session: &SessionSummary) -> Deletion {
        Deletion::Store
    }

    fn remove_from_store(&self, id: &str) -> Result<()> {
        self.remove_conversation(id, DELETE_BUSY_TIMEOUT)
    }

    fn spans_several_folders(&self, session: &SessionSummary) -> bool {
        let id = session.id.to_string();
        let uris = self.with_connection(move |connection| {
            let uris: String = connection.query_row(WORKSPACES_QUERY, [&id], |row| row.get(0))?;
            Ok(uris)
        });
        match uris {
            Ok(uris) => serde_json::from_str::<Vec<String>>(&uris).map_or(true, |uris| {
                uris.iter()
                    .filter(|uri| file_uri_to_path(uri).is_some())
                    .count()
                    > 1
            }),
            Err(error) => {
                log::warn!(
                    "Antigravity conversation {} unreadable: {error:#}",
                    session.id
                );
                true
            }
        }
    }
}

/// The conversations `id` ran as subagents, one level down: those its summary
/// row or its parent link names it the parent of. Only a UUID is kept, since
/// each id names files to remove.
fn subagent_ids(connection: &Connection, id: &str) -> Result<Vec<String>> {
    let mut found = std::collections::BTreeSet::new();
    let has_parents_table: bool = connection.query_row(
        "select exists(select 1 from sqlite_master where name = 'conversation_parents')",
        [],
        |row| row.get(0),
    )?;
    let queries = if has_parents_table {
        &[SUBAGENTS_QUERY, PARENTS_QUERY][..]
    } else {
        &[SUBAGENTS_QUERY][..]
    };
    for query in queries {
        let mut statement = connection.prepare(query)?;
        let rows = statement.query_map([id], |row| text_column(row, 0))?;
        for child in rows {
            if let Some(child) = child?
                && child != id
                && is_valid_conversation_id(&child)
            {
                found.insert(child);
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// The presence locks of the conversations being deleted, held for the whole
/// delete.
///
/// `agy` holds an exclusive advisory lock (`flock` on Unix, `LockFileEx` on
/// Windows) on `presence/<id>.lock` while a conversation is open in it, and
/// reports a second instance with "presence: held by another process". Taking
/// the same lock without waiting tells an open conversation apart from a closed
/// one, and keeps `agy` from opening it while it is being deleted.
struct PresenceLocks {
    held: Vec<PresenceLock>,
}

struct PresenceLock {
    path: PathBuf,
    /// Kept open: the lock lasts as long as the handle.
    file: std::fs::File,
    /// This delete made the file to lock it, so a refusal takes it away again.
    created: bool,
}

impl PresenceLocks {
    /// Locks every id's presence file, or none: the first one held elsewhere
    /// refuses the delete and lets go of the rest.
    fn take(root: &Path, ids: &[&str]) -> Result<Self> {
        let mut locks = Self { held: Vec::new() };
        let folder = match std::fs::canonicalize(root.join(PRESENCE_FOLDER)) {
            Ok(folder) => folder,
            // No folder, so nothing is open: `agy` makes it to open one.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(locks),
            Err(error) => {
                return Err(anyhow::Error::new(error)
                    .context("Antigravity's presence folder is unreadable; nothing was deleted"));
            }
        };
        anyhow::ensure!(
            folder.starts_with(root) && folder != root,
            "Antigravity's presence folder resolves outside {}; nothing was deleted",
            root.display()
        );
        for id in ids {
            match PresenceLock::take(&folder.join(format!("{id}.lock"))) {
                Ok(lock) => locks.held.push(lock),
                Err(error) => {
                    locks.give_up();
                    return Err(error);
                }
            }
        }
        Ok(locks)
    }

    /// Lets go, taking away only the files this delete made.
    fn give_up(self) {
        for lock in self.held {
            if lock.created {
                std::fs::remove_file(&lock.path).log_err();
            }
        }
    }

    /// Removes every lock file while still holding it, so `agy` cannot open
    /// the conversation in between; answers what stayed.
    fn remove(self) -> Vec<String> {
        let paths: Vec<PathBuf> = self.held.iter().map(|lock| lock.path.clone()).collect();
        let failures = remove_entries(&paths);
        drop(self);
        failures
    }
}

impl PresenceLock {
    fn take(path: &Path) -> Result<Self> {
        let created = match path.symlink_metadata() {
            Ok(metadata) => {
                anyhow::ensure!(
                    metadata.file_type().is_file(),
                    "{} is not a lock file; nothing was deleted",
                    path.display()
                );
                false
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "{} is unreadable; nothing was deleted",
                    path.display()
                )));
            }
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(created)
            .open(path)
            .with_context(|| format!("{} cannot be opened; nothing was deleted", path.display()))?;
        let lock = Self {
            path: path.to_path_buf(),
            file,
            created,
        };
        match lock.file.try_lock() {
            Ok(()) => Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => {
                Self::forget(lock);
                anyhow::bail!(
                    "the conversation or one of its subagents is open in agy; \
                     close it there and try again. Nothing was deleted"
                )
            }
            Err(std::fs::TryLockError::Error(error)) => {
                Self::forget(lock);
                Err(anyhow::Error::new(error)
                    .context("the conversation's presence lock failed; nothing was deleted"))
            }
        }
    }

    fn forget(lock: Self) {
        PresenceLocks { held: vec![lock] }.give_up();
    }
}

/// A busy or locked database as the reason a delete changed nothing, rather
/// than sqlite's own code.
fn store_in_use(error: rusqlite::Error) -> anyhow::Error {
    let busy = matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    );
    if busy {
        anyhow::anyhow!(
            "Antigravity's conversation list is in use, probably by a running agy; \
             nothing was deleted, try again once it is idle"
        )
    } else {
        anyhow::Error::new(error).context("nothing was deleted")
    }
}

/// The paths named by conversation `id` under the store at `root` (already
/// canonical), each inside a folder that really resolves inside the root.
///
/// A folder that resolves elsewhere -- a link out of the store -- is skipped
/// whole, so nothing outside the root is ever reached through it. The entry
/// itself is not resolved: a link named by the id is removed as a link.
fn conversation_entries(root: &Path, id: &str) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    for (folder, suffix) in CONVERSATION_ENTRIES {
        let Ok(folder_path) = std::fs::canonicalize(root.join(folder)) else {
            continue;
        };
        if !folder_path.starts_with(root) || folder_path == root {
            log::warn!(
                "not deleting from Antigravity's {folder} folder: it resolves outside {}",
                root.display()
            );
            continue;
        }
        let entry = folder_path.join(format!("{id}{suffix}"));
        if entry.symlink_metadata().is_ok() {
            entries.push(entry);
        }
    }
    entries
}

/// Removes every entry, carrying on past a failure so one stuck file does not
/// keep the rest; answers every entry that stayed.
fn remove_entries(entries: &[PathBuf]) -> Vec<String> {
    let mut failures = Vec::new();
    for entry in entries {
        if let Err(error) = remove_entry(entry)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failures.push(format!("{}: {error}", entry.display()));
        }
    }
    failures
}

/// Removes one entry without following a link: a link goes as a link, a
/// folder with everything in it (`remove_dir_all` does not follow links inside).
fn remove_entry(entry: &Path) -> std::io::Result<()> {
    let file_type = entry.symlink_metadata()?.file_type();
    if file_type.is_dir() {
        std::fs::remove_dir_all(entry)
    } else {
        // A link to a folder is removed with `remove_dir` on Windows.
        std::fs::remove_file(entry).or_else(|error| {
            if file_type.is_symlink() {
                std::fs::remove_dir(entry)
            } else {
                Err(error)
            }
        })
    }
}

/// A UUID: hex digits and dashes, 36 long. Checked where a summary is made,
/// since the id goes into the resume command's argv, and a value starting with
/// `-` would be read by `agy` as a flag.
fn is_valid_conversation_id(id: &str) -> bool {
    id.len() == 36
        && id
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
        && !id.starts_with('-')
}

/// A row as read, each column `None` unless it holds text. The table is
/// `agy`'s to shape, and a typed read would fail the whole query on the one
/// row it wrote a NULL or a number into.
struct Row {
    id: Option<String>,
    title: Option<String>,
    preview: Option<String>,
    last_modified: Option<String>,
    workspace_uris: Option<String>,
}

impl Row {
    fn from_sqlite(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: text_column(row, 0)?,
            title: text_column(row, 1)?,
            preview: text_column(row, 2)?,
            last_modified: text_column(row, 3)?,
            workspace_uris: text_column(row, 4)?,
        })
    }

    fn into_summary(self) -> Option<SessionSummary> {
        let Some(id) = self.id.filter(|id| is_valid_conversation_id(id)) else {
            log::warn!("dropping an Antigravity conversation whose id is not a UUID");
            return None;
        };
        let title = self
            .title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        Some(SessionSummary {
            id: Arc::from(id.as_str()),
            agent: AgentKind::Antigravity,
            title,
            preview: self
                .preview
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string(),
            preview_speaker: None,
            cwd: self
                .workspace_uris
                .as_deref()
                .and_then(first_workspace)
                .unwrap_or_default(),
            branch: None,
            model: None,
            updated_at: self
                .last_modified
                .as_deref()
                .and_then(parse_timestamp)
                .unwrap_or(UNIX_EPOCH),
            log_path: None,
            log_bytes: 0,
        })
    }
}

/// Column `index` when it holds UTF-8 text, otherwise `None`. Only a column
/// the query does not have is an error.
fn text_column(row: &rusqlite::Row, index: usize) -> rusqlite::Result<Option<String>> {
    Ok(match row.get_ref(index)? {
        rusqlite::types::ValueRef::Text(bytes) => {
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
        _ => None,
    })
}

/// The first `file://` URI of the JSON array `agy` stores, as a path.
fn first_workspace(uris: &str) -> Option<PathBuf> {
    let uris: Vec<String> = serde_json::from_str(uris).ok()?;
    uris.iter().find_map(|uri| file_uri_to_path(uri))
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?;
    let decoded = percent_decode(encoded)?;
    // `file:///C:/work` names `C:/work` on Windows.
    let bytes = decoded.as_bytes();
    let path = if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    let path = PathBuf::from(path);
    (path.is_absolute() || path.has_root()).then_some(path)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    (!decoded.contains('\0')).then_some(decoded)
}

/// `2026-08-25 12:06:29.0409+00:00`, the way Go writes a time into sqlite.
/// A `T` or a `Z` is taken too.
fn parse_timestamp(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = text.get(range)?;
        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse().ok())
            .flatten()
    };
    let year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    if text.get(4..5)? != "-"
        || text.get(7..8)? != "-"
        || !matches!(text.get(10..11)?, " " | "T")
        || text.get(13..14)? != ":"
        || text.get(16..17)? != ":"
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut nanos = 0u32;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let kept = &fraction[..digits.min(9)];
        nanos = kept.parse::<u32>().ok()? * 10u32.pow(9 - kept.len() as u32);
        rest = &fraction[digits..];
    }
    let offset_seconds = match rest {
        "" | "Z" => 0,
        offset => {
            let sign = match offset.get(0..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let hours: i64 = offset.get(1..3)?.parse().ok()?;
            let minutes: i64 = offset.get(4..6)?.parse().ok()?;
            if offset.get(3..4)? != ":" || offset.len() != 6 {
                return None;
            }
            sign * (hours * 3600 + minutes * 60)
        }
    };
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
        - offset_seconds;
    let seconds = u64::try_from(seconds).ok()?;
    Some(UNIX_EPOCH + Duration::new(seconds, nanos))
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar
/// (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "11111111-2222-4333-8444-555555555555";
    const SECOND: &str = "66666666-7777-4888-9999-aaaaaaaaaaaa";
    const CHILD: &str = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";

    /// The columns `agy` 1.5.6 declares, with made-up rows.
    fn store(dir: &Path) -> Connection {
        let connection = Connection::open(dir.join(DB_NAME)).expect("the fixture opens");
        connection
            .execute_batch(
                "create table `conversation_summaries` (
                    `conversation_id` text, `title` text not null default '',
                    `preview` text not null default '', `step_count` integer not null default 0,
                    `last_modified_time` datetime not null, `workspace_uris` text not null,
                    `status` text not null default '', `parent_conversation_id` text not null default '',
                    `nesting_depth` integer not null default 0, `killed` numeric not null default false,
                    `last_user_input_time` datetime not null, raw_summary blob,
                    primary key (`conversation_id`)
                 );",
            )
            .expect("the fixture schema is made");
        connection
    }

    fn insert(
        connection: &Connection,
        id: &str,
        title: &str,
        modified: &str,
        workspaces: &str,
        parent: &str,
    ) {
        connection
            .execute(
                "insert into conversation_summaries (conversation_id, title, preview,
                    last_modified_time, workspace_uris, parent_conversation_id,
                    last_user_input_time)
                 values (?1, ?2, 'a preview', ?3, ?4, ?5, ?3)",
                rusqlite::params![id, title, modified, workspaces, parent],
            )
            .expect("the fixture row is inserted");
    }

    fn summary(id: &str) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Antigravity,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from("/w/project"),
            branch: None,
            model: None,
            updated_at: UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    #[test]
    fn the_list_holds_top_level_conversations_newest_first_with_their_folder() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        insert(
            &connection,
            FIRST,
            "Older",
            "2026-08-25 12:06:29.0409+00:00",
            r#"["file:///w/my%20project"]"#,
            "",
        );
        insert(
            &connection,
            SECOND,
            "",
            "2026-08-25 12:15:50.116088+00:00",
            r#"["file:///w/other"]"#,
            "",
        );
        insert(
            &connection,
            CHILD,
            "A subagent",
            "2026-08-25 13:00:00+00:00",
            r#"["file:///w/other"]"#,
            FIRST,
        );
        let provider = AntigravityProvider::new(dir.path().to_path_buf());

        assert_eq!(provider.availability(), Availability::Ready);
        let listed = provider
            .list()
            .expect("an unreadable store is not an error");
        let ids: Vec<&str> = listed.iter().map(|session| &*session.id).collect();
        assert_eq!(ids, vec![SECOND, FIRST], "newest first, no subagent");
        assert_eq!(listed[1].title, "Older");
        assert_eq!(listed[0].title, SECOND, "an untitled one goes by its id");
        assert_eq!(listed[1].cwd, PathBuf::from("/w/my project"));
        assert_eq!(listed[1].preview, "a preview");
        assert_eq!(listed[0].agent, AgentKind::Antigravity);
        assert!(listed[0].updated_at > listed[1].updated_at);
        assert_eq!(
            provider
                .counts(&summary(FIRST))
                .expect("counts never fail")
                .subagents,
            1
        );
    }

    #[test]
    fn a_row_whose_id_is_not_a_uuid_is_left_out() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        insert(
            &connection,
            "--help-me-please-0000000000000000000",
            "Flag",
            "2026-08-25 12:00:00+00:00",
            "[]",
            "",
        );
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        assert!(provider.list().expect("never an error").is_empty());
        assert_eq!(
            provider
                .find("--help-me-please-0000000000000000000")
                .expect("never an error"),
            None
        );
    }

    /// One row a newer or damaged `agy` wrote oddly costs that row at most,
    /// never the rest of the list.
    #[test]
    fn a_row_with_a_null_or_non_text_column_costs_only_that_row() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        insert(
            &connection,
            FIRST,
            "Fine",
            "2026-08-25 12:00:00+00:00",
            r#"["file:///w/one"]"#,
            "",
        );
        let odd_rows = [
            // No id at all: nothing to resume it by.
            rusqlite::params![
                rusqlite::types::Null,
                "No id",
                "2026-08-25 12:01:00+00:00",
                "[]"
            ],
            // A time written as a number.
            rusqlite::params![SECOND, "Numeric time", 1_787_659_589, "[]"],
            // The workspaces written as bytes.
            rusqlite::params![
                CHILD,
                "Blob workspaces",
                "2026-08-25 12:02:00+00:00",
                vec![0xffu8, 0x00]
            ],
        ];
        for params in odd_rows {
            connection
                .execute(
                    "insert into conversation_summaries (conversation_id, title,
                        last_modified_time, workspace_uris, last_user_input_time)
                     values (?1, ?2, ?3, ?4, ?3)",
                    params,
                )
                .expect("the odd row is inserted");
        }
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        let listed = provider.list().expect("never an error");
        let mut titles: Vec<&str> = listed
            .iter()
            .map(|session| session.title.as_str())
            .collect();
        titles.sort_unstable();
        assert_eq!(titles, vec!["Blob workspaces", "Fine", "Numeric time"]);
        let numeric = provider
            .find(SECOND)
            .expect("never an error")
            .expect("the row with a numeric time is kept");
        assert_eq!(numeric.updated_at, UNIX_EPOCH);
        let blob = provider
            .find(CHILD)
            .expect("never an error")
            .expect("the row with byte workspaces is kept");
        assert_eq!(blob.cwd, PathBuf::new());
    }

    #[test]
    fn find_answers_for_one_conversation() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        insert(
            &connection,
            FIRST,
            "Wanted",
            "2026-08-25 12:00:00+00:00",
            r#"["file:///w/one"]"#,
            "",
        );
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        let found = provider
            .find(FIRST)
            .expect("never an error")
            .expect("the conversation is there");
        assert_eq!(found.title, "Wanted");
        assert_eq!(found.cwd, PathBuf::from("/w/one"));
        assert_eq!(provider.find(SECOND).expect("never an error"), None);
    }

    #[test]
    fn a_missing_store_lists_nothing_and_says_why() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let provider = AntigravityProvider::new(dir.path().join("absent"));
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().expect("never an error").is_empty());
        assert_eq!(provider.find(FIRST).expect("never an error"), None);
    }

    #[test]
    fn a_store_of_another_shape_is_unavailable() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        Connection::open(dir.path().join(DB_NAME))
            .expect("the fixture opens")
            .execute_batch("create table conversation_summaries (conversation_id text);")
            .expect("the fixture schema is made");
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().expect("never an error").is_empty());
    }

    #[test]
    fn a_conversation_resumes_by_id_offers_no_fork_and_deletes_from_its_store() {
        let provider = AntigravityProvider::new(PathBuf::from("/nowhere"));
        let session = summary(FIRST);
        let resume = provider
            .resume_command(&session, Fork::Continue)
            .expect("agy resumes a conversation by id");
        assert_eq!(resume.program, "agy");
        assert_eq!(
            resume.args,
            vec!["--conversation".to_string(), FIRST.into()]
        );
        assert_eq!(resume.cwd, PathBuf::from("/w/project"));
        assert_eq!(provider.resume_command(&session, Fork::New), None);
        assert_eq!(provider.new_session_command(FIRST, Path::new("/w")), None);
        assert_eq!(provider.deletion(&session), Deletion::Store);
        assert!(provider.offers_delete());
    }

    /// The tables `agy` 1.5.6 keeps beside the summaries, keyed by the same id.
    fn add_search_tables(connection: &Connection) {
        connection
            .execute_batch(
                "pragma journal_mode = wal;
                 create virtual table conversations_fts using fts5(
                    conversation_id unindexed, chunk_index unindexed, title, user_body
                 );
                 create table conversation_parents (
                    conversation_id text primary key, parent_id text not null
                 ) without rowid;",
            )
            .expect("the fixture's search tables are made");
    }

    /// One conversation's rows in every table, and its files in every folder
    /// the store keeps per conversation.
    fn add_conversation(root: &Path, connection: &Connection, id: &str) {
        insert(
            connection,
            id,
            "A title",
            "2026-08-25 12:00:00+00:00",
            "[]",
            "",
        );
        connection
            .execute(
                "insert into conversations_fts (conversation_id, chunk_index, title, user_body)
                 values (?1, 0, 'a title', 'a body')",
                [id],
            )
            .expect("the fixture's search row is inserted");
        connection
            .execute(
                "insert into conversation_parents (conversation_id, parent_id) values (?1, '')",
                [id],
            )
            .expect("the fixture's parent row is inserted");
        for (folder, name) in [
            ("conversations", format!("{id}.db")),
            ("conversations", format!("{id}.db-wal")),
            ("annotations", format!("{id}.pbtxt")),
            ("presence", format!("{id}.lock")),
        ] {
            std::fs::create_dir_all(root.join(folder)).expect("the folder is made");
            std::fs::write(root.join(folder).join(name), "x").expect("the file is written");
        }
        let brain = root.join("brain").join(id);
        std::fs::create_dir_all(brain.join(".system_generated")).expect("the brain is made");
        std::fs::write(brain.join("notes.md"), "x").expect("the brain file is written");
    }

    fn rows_for(root: &Path, id: &str) -> Vec<i64> {
        let connection = Connection::open(root.join(DB_NAME)).expect("the fixture opens");
        [
            "conversation_summaries",
            "conversations_fts",
            "conversation_parents",
        ]
        .iter()
        .map(|table| {
            connection
                .query_row(
                    &format!("select count(*) from {table} where conversation_id = ?1"),
                    [id],
                    |row| row.get(0),
                )
                .expect("the fixture is readable")
        })
        .collect()
    }

    fn files_of(root: &Path, id: &str) -> Vec<bool> {
        [
            root.join("conversations").join(format!("{id}.db")),
            root.join("conversations").join(format!("{id}.db-wal")),
            root.join("annotations").join(format!("{id}.pbtxt")),
            root.join("presence").join(format!("{id}.lock")),
            root.join("brain").join(id),
        ]
        .iter()
        .map(|path| path.symlink_metadata().is_ok())
        .collect()
    }

    fn fixture_with(ids: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        add_search_tables(&connection);
        for id in ids {
            add_conversation(dir.path(), &connection, id);
        }
        dir
    }

    #[test]
    fn deleting_a_conversation_takes_its_rows_and_files_and_nothing_else() {
        let dir = fixture_with(&[FIRST, SECOND]);
        let provider = AntigravityProvider::new(dir.path().to_path_buf());

        provider
            .remove_from_store(FIRST)
            .expect("the conversation is removed");

        assert_eq!(rows_for(dir.path(), FIRST), vec![0, 0, 0]);
        assert_eq!(files_of(dir.path(), FIRST), vec![false; 5]);
        assert_eq!(rows_for(dir.path(), SECOND), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), SECOND), vec![true; 5]);
        assert_eq!(provider.find(FIRST).expect("never an error"), None);
        assert!(provider.find(SECOND).expect("never an error").is_some());

        provider
            .remove_from_store(FIRST)
            .expect("deleting what is already gone is not an error");
    }

    /// A subagent conversation of `parent`, linked both ways `agy` links one.
    fn add_subagent(root: &Path, id: &str, parent: &str) {
        let connection = Connection::open(root.join(DB_NAME)).expect("the fixture opens");
        add_conversation(root, &connection, id);
        connection
            .execute(
                "update conversation_summaries set parent_conversation_id = ?2
                 where conversation_id = ?1",
                [id, parent],
            )
            .expect("the summary names its parent");
        connection
            .execute(
                "update conversation_parents set parent_id = ?2 where conversation_id = ?1",
                [id, parent],
            )
            .expect("the parent row names its parent");
    }

    const GRANDCHILD: &str = "cccccccc-dddd-4eee-8fff-000000000000";

    /// The subagents a conversation ran are invisible on their own, so they go
    /// with it -- one level down, and nothing else.
    #[test]
    fn deleting_a_conversation_takes_its_subagents_one_level_down() {
        let dir = fixture_with(&[FIRST, SECOND]);
        add_subagent(dir.path(), CHILD, FIRST);
        add_subagent(dir.path(), GRANDCHILD, CHILD);
        let provider = AntigravityProvider::new(dir.path().to_path_buf());

        provider
            .remove_from_store(FIRST)
            .expect("the conversation is removed");

        assert_eq!(rows_for(dir.path(), FIRST), vec![0, 0, 0]);
        assert_eq!(rows_for(dir.path(), CHILD), vec![0, 0, 0]);
        assert_eq!(files_of(dir.path(), CHILD), vec![false; 5]);
        assert_eq!(rows_for(dir.path(), GRANDCHILD), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), GRANDCHILD), vec![true; 5]);
        assert_eq!(rows_for(dir.path(), SECOND), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), SECOND), vec![true; 5]);
    }

    /// A subagent row whose id is not a UUID names no file to take; it is
    /// left where it is rather than joined onto a path.
    #[test]
    fn a_subagent_whose_id_is_not_a_uuid_is_left_alone() {
        let dir = fixture_with(&[FIRST]);
        let connection = Connection::open(dir.path().join(DB_NAME)).expect("the fixture opens");
        insert(
            &connection,
            "../escape",
            "Odd",
            "2026-08-25 13:00:00+00:00",
            "[]",
            FIRST,
        );
        drop(connection);

        AntigravityProvider::new(dir.path().to_path_buf())
            .remove_from_store(FIRST)
            .expect("the conversation is removed");

        assert_eq!(rows_for(dir.path(), "../escape")[0], 1);
        assert_eq!(rows_for(dir.path(), FIRST), vec![0, 0, 0]);
    }

    /// `agy` holds an exclusive lock on `presence/<id>.lock` while a
    /// conversation is open in it. Held, the delete changes nothing.
    #[test]
    fn a_conversation_open_in_agy_is_refused_and_nothing_changes() {
        let dir = fixture_with(&[FIRST]);
        let held = std::fs::File::open(dir.path().join("presence").join(format!("{FIRST}.lock")))
            .expect("the lock opens");
        held.try_lock().expect("the test holds the lock");

        let error = AntigravityProvider::new(dir.path().to_path_buf())
            .remove_from_store(FIRST)
            .expect_err("an open conversation is refused");

        assert!(
            format!("{error:#}").contains("open in agy"),
            "the reason is said plainly: {error:#}"
        );
        assert_eq!(rows_for(dir.path(), FIRST), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), FIRST), vec![true; 5]);
    }

    /// A subagent still running in `agy` holds its own lock, and refuses the
    /// whole delete: half a conversation is not taken.
    #[test]
    fn a_subagent_open_in_agy_refuses_the_whole_delete() {
        let dir = fixture_with(&[FIRST]);
        add_subagent(dir.path(), CHILD, FIRST);
        let held = std::fs::File::open(dir.path().join("presence").join(format!("{CHILD}.lock")))
            .expect("the lock opens");
        held.try_lock().expect("the test holds the lock");

        assert!(
            AntigravityProvider::new(dir.path().to_path_buf())
                .remove_from_store(FIRST)
                .is_err()
        );
        assert_eq!(rows_for(dir.path(), FIRST), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), FIRST), vec![true; 5]);
        assert_eq!(files_of(dir.path(), CHILD), vec![true; 5]);
    }

    /// A lock file the delete created to hold the conversation is not left
    /// behind when the delete is then refused.
    #[test]
    fn a_refused_delete_leaves_no_lock_it_created() {
        let dir = fixture_with(&[FIRST]);
        let lock = dir.path().join("presence").join(format!("{FIRST}.lock"));
        std::fs::remove_file(&lock).expect("the fixture lock is cleared");
        let writer = Connection::open(dir.path().join(DB_NAME)).expect("the fixture opens");
        writer
            .execute_batch("begin immediate;")
            .expect("another writer holds the store");

        assert!(
            AntigravityProvider::new(dir.path().to_path_buf())
                .remove_conversation(FIRST, Duration::from_millis(50))
                .is_err()
        );

        writer
            .execute_batch("rollback;")
            .expect("the other writer lets go");
        assert!(lock.symlink_metadata().is_err());
    }

    /// A presence entry that is a link is not a lock `agy` took, and is not
    /// opened through.
    #[cfg(unix)]
    #[test]
    fn a_presence_entry_that_is_a_link_refuses_the_delete() {
        let dir = fixture_with(&[FIRST]);
        let outside = tempfile::tempdir().expect("a directory outside the store");
        let target = outside.path().join("target");
        std::fs::write(&target, "x").expect("the outside file is written");
        let lock = dir.path().join("presence").join(format!("{FIRST}.lock"));
        std::fs::remove_file(&lock).expect("the fixture lock is cleared");
        std::os::unix::fs::symlink(&target, &lock).expect("the lock link is made");

        assert!(
            AntigravityProvider::new(dir.path().to_path_buf())
                .remove_from_store(FIRST)
                .is_err()
        );
        assert_eq!(rows_for(dir.path(), FIRST), vec![1, 1, 1]);
        assert!(target.is_file());
    }

    /// A conversation `agy` opened over several folders belongs to none of
    /// them alone.
    #[test]
    fn a_conversation_over_several_folders_says_so() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        insert(
            &connection,
            FIRST,
            "One folder",
            "2026-08-25 12:00:00+00:00",
            r#"["file:///w/one"]"#,
            "",
        );
        insert(
            &connection,
            SECOND,
            "Two folders",
            "2026-08-25 12:00:00+00:00",
            r#"["file:///w/one", "file:///w/two"]"#,
            "",
        );
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        assert!(!provider.spans_several_folders(&summary(FIRST)));
        assert!(provider.spans_several_folders(&summary(SECOND)));
        assert!(
            provider.spans_several_folders(&summary(CHILD)),
            "a conversation that cannot be read is not taken on a guess"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_store_is_never_followed() {
        let dir = fixture_with(&[FIRST]);
        let outside = tempfile::tempdir().expect("a directory outside the store");
        let kept = outside.path().join("kept.md");
        std::fs::write(&kept, "x").expect("the outside file is written");
        let outside_annotation = outside.path().join(format!("{FIRST}.pbtxt"));
        std::fs::write(&outside_annotation, "x").expect("the outside annotation is written");

        let brain = dir.path().join("brain").join(FIRST);
        std::fs::remove_dir_all(&brain).expect("the fixture brain is cleared");
        std::os::unix::fs::symlink(outside.path(), &brain).expect("the brain link is made");
        let annotations = dir.path().join("annotations");
        std::fs::remove_dir_all(&annotations).expect("the fixture annotations are cleared");
        std::os::unix::fs::symlink(outside.path(), &annotations)
            .expect("the annotations link is made");

        AntigravityProvider::new(dir.path().to_path_buf())
            .remove_from_store(FIRST)
            .expect("the conversation is removed");

        assert!(kept.is_file(), "a linked folder's contents stay");
        assert!(
            outside_annotation.is_file(),
            "a folder linked out of the store is not reached through"
        );
        assert!(
            brain.symlink_metadata().is_err(),
            "the link itself, named by the id inside the store, goes"
        );
        assert_eq!(rows_for(dir.path(), FIRST), vec![0, 0, 0]);
    }

    /// Rows go first, so a file that cannot be removed is an unlisted leftover
    /// the error names, and the rest of the files still go.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_removed_is_named_and_the_rest_still_go() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = fixture_with(&[FIRST]);
        let presence = dir.path().join("presence");
        std::fs::set_permissions(&presence, std::fs::Permissions::from_mode(0o555))
            .expect("the folder is made read-only");

        let error = AntigravityProvider::new(dir.path().to_path_buf())
            .remove_from_store(FIRST)
            .expect_err("a file that stayed is reported");

        std::fs::set_permissions(&presence, std::fs::Permissions::from_mode(0o755))
            .expect("the folder is made writable again");
        assert!(
            format!("{error:#}").contains(&format!("{FIRST}.lock")),
            "the file that stayed is named: {error:#}"
        );
        assert_eq!(rows_for(dir.path(), FIRST), vec![0, 0, 0]);
        assert_eq!(
            files_of(dir.path(), FIRST),
            vec![false, false, false, true, false]
        );
    }

    #[test]
    fn a_busy_store_refuses_and_changes_nothing() {
        let dir = fixture_with(&[FIRST]);
        let writer = Connection::open(dir.path().join(DB_NAME)).expect("the fixture opens");
        writer
            .execute_batch("begin immediate;")
            .expect("another writer holds the store");

        let error = AntigravityProvider::new(dir.path().to_path_buf())
            .remove_conversation(FIRST, Duration::from_millis(50))
            .expect_err("a busy store is refused");

        assert!(
            format!("{error:#}").contains("in use"),
            "the reason is said plainly: {error:#}"
        );
        writer
            .execute_batch("rollback;")
            .expect("the other writer lets go");
        assert_eq!(rows_for(dir.path(), FIRST), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), FIRST), vec![true; 5]);
    }

    #[test]
    fn an_id_that_is_not_a_conversation_id_is_refused() {
        let dir = fixture_with(&[FIRST]);
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        for id in [
            "",
            "..",
            "../11111111-2222-4333-8444-555555555555",
            "--help-me-please-0000000000000000000",
            "11111111-2222-4333-8444-55555555555/",
            "%",
        ] {
            assert!(provider.remove_from_store(id).is_err(), "{id:?}");
        }
        assert_eq!(rows_for(dir.path(), FIRST), vec![1, 1, 1]);
        assert_eq!(files_of(dir.path(), FIRST), vec![true; 5]);
    }

    #[test]
    fn a_store_of_another_shape_is_not_written() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        Connection::open(dir.path().join(DB_NAME))
            .expect("the fixture opens")
            .execute_batch(
                "create table conversation_summaries (conversation_id text);
                 insert into conversation_summaries values ('11111111-2222-4333-8444-555555555555');",
            )
            .expect("the fixture is made");
        std::fs::create_dir_all(dir.path().join("presence")).expect("the folder is made");
        let lock = dir.path().join("presence").join(format!("{FIRST}.lock"));
        std::fs::write(&lock, "").expect("the file is written");

        assert!(
            AntigravityProvider::new(dir.path().to_path_buf())
                .remove_from_store(FIRST)
                .is_err()
        );
        assert!(lock.is_file());
    }

    #[test]
    fn the_store_is_never_written() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let connection = store(dir.path());
        insert(
            &connection,
            FIRST,
            "Kept",
            "2026-08-25 12:00:00+00:00",
            "[]",
            "",
        );
        drop(connection);
        let path = dir.path().join(DB_NAME);
        let before = std::fs::read(&path).expect("the store is there");
        let provider = AntigravityProvider::new(dir.path().to_path_buf());
        provider.availability();
        provider.list().expect("never an error");
        provider.find(FIRST).expect("never an error");
        provider.counts(&summary(FIRST)).expect("never an error");
        assert_eq!(std::fs::read(&path).expect("the store is there"), before);
    }

    #[test]
    fn timestamps_read_the_way_go_writes_them() {
        let at = |text| {
            parse_timestamp(text).map(|time| {
                time.duration_since(UNIX_EPOCH)
                    .expect("after the epoch")
                    .as_millis()
            })
        };
        assert_eq!(at("1970-01-01 00:00:00+00:00"), Some(0));
        assert_eq!(
            at("2026-08-25 12:06:29.0409+00:00"),
            Some(1_787_659_589_040)
        );
        assert_eq!(at("2026-08-25T12:06:29Z"), Some(1_787_659_589_000));
        assert_eq!(
            at("2026-08-25 14:06:29+02:00"),
            Some(1_787_659_589_000),
            "an offset is taken off"
        );
        assert_eq!(at("2024-02-29 00:00:00+00:00"), Some(1_709_164_800_000));
        for bad in [
            "",
            "yesterday",
            "2026-13-01 00:00:00+00:00",
            "2026-08-25 12:06",
            "2026-08-25 12:06:29.+00:00",
            "2026-08-25 12:06:29+0000",
            "1969-12-31 23:59:59+00:00",
        ] {
            assert_eq!(at(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_workspace_uri_becomes_a_path_only_when_it_is_a_file_uri() {
        assert_eq!(
            first_workspace(r#"["file:///w/a%20b", "file:///w/c"]"#),
            Some(PathBuf::from("/w/a b"))
        );
        assert_eq!(first_workspace(r#"["https://example.com/x"]"#), None);
        assert_eq!(first_workspace(r#"["file:///w/%zz"]"#), None);
        assert_eq!(first_workspace(r#"["file:///w/%00"]"#), None);
        assert_eq!(first_workspace("[]"), None);
        assert_eq!(first_workspace(""), None);
        assert_eq!(first_workspace("not json"), None);
    }
}
