use crate::{
    AgentCommand, AgentKind, Availability, Deletion, Fork, SessionCounts, SessionProvider,
    SessionSummary, SubagentSummary, TranscriptHit, TranscriptSearch, Utterance, Voice,
    summary::{is_missing_column, millis_to_time, subagent_active_since_millis},
    transcript_excerpt::{Excerpt, Limits, read_tail},
};
use anyhow::{Context as _, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// Codex's threads live in a sqlite database whose **filename carries the schema
/// version** — `state_5.sqlite` today, `state_6.sqlite` after the next migration.
/// Hardcoding the name would fail silently on a Codex update, so the highest
/// numbered file wins.
const DB_PREFIX: &str = "state_";
const DB_SUFFIX: &str = ".sqlite";

/// Deliberately without `archived = 0`, which [`LIST_QUERY`] carries.
///
/// The panel hides archived threads because they are not what someone is
/// browsing for. `find` answers a different question — does this id still name a
/// session the CLI could resume — and archiving does not take that away. Filtering
/// here would report a tab's own session as gone the moment it was archived.
const FIND_QUERY: &str = "select id, title, preview, first_user_message, cwd, git_branch, model, \
     coalesce(recency_at_ms, updated_at_ms, updated_at * 1000) as at_ms, rollout_path \
     from threads where id = ?1 limit 1";

/// The open spawn edges of one thread whose child wrote recently, with what
/// the child's own row says about it.
const SUBAGENTS_QUERY: &str = "select e.child_thread_id, t.agent_nickname, t.agent_role, \
     t.title, coalesce(t.created_at_ms, t.created_at * 1000) \
     from thread_spawn_edges e left join threads t on t.id = e.child_thread_id \
     where e.parent_thread_id = ?1 and e.status = 'open' \
     and coalesce(t.updated_at_ms, t.updated_at * 1000) >= ?2 \
     order by coalesce(t.created_at_ms, t.created_at * 1000) desc, e.child_thread_id";

/// Every child of one thread, open or closed, newest first.
const ALL_SUBAGENTS_QUERY: &str = "select e.child_thread_id, t.agent_nickname, t.agent_role, \
     t.title, coalesce(t.created_at_ms, t.created_at * 1000) \
     from thread_spawn_edges e left join threads t on t.id = e.child_thread_id \
     where e.parent_thread_id = ?1 \
     and coalesce(t.updated_at_ms, t.updated_at * 1000, 0) >= ?2 \
     order by coalesce(t.created_at_ms, t.created_at * 1000) desc, e.child_thread_id limit 200";

const THREAD_WRITTEN_QUERY: &str = "select coalesce(updated_at_ms, updated_at * 1000), \
     rollout_path from threads where id = ?1";

/// Whether any thread below one, over open spawn edges, wrote at or after a
/// time. A child with no row of its own cannot be called done.
const CHILD_AT_WORK_QUERY: &str = "with recursive below(id) as ( \
     select child_thread_id from thread_spawn_edges \
     where parent_thread_id = ?1 and status = 'open' \
     union select e.child_thread_id from thread_spawn_edges e \
     join below on e.parent_thread_id = below.id where e.status = 'open') \
     select exists(select 1 from below left join threads t on t.id = below.id \
     where coalesce(t.updated_at_ms, t.updated_at * 1000, ?2) >= ?2)";

const LIST_QUERY: &str = "select id, title, preview, first_user_message, cwd, git_branch, model, \
     coalesce(recency_at_ms, updated_at_ms, updated_at * 1000) as at_ms, rollout_path \
     from threads where archived = 0 order by at_ms desc";

/// Read-only access to `~/.codex/state_*.sqlite`.
///
/// This database belongs to another program that may be running. Every open is
/// `SQLITE_OPEN_READ_ONLY`, which makes "we do not write here" a guarantee from
/// sqlite rather than a promise from this module.
pub struct CodexProvider {
    codex_dir: PathBuf,
}

impl CodexProvider {
    pub fn new(codex_dir: PathBuf) -> Self {
        Self { codex_dir }
    }

    pub fn default_root() -> PathBuf {
        util::paths::home_dir().join(".codex")
    }

    /// The state database with the highest schema number.
    ///
    /// Compared numerically, not as strings: `state_10` is newer than `state_9`,
    /// which a lexical sort gets backwards.
    fn database_path(&self) -> Option<PathBuf> {
        let mut best: Option<(u32, PathBuf)> = None;
        for entry in std::fs::read_dir(&self.codex_dir).ok()?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(version) = name
                .strip_prefix(DB_PREFIX)
                .and_then(|rest| rest.strip_suffix(DB_SUFFIX))
                .and_then(|digits| digits.parse::<u32>().ok())
            else {
                continue;
            };
            if best.as_ref().is_none_or(|(found, _)| version > *found) {
                best = Some((version, entry.path()));
            }
        }
        best.map(|(_, path)| path)
    }

    /// Whether `path` really resolves inside the Codex directory.
    ///
    /// Both sides are canonicalised first, because `Path::starts_with` is a
    /// component comparison that never touches the filesystem: it says yes to
    /// `~/.codex/../../etc/passwd`, and yes to a symlink under `~/.codex` pointing
    /// anywhere at all. This guard exists to keep a doctored database row from
    /// becoming a delete somewhere else, and a lexical check does not do that.
    ///
    /// A path that cannot be canonicalised — it is gone, or a dangling symlink —
    /// answers `false`: there is nothing there to trash anyway.
    fn contains(&self, path: &Path) -> bool {
        let Ok(root) = std::fs::canonicalize(&self.codex_dir) else {
            return false;
        };
        let Ok(path) = std::fs::canonicalize(path) else {
            return false;
        };
        path.starts_with(root)
    }

    fn paths_to_trash(&self, session: &SessionSummary) -> Vec<PathBuf> {
        // Only the rollout transcript, and only while it really sits inside the
        // Codex directory: `rollout_path` comes out of a database this editor does
        // not own, and a doctored row must not turn into a delete somewhere else.
        // The thread row itself stays — writing to Codex's database is not ours.
        session
            .log_path
            .iter()
            .filter(|path| self.contains(path))
            .cloned()
            .collect()
    }

    /// A store that is not there means the CLI was never run here: that is no
    /// reason for a warning on every sweep. A store that is there and still
    /// cannot be read is.
    fn report_unreadable(&self, error: &anyhow::Error) {
        if self.database_path().is_some() {
            log::warn!("Codex thread store unreadable: {error}");
        } else {
            log::debug!("Codex thread store unreadable: {error}");
        }
    }

    /// Runs `read` against the thread store.
    ///
    /// Scoped as a closure rather than handing back a connection so the snapshot
    /// copy — which contains the user's own conversation titles — is deleted the
    /// moment the read is done, not left in the temp directory.
    fn with_connection<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let path = self
            .database_path()
            .context("no state_*.sqlite in the Codex directory")?;
        match Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(connection) => read(&connection),
            // A read-only open of a database with a hot WAL fails when the WAL
            // needs recovery, because recovery wants to write. A snapshot copy is
            // the only way through without touching Codex's own files.
            Err(error) => {
                log::warn!(
                    "reading {} read-only failed ({error}); using a snapshot copy",
                    path.display()
                );
                let snapshot = tempfile::tempdir()?;
                let copy = copy_database(&path, snapshot.path())?;
                let connection = Connection::open(&copy)?;
                let result = read(&connection);
                drop(connection);
                drop(snapshot);
                result
            }
        }
    }

    fn children_of(
        &self,
        session: &SessionSummary,
        query: &str,
        since: i64,
    ) -> Result<Vec<SubagentSummary>> {
        if self.database_path().is_none() {
            return Ok(Vec::new());
        }
        self.with_connection(|connection| {
            let has_edges: bool = connection.query_row(
                "select exists(select 1 from sqlite_master \
                 where type = 'table' and name = 'thread_spawn_edges')",
                [],
                |row| row.get(0),
            )?;
            if !has_edges {
                return Ok(Vec::new());
            }
            let mut statement = match connection.prepare(query) {
                Ok(statement) => statement,
                Err(error) if is_missing_column(&error) => return Ok(Vec::new()),
                Err(error) => return Err(error.into()),
            };
            let rows =
                statement.query_map(rusqlite::params![session.id.as_ref(), since], |row| {
                    let id: String = row.get(0)?;
                    let nickname: Option<String> = row.get(1)?;
                    let role: Option<String> = row.get(2)?;
                    let title: Option<String> = row.get(3)?;
                    let created_at_ms: Option<i64> = row.get(4)?;
                    Ok((id, nickname, role, title, created_at_ms))
                })?;
            let mut subagents = Vec::new();
            for row in rows {
                let (id, nickname, role, title, created_at_ms) = row?;
                let filled = |value: Option<String>| value.filter(|text| !text.trim().is_empty());
                let nickname = filled(nickname);
                let (kind, description) = match (filled(role), filled(title)) {
                    (Some(role), Some(title)) => (role, title),
                    (Some(role), None) => (role, nickname.unwrap_or_default()),
                    (None, Some(title)) => (nickname.unwrap_or_else(|| "agent".into()), title),
                    (None, None) => ("agent".into(), nickname.unwrap_or_default()),
                };
                let spawned_at = created_at_ms.map_or(UNIX_EPOCH, millis_to_time);
                subagents.push(SubagentSummary {
                    tool_use_id: Arc::from(id.as_str()),
                    id: Arc::from(id),
                    kind: Arc::from(kind),
                    description: Arc::from(description),
                    background: true,
                    spawned_at,
                });
            }
            Ok(subagents)
        })
    }
}

impl SessionProvider for CodexProvider {
    fn agent(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn availability(&self) -> Availability {
        let Some(path) = self.database_path() else {
            return Availability::Unavailable(format!(
                "no {DB_PREFIX}*{DB_SUFFIX} in {}",
                self.codex_dir.display()
            ));
        };
        // Prepare the real query: it names every column the list needs, so a
        // schema that lost one is caught here rather than row by row later.
        match self.with_connection(|connection| {
            connection.prepare(LIST_QUERY)?;
            Ok(())
        }) {
            Ok(()) => Availability::Ready,
            Err(error) => Availability::Unavailable(format!(
                "{} is not readable as a thread store: {error}",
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
        // An unreadable or absent store is a state, not a failure: whoever has
        // never run Codex should still see their Claude sessions.
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                self.report_unreadable(&error);
                return Ok(Vec::new());
            }
        };
        Ok(rows
            .into_iter()
            .filter(Row::rollout_is_on_disk)
            .map(Row::into_summary)
            .collect())
    }

    /// One indexed row, not the whole table — `id` is the primary key.
    fn find(&self, id: &str) -> Result<Option<SessionSummary>> {
        let id = id.to_string();
        let row = self.with_connection(move |connection| {
            let mut statement = connection.prepare(FIND_QUERY)?;
            let mut rows = statement.query_map([&id], Row::from_sqlite)?;
            Ok(rows.next().transpose()?)
        });
        // Same rule as `list`: a store that cannot be read is a state, not a
        // failure. Whoever has never run Codex asked a question with the answer
        // "no", not a question that should error.
        match row {
            Ok(row) => Ok(row.map(Row::into_summary)),
            Err(error) => {
                self.report_unreadable(&error);
                Ok(None)
            }
        }
    }

    fn new_session_command(&self, _id: &str, _cwd: &Path) -> Option<AgentCommand> {
        // `codex resume` takes an id that already exists; there is no flag to
        // start a session *under* an id of our choosing. Returning `None` is what
        // keeps the caller from assigning an id Codex will never write down —
        // the same reason `resume_command` refuses `Fork::New`.
        None
    }

    fn counts(&self, session: &SessionSummary) -> Result<SessionCounts> {
        let Some(path) = session.log_path.as_ref() else {
            return Ok(SessionCounts::default());
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return Ok(SessionCounts::default());
        };
        Ok(SessionCounts {
            messages: Some(count_rollout_messages(&text)),
            // The rollout does not say how many agents the thread spawned over
            // its life; `subagents` lists only the ones still open.
            subagents: 0,
        })
    }

    /// The agents this thread spawned that are still at work, newest first.
    ///
    /// Codex writes one `thread_spawn_edges` row per spawned agent, but leaves
    /// it open after the agent is done -- on a real store every edge was still
    /// open days later. So an open edge counts only while its child keeps
    /// writing, within [`SUBAGENT_QUIET_LIMIT`](crate::summary::SUBAGENT_QUIET_LIMIT). Each is reported as background,
    /// running until a later list leaves it out. The child's own thread row
    /// names it: a role when one was asked for, else the nickname Codex gave it.
    fn search_transcript(
        &self,
        session: &SessionSummary,
        search: &TranscriptSearch,
    ) -> Result<Option<TranscriptHit>> {
        search.search_file(session.log_path.as_deref(), rollout_spoken_texts)
    }

    fn recent(&self, session: &SessionSummary) -> Result<Vec<Utterance>> {
        let Some(path) = session.log_path.as_deref() else {
            return Ok(Vec::new());
        };
        read_tail(path, Limits::PREVIEW, excerpt_rollout_line)
    }

    fn subagent_transcript(
        &self,
        _session: &SessionSummary,
        subagent: &str,
    ) -> Result<Option<Vec<Utterance>>> {
        // A child is a thread of its own, with a rollout of its own.
        let Some(child) = self.find(subagent)? else {
            return Ok(Some(Vec::new()));
        };
        // The path comes out of a database this editor does not own.
        let Some(path) = child.log_path.filter(|path| self.contains(path)) else {
            return Ok(Some(Vec::new()));
        };
        read_tail(&path, Limits::SUBAGENT, excerpt_rollout_line).map(Some)
    }

    fn subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        self.children_of(session, SUBAGENTS_QUERY, subagent_active_since_millis())
    }

    fn work_is_settled(
        &self,
        id: &str,
        first_turn: SystemTime,
        latest_turn: SystemTime,
    ) -> Result<bool> {
        if self.database_path().is_none() {
            return Ok(false);
        }
        self.with_connection(|connection| {
            let thread = connection
                .query_row(THREAD_WRITTEN_QUERY, [id], |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                })
                .optional()?;
            let Some((updated, rollout)) = thread else {
                return Ok(false);
            };
            let rollout_written = rollout.and_then(|path| {
                std::fs::metadata(path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
            });
            let written = updated.map(millis_to_time).max(rollout_written);
            if written.is_none_or(|written| written < latest_turn) {
                return Ok(false);
            }
            let has_edges: bool = connection.query_row(
                "select exists(select 1 from sqlite_master \
                 where type = 'table' and name = 'thread_spawn_edges')",
                [],
                |row| row.get(0),
            )?;
            if !has_edges {
                return Ok(true);
            }
            let since = first_turn.duration_since(UNIX_EPOCH).map_or(0, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            });
            let child_at_work: bool =
                connection.query_row(CHILD_AT_WORK_QUERY, rusqlite::params![id, since], |row| {
                    row.get(0)
                })?;
            Ok(!child_at_work)
        })
    }

    fn all_subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        self.children_of(session, ALL_SUBAGENTS_QUERY, 0)
    }

    fn resume_command(&self, session: &SessionSummary, fork: Fork) -> Option<AgentCommand> {
        // `codex resume <id>` continues a thread. There is no fork — the CLI has
        // no flag for it — so the caller disables that control rather than
        // building a command that would not do what its label says.
        if fork == Fork::New {
            return None;
        }
        Some(AgentCommand {
            program: "codex".to_string(),
            args: vec!["resume".to_string(), session.id.to_string()],
            cwd: session.cwd.clone(),
        })
    }

    fn deletion(&self, session: &SessionSummary) -> Deletion {
        let paths = self.paths_to_trash(session);
        if paths.is_empty() {
            return Deletion::Nothing;
        }
        Deletion::Trash(paths)
    }
}

struct Row {
    id: String,
    title: Option<String>,
    preview: Option<String>,
    first_user_message: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    model: Option<String>,
    at_ms: Option<i64>,
    rollout: Option<String>,
}

impl Row {
    /// Whether the transcript the row names is still there.
    ///
    /// Deleting a session trashes its rollout and leaves the row: the database
    /// is Codex's and is opened read-only. A row whose rollout is gone is a
    /// session Codex can no longer resume, so the list drops it; without this a
    /// deleted session came back on the next scan. A row naming no rollout at
    /// all is left to the list, as before.
    fn rollout_is_on_disk(&self) -> bool {
        match self.rollout.as_deref() {
            Some(path) if !path.is_empty() => Path::new(path).exists(),
            _ => true,
        }
    }

    /// The one place column order is written down.
    ///
    /// `LIST_QUERY` and `FIND_QUERY` select the same columns in the same order,
    /// and a mapping written out once per query would misparse silently the day
    /// one of them gained a column — every field would still have a type that
    /// fits, just the wrong value in it.
    fn from_sqlite(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            title: row.get(1)?,
            preview: row.get(2)?,
            first_user_message: row.get(3)?,
            cwd: row.get(4)?,
            branch: row.get(5)?,
            model: row.get(6)?,
            at_ms: row.get(7)?,
            rollout: row.get(8)?,
        })
    }

    fn into_summary(self) -> SessionSummary {
        let preview =
            non_empty(self.preview).or_else(|| non_empty(self.first_user_message.clone()));
        let title = non_empty(self.title)
            .or_else(|| non_empty(self.first_user_message))
            .unwrap_or_else(|| self.id.clone());
        let log_path = self.rollout.map(PathBuf::from);
        let log_bytes = log_path
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        SessionSummary {
            id: Arc::from(self.id.as_str()),
            agent: AgentKind::Codex,
            title,
            preview: preview.unwrap_or_default(),
            // Codex stores no speaker for its preview, and the row would rather
            // show the text unlabelled than label it wrongly.
            preview_speaker: None,
            cwd: self.cwd.map(PathBuf::from).unwrap_or_default(),
            branch: self.branch.filter(|branch| !branch.is_empty()),
            model: self.model.filter(|model| !model.is_empty()),
            updated_at: self.at_ms.map(millis_to_time).unwrap_or(UNIX_EPOCH),
            log_path,
            log_bytes,
        }
    }
}

/// A rollout line is one JSON object. The conversation is the `response_item`
/// lines whose role is the user or the assistant — `developer` lines are the
/// harness's own prompts, not something anyone said.
fn count_rollout_messages(text: &str) -> usize {
    text.lines()
        .filter(|line| line.contains(r#""type":"response_item""#))
        .filter(|line| line.contains(r#""role":"user""#) || line.contains(r#""role":"assistant""#))
        .count()
}

/// Context Codex sends under the user's role on every turn. Searching it would
/// make every session match the words of the working directory or AGENTS.md.
const HARNESS_PROMPT_PREFIXES: &[&str] = &[
    "<environment_context>",
    "<user_instructions>",
    "<skill>",
    "# AGENTS.md instructions",
];

/// What the person and the agent said on one rollout line, for a search. The
/// `response_item` messages are the conversation; `event_msg` lines repeat
/// them, and `compacted` lines replay them after a compaction.
fn rollout_spoken_texts(line: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return Vec::new();
    };
    if value.get("type").and_then(|kind| kind.as_str()) != Some("response_item") {
        return Vec::new();
    }
    let Some(payload) = value.get("payload") else {
        return Vec::new();
    };
    if payload.get("type").and_then(|kind| kind.as_str()) != Some("message") {
        return Vec::new();
    }
    let role = payload.get("role").and_then(|role| role.as_str());
    if !matches!(role, Some("user" | "assistant")) {
        return Vec::new();
    }
    let Some(content) = payload
        .get("content")
        .and_then(|content| content.as_array())
    else {
        return Vec::new();
    };
    content
        .iter()
        .filter(|item| {
            matches!(
                item.get("type").and_then(|kind| kind.as_str()),
                Some("input_text" | "output_text")
            )
        })
        .filter_map(|item| item.get("text").and_then(|text| text.as_str()))
        .filter(|text| {
            role == Some("assistant")
                || !HARNESS_PROMPT_PREFIXES
                    .iter()
                    .any(|prefix| text.trim_start().starts_with(prefix))
        })
        .map(str::to_owned)
        .collect()
}

/// One rollout line into an excerpt: the messages, and the calls made between
/// them.
fn excerpt_rollout_line(line: &str, excerpt: &mut Excerpt) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    if value.get("type").and_then(|kind| kind.as_str()) != Some("response_item") {
        return;
    }
    let Some(payload) = value.get("payload") else {
        return;
    };
    let name = payload.get("name").and_then(|name| name.as_str());
    match payload.get("type").and_then(|kind| kind.as_str()) {
        Some("message") => {
            let voice = match payload.get("role").and_then(|role| role.as_str()) {
                Some("user") => Voice::User,
                Some("assistant") => Voice::Agent,
                _ => return,
            };
            for text in rollout_spoken_texts(line) {
                excerpt.say(voice, &text);
            }
        }
        Some("function_call") => {
            if let Some(name) = name {
                excerpt.did(name, payload.get("arguments"));
            }
        }
        Some("custom_tool_call") => {
            if let Some(name) = name {
                excerpt.did(name, payload.get("input"));
            }
        }
        Some("local_shell_call") => excerpt.did("shell", payload.get("action")),
        _ => {}
    }
}

fn copy_database(path: &Path, into: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .context("state database has no file name")?;
    let copy = into.join(name);
    std::fs::copy(path, &copy)?;
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        if sidecar.exists() {
            let mut target = copy.as_os_str().to_os_string();
            target.push(suffix);
            std::fs::copy(&sidecar, PathBuf::from(target))?;
        }
    }
    Ok(copy)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn the_newest_schema_wins_numerically_not_lexically() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["state_2.sqlite", "state_10.sqlite", "state_9.sqlite"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert_eq!(
            provider.database_path().unwrap().file_name().unwrap(),
            "state_10.sqlite",
            "a lexical sort would have picked state_9"
        );
    }

    #[test]
    fn a_missing_store_is_a_state_and_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().unwrap().is_empty());
    }

    #[test]
    fn a_store_without_the_threads_table_is_unavailable_rather_than_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state_1.sqlite");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute("create table something_else (id text)", [])
            .unwrap();
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().unwrap().is_empty());
    }

    /// The schema is the one observed in `~/.codex/state_5.sqlite`, trimmed to the
    /// columns the list reads.
    fn thread_store(dir: &Path) -> Connection {
        let connection = Connection::open(dir.join("state_5.sqlite")).unwrap();
        connection
            .execute_batch(
                "create table threads (
                    id text primary key, rollout_path text not null, created_at integer not null,
                    updated_at integer not null, source text not null, model_provider text not null,
                    cwd text not null, title text not null, sandbox_policy text not null,
                    approval_mode text not null, tokens_used integer not null default 0,
                    has_user_event integer not null default 0, archived integer not null default 0,
                    git_branch text, first_user_message text not null default '',
                    model text, preview text not null default '',
                    recency_at_ms integer, updated_at_ms integer);",
            )
            .unwrap();
        connection
    }

    fn spawn_store(dir: &Path) -> Connection {
        let connection = thread_store(dir);
        connection
            .execute_batch(
                "alter table threads add column agent_nickname text;
                 alter table threads add column agent_role text;
                 alter table threads add column created_at_ms integer;
                 create table thread_spawn_edges (
                    parent_thread_id text not null,
                    child_thread_id text not null primary key,
                    status text not null);",
            )
            .unwrap();
        connection
    }

    fn insert_child(
        connection: &Connection,
        id: &str,
        nickname: &str,
        role: Option<&str>,
        title: &str,
        created_at_ms: i64,
    ) {
        insert_child_updated(
            connection,
            id,
            nickname,
            role,
            title,
            created_at_ms,
            now_ms(),
        );
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    fn insert_child_updated(
        connection: &Connection,
        id: &str,
        nickname: &str,
        role: Option<&str>,
        title: &str,
        created_at_ms: i64,
        updated_at_ms: i64,
    ) {
        connection
            .execute(
                "insert into threads (id, rollout_path, created_at, updated_at, source, \
                 model_provider, cwd, title, sandbox_policy, approval_mode, agent_nickname, \
                 agent_role, created_at_ms, updated_at_ms) values (?1, '', 1, 2, 'subagent', \
                 'openai', '/w', ?2, 'ro', 'auto', ?3, ?4, ?5, ?6)",
                rusqlite::params![id, title, nickname, role, created_at_ms, updated_at_ms],
            )
            .unwrap();
    }

    fn parent(id: &str) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Codex,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from("/w"),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    /// Codex records each spawned agent as an edge from the parent thread; only
    /// an open edge is an agent still at work, and the newest comes first.
    #[test]
    fn the_open_spawn_edges_of_a_thread_are_its_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let connection = spawn_store(dir.path());
        insert_child(&connection, "c-old", "Faraday", Some("explorer"), "", 1_000);
        insert_child(
            &connection,
            "c-new",
            "Hubble",
            None,
            "Check the parser",
            2_000,
        );
        insert_child(&connection, "c-done", "Curie", None, "", 3_000);
        connection
            .execute_batch(
                "insert into thread_spawn_edges values ('p', 'c-old', 'open');
                 insert into thread_spawn_edges values ('p', 'c-new', 'open');
                 insert into thread_spawn_edges values ('p', 'c-done', 'closed');
                 insert into thread_spawn_edges values ('other', 'c-x', 'open');",
            )
            .unwrap();
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        let subagents = provider.subagents(&parent("p")).unwrap();
        let ids: Vec<&str> = subagents.iter().map(|agent| agent.id.as_ref()).collect();
        assert_eq!(ids, ["c-new", "c-old"], "open edges only, newest first");

        let newest = &subagents[0];
        assert_eq!(
            newest.kind.as_ref(),
            "Hubble",
            "no role: the nickname leads"
        );
        assert_eq!(newest.description.as_ref(), "Check the parser");
        assert!(newest.background, "only its closed edge says it ended");
        assert_eq!(
            newest.spawned_at,
            SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(2_000)
        );
        let oldest = &subagents[1];
        assert_eq!(oldest.kind.as_ref(), "explorer");
        assert_eq!(oldest.description.as_ref(), "Faraday");
    }

    /// Codex leaves an edge open after its agent is done -- measured on a real
    /// store, every edge was still open days later -- so a child that has not
    /// written for a while is finished, whatever its edge says.
    #[test]
    fn an_open_edge_to_a_child_gone_quiet_is_not_a_running_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let connection = spawn_store(dir.path());
        insert_child(&connection, "c-live", "Hubble", None, "", 2_000);
        insert_child_updated(
            &connection,
            "c-stale",
            "Curie",
            None,
            "",
            1_000,
            now_ms() - 8 * 24 * 3_600 * 1_000,
        );
        connection
            .execute_batch(
                "insert into thread_spawn_edges values ('p', 'c-live', 'open');
                 insert into thread_spawn_edges values ('p', 'c-stale', 'open');",
            )
            .unwrap();
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        let ids: Vec<String> = provider
            .subagents(&parent("p"))
            .unwrap()
            .iter()
            .map(|agent| agent.id.to_string())
            .collect();
        assert_eq!(ids, ["c-live"]);
    }

    /// A store from before spawn edges, or none at all, has no subagents to
    /// list -- and that is not an error the history should show.
    #[test]
    fn a_store_without_spawn_edges_lists_no_subagents() {
        let dir = tempfile::tempdir().unwrap();
        drop(thread_store(dir.path()));
        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(provider.subagents(&parent("p")).unwrap().is_empty());

        let empty = tempfile::tempdir().unwrap();
        let provider = CodexProvider::new(empty.path().to_path_buf());
        assert!(provider.subagents(&parent("p")).unwrap().is_empty());
    }

    #[test]
    fn a_thread_the_user_typed_in_lists_even_with_has_user_event_zero() {
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        std::fs::write(&rollout, "").unwrap();
        let connection = thread_store(dir.path());
        connection
            .execute(
                "insert into threads (id, rollout_path, created_at, updated_at, source, \
                 model_provider, cwd, title, sandbox_policy, approval_mode, has_user_event, \
                 git_branch, first_user_message, model, preview, recency_at_ms) \
                 values ('t1', ?1, 1, 2, 'cli', 'openai', '/w/one', \
                 'xin chào bạn', 'ro', 'auto', 0, 'main', 'xin chào bạn', 'gpt-5.6-terra', \
                 'xin chào bạn', 1787416263443)",
                [rollout.to_string_lossy()],
            )
            .unwrap();
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(provider.availability().is_ready());
        let sessions = provider.list().unwrap();
        assert_eq!(
            sessions.len(),
            1,
            "has_user_event = 0 must not hide a thread"
        );
        let session = &sessions[0];
        assert_eq!(session.title, "xin chào bạn");
        assert_eq!(session.cwd, PathBuf::from("/w/one"));
        assert_eq!(session.branch.as_deref(), Some("main"));
        assert_eq!(session.model.as_deref(), Some("gpt-5.6-terra"));
        assert_eq!(session.agent, AgentKind::Codex);
    }

    /// The reported defect: deleting a Codex session moved its rollout to the
    /// trash, but the thread row stays in Codex's database -- which this editor
    /// only reads -- so the next scan listed the deleted session again.
    #[test]
    fn a_thread_whose_rollout_is_gone_is_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("rollout-kept.jsonl");
        std::fs::write(&kept, "").unwrap();
        let trashed = dir.path().join("rollout-trashed.jsonl");
        let connection = thread_store(dir.path());
        for (id, rollout) in [("kept", &kept), ("trashed", &trashed)] {
            connection
                .execute(
                    "insert into threads (id, rollout_path, created_at, updated_at, source, \
                     model_provider, cwd, title, sandbox_policy, approval_mode, \
                     first_user_message, preview, recency_at_ms) \
                     values (?1, ?2, 1, 2, 'cli', 'openai', '/w/one', ?1, 'ro', 'auto', \
                     ?1, ?1, 1)",
                    rusqlite::params![id, rollout.to_string_lossy()],
                )
                .unwrap();
        }
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        let listed: Vec<String> = provider
            .list()
            .unwrap()
            .iter()
            .map(|session| session.id.to_string())
            .collect();
        assert_eq!(listed, vec!["kept".to_string()]);
        assert!(
            provider.find("trashed").unwrap().is_some(),
            "find still answers for the row, so a tab is never told its own \
             session vanished between Codex writing the row and the rollout"
        );
    }

    #[test]
    fn find_returns_the_thread_the_store_holds() {
        let dir = tempfile::tempdir().unwrap();
        let connection = thread_store(dir.path());
        connection
            .execute(
                "insert into threads (id, rollout_path, created_at, updated_at, source, \
                 model_provider, cwd, title, sandbox_policy, approval_mode, git_branch, \
                 first_user_message, model, preview, recency_at_ms) \
                 values ('wanted', '/nowhere/rollout.jsonl', 1, 2, 'cli', 'openai', '/w/two', \
                 'the one', 'ro', 'auto', 'main', 'the one', 'gpt-5', 'the one', 1787416263443)",
                [],
            )
            .unwrap();
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        let found = provider.find("wanted").unwrap().expect("held");
        assert_eq!(&*found.id, "wanted");
        assert_eq!(found.cwd, PathBuf::from("/w/two"));
        assert!(provider.find("absent").unwrap().is_none());
    }

    /// The panel hides archived threads; a tab asking after its own session must
    /// still be told it exists, or archiving a thread would report it as gone.
    #[test]
    fn find_sees_an_archived_thread_that_the_list_hides() {
        let dir = tempfile::tempdir().unwrap();
        let connection = thread_store(dir.path());
        connection
            .execute(
                "insert into threads (id, rollout_path, created_at, updated_at, source, \
                 model_provider, cwd, title, sandbox_policy, approval_mode, archived, \
                 git_branch, first_user_message, model, preview, recency_at_ms) \
                 values ('filed', '/nowhere/rollout.jsonl', 1, 2, 'cli', 'openai', '/w/one', \
                 'filed away', 'ro', 'auto', 1, 'main', 'filed away', 'gpt-5', 'filed away', 1)",
                [],
            )
            .unwrap();
        drop(connection);

        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(
            provider.list().unwrap().is_empty(),
            "the list is the surface that hides archived threads"
        );
        assert!(
            provider.find("filed").unwrap().is_some(),
            "existence is a different question from listability"
        );
    }

    #[test]
    fn find_is_none_when_the_store_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(
            provider.find("anything").unwrap().is_none(),
            "no database is Ok(None), matching how list treats it"
        );
    }

    #[test]
    fn codex_cannot_be_told_which_id_to_use() {
        let dir = tempfile::tempdir().unwrap();
        let provider = CodexProvider::new(dir.path().to_path_buf());
        assert!(
            provider
                .new_session_command("some-id", Path::new("/w/one"))
                .is_none(),
            "no flag exists, so declining is the only honest answer"
        );
    }

    #[test]
    fn codex_offers_a_resume_but_never_a_fork() {
        let dir = tempfile::tempdir().unwrap();
        let provider = CodexProvider::new(dir.path().to_path_buf());
        let session = SessionSummary {
            id: "t1".into(),
            agent: AgentKind::Codex,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from("/w/one"),
            branch: None,
            model: None,
            updated_at: UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        };
        let resume = provider
            .resume_command(&session, Fork::Continue)
            .expect("continue is supported");
        assert_eq!(resume.program, "codex");
        assert_eq!(resume.args, vec!["resume".to_string(), "t1".to_string()]);
        assert_eq!(resume.cwd, PathBuf::from("/w/one"));
        assert!(
            provider.resume_command(&session, Fork::New).is_none(),
            "there is no --fork-session for codex, and inventing one would lie"
        );
    }

    #[test]
    fn only_conversation_lines_of_a_rollout_are_counted() {
        let rollout = concat!(
            r#"{"type":"session_meta","payload":{}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"developer"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{}}"#,
            "\n",
        );
        assert_eq!(count_rollout_messages(rollout), 2);
    }

    /// Against the real `~/.codex`. Ignored for the same reason as the Claude
    /// one: CI has no home directory worth reading. This is the test that proves
    /// the schema was read rather than guessed.
    #[test]
    #[ignore = "reads ~/.codex and only holds on the author's machine"]
    fn reads_the_real_store() {
        let provider = CodexProvider::new(CodexProvider::default_root());
        assert!(
            provider.availability().is_ready(),
            "expected a readable thread store, got {:?}",
            provider.availability()
        );
        let sessions = provider.list().unwrap();
        eprintln!("{} codex threads", sessions.len());
        assert!(
            !sessions.is_empty(),
            "the author has run codex at least once"
        );
        let session = &sessions[0];
        assert_eq!(session.agent, AgentKind::Codex);
        assert!(!session.title.is_empty());
        assert!(session.cwd.is_absolute(), "cwd came from the row");
        if let Some(log) = &session.log_path {
            let counts = provider.counts(session).unwrap();
            eprintln!("{} -> {counts:?}", log.display());
            assert!(counts.messages.is_some());
        }
    }

    /// The database is a file this editor does not own. Every arm here is a way a
    /// doctored `rollout_path` could aim the delete somewhere else — and the
    /// lexical `starts_with` this used to do answered "inside" to two of them.
    #[test]
    fn a_rollout_outside_the_codex_directory_is_never_trashed() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        std::fs::create_dir_all(codex.join("sessions")).unwrap();
        let provider = CodexProvider::new(codex.clone());
        let mut session = SessionSummary {
            id: "t1".into(),
            agent: AgentKind::Codex,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::new(),
            branch: None,
            model: None,
            updated_at: UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        };

        // A real rollout in its proper place: the one case that may be trashed.
        let inside = codex.join("sessions").join("rollout.jsonl");
        std::fs::write(&inside, "{}").unwrap();
        session.log_path = Some(inside.clone());
        // The path as recorded, not the canonicalised one: canonicalising is how
        // the guard decides, but what gets trashed is the path the confirmation
        // dialog showed the user.
        assert_eq!(provider.paths_to_trash(&session), vec![inside]);

        // Somewhere else entirely.
        let outside = dir.path().join("elsewhere.jsonl");
        std::fs::write(&outside, "{}").unwrap();
        // Moved, not cloned. The only later reader is the `#[cfg(unix)]` block
        // below, which builds the path again for itself -- keeping a clone here
        // for its sake made this a redundant clone on Windows, where that block
        // does not exist, and `clippy_windows` was the one job that said so.
        session.log_path = Some(outside);
        assert!(
            provider.paths_to_trash(&session).is_empty(),
            "a path from the database must not become a delete outside the store"
        );

        // Climbing out with `..` while still starting with the store's own
        // components — this is what a component-wise `starts_with` waves through.
        let climbing = codex
            .join("sessions")
            .join("..")
            .join("..")
            .join("elsewhere.jsonl");
        session.log_path = Some(climbing);
        assert!(
            provider.paths_to_trash(&session).is_empty(),
            "`..` must not smuggle a path out of the store"
        );

        // A symlink inside the store pointing out of it.
        #[cfg(unix)]
        {
            let link = codex.join("sessions").join("link.jsonl");
            let target = dir.path().join("elsewhere.jsonl");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            session.log_path = Some(link);
            assert!(
                provider.paths_to_trash(&session).is_empty(),
                "a symlink out of the store must not be followed into a delete"
            );
        }

        // Nothing there at all: nothing to trash, and nothing to guess about.
        session.log_path = Some(codex.join("sessions").join("gone.jsonl"));
        assert!(provider.paths_to_trash(&session).is_empty());
    }
}

/// `deletion()` is new in phase 04's refactor; kept in its own module so the
/// port of `paths_to_trash` above stays provably untouched -- `git diff` on
/// `mod tests` is the check, and it must show nothing.
#[cfg(test)]
mod deletion_wrapping {
    use super::*;
    use std::time::SystemTime;

    fn bare_session(id: &str, log_path: Option<PathBuf>) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Codex,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::new(),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path,
            log_bytes: 0,
        }
    }

    #[test]
    fn a_session_with_no_rollout_path_is_nothing() {
        let provider = CodexProvider::new(PathBuf::from("/does/not/exist"));
        let session = bare_session("none", None);
        assert_eq!(provider.deletion(&session), Deletion::Nothing);
    }

    #[test]
    fn a_rollout_path_inside_the_store_is_a_nonempty_trash() {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("rollout.jsonl");
        std::fs::write(&log, "").unwrap();
        let provider = CodexProvider::new(root.path().to_path_buf());
        let session = bare_session("s", Some(log.clone()));
        assert_eq!(provider.deletion(&session), Deletion::Trash(vec![log]));
    }
}

#[cfg(test)]
mod transcript_search_tests {
    use super::*;
    use crate::TranscriptSearch;

    const ROLLOUT: &[&str] = &[
        r#"{"type":"session_meta","payload":{"id":"t","cwd":"/w/sessionmetaword"}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>\n  <cwd>/w/harnessword</cwd>\n</environment_context>"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"developerword"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"please fix the login bug"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"toolword\"}"}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"The Login bug is fixed"}]}}"#,
    ];

    fn found(query: &str) -> Option<String> {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rollout.jsonl");
        std::fs::write(&path, ROLLOUT.join("\n")).unwrap();
        let provider = CodexProvider::new(root.path().to_path_buf());
        let session = SessionSummary::with_transcript(AgentKind::Codex, "t", Some(path));
        provider
            .search_transcript(&session, &TranscriptSearch::new(query).unwrap())
            .unwrap()
            .map(|hit| hit.snippet)
    }

    #[test]
    fn what_the_person_and_the_agent_said_is_found() {
        assert_eq!(
            found("login bug").as_deref(),
            Some("please fix the login bug")
        );
        assert_eq!(found("is fixed").as_deref(), Some("The Login bug is fixed"));
    }

    #[test]
    fn harness_prompts_and_tools_are_not_searched() {
        assert_eq!(found("harnessword"), None);
        assert_eq!(found("developerword"), None);
        assert_eq!(found("toolword"), None);
        assert_eq!(found("sessionmetaword"), None);
    }
}
