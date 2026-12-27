use crate::{
    AgentCommand, AgentKind, Availability, Deletion, Fork, SessionCounts, SessionProvider,
    SessionSummary, Speaker, SubagentSummary, TranscriptHit, TranscriptSearch, Utterance, Voice,
    summary::{is_missing_column, millis_to_time, subagent_active_since_millis},
    transcript_excerpt::{Excerpt, Limits},
};
use anyhow::{Context as _, Result};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU8, Ordering},
    },
};

/// opencode keeps every session, message and part in one sqlite database at a
/// fixed name -- unlike Codex's `state_<schema>.sqlite`, there is no version
/// number to pick the newest of.
const DB_NAME: &str = "opencode.db";

/// `time_archived is not null` rows are sessions the user put away; `parent_id
/// is not null` rows are subagent invocations, not conversations a person had
/// -- both are load-bearing (Key Insight 3). Ordered newest-updated first, the
/// order the panel groups on.
const LIST_QUERY: &str = "select id, title, directory, model, time_updated \
     from session where time_archived is null and parent_id is null \
     order by time_updated desc";

/// Deliberately without either of `LIST_QUERY`'s filters, matching the same
/// call in `codex.rs`: `find` answers "does this id still name a session the
/// CLI could resume", and neither archiving nor being a subagent takes that
/// away. A tab may legitimately be sitting on either kind of row.
const FIND_QUERY: &str =
    "select id, title, directory, model, time_updated from session where id = ?1 limit 1";

/// One message and the one part of it that holds the preview text, joined so
/// the speaker (`message.data.role`) and the text (`part.data.text`) can never
/// come from two different rows -- see the module comment on
/// [`parse_preview`] for why that matters. `like` is a prefix narrowing, not
/// the parse: the candidate is handed to `serde_json` afterwards, and a shape
/// that does not hold yields no preview rather than a wrong one.
const PREVIEW_QUERY: &str = "select m.data, p.data from message m \
     join part p on p.message_id = m.id \
     where m.session_id = ?1 and p.data like '{\"type\":\"text\"%' \
     order by m.time_created desc, m.id desc, p.id asc limit 1";

/// A v2 store's children that went busy after they last went idle and have
/// written since [`SUBAGENT_QUIET_LIMIT`](crate::summary::SUBAGENT_QUIET_LIMIT) ago: a CLI that crashed mid-task
/// leaves its child busy for good.
const V2_SUBAGENTS_QUERY: &str = "select id, agent, title, time_created from session_v2 \
     where parent_id = ?1 and time_archived is null and time_busy is not null \
     and (time_idle is null or time_busy > time_idle) and time_updated >= ?2 \
     order by time_created desc, id";

/// Every child of a session, working or done, newest first.
const ALL_SUBAGENTS_QUERY: &str = "select id, null, title, null from session \
     where parent_id = ?1 order by rowid desc limit 200";
const ALL_V2_SUBAGENTS_QUERY: &str = "select id, agent, title, time_created from session_v2 \
     where parent_id = ?1 order by time_created desc, id limit 200";

const SETTLED_QUERY: &str = "select coalesce( \
     time_updated >= ?2 and time_idle >= time_busy, 0) from session_v2 where id = ?1";
const CHILD_BUSY_QUERY: &str = "with recursive below(id) as ( \
     select id from session_v2 where parent_id = ?1 \
     union select s.id from session_v2 s join below on s.parent_id = below.id) \
     select exists(select 1 from session_v2 s join below on s.id = below.id \
     where s.time_busy is not null and (s.time_idle is null or s.time_busy > s.time_idle))";

const MESSAGE_COUNT_QUERY: &str = "select count(*) from message where session_id = ?1";

/// The text of every text part of a session, oldest first, for a search. The
/// same `like` narrowing as [`PREVIEW_QUERY`]; tool parts carry their output
/// and are left out.
const TEXT_QUERY: &str = "select case when json_valid(p.data) then p.data ->> '$.text' end \
     from part p where p.session_id = ?1 and p.data like '{\"type\":\"text\"%' \
     order by p.time_created, p.id";
/// [`SessionQueries::spoken`] for a v1 store.
const SPOKEN_QUERY: &str = "select
       case when json_valid(m.data) then m.data ->> '$.role' end, p.data
     from message m join part p on p.message_id = m.id
     where m.session_id = ?1 and length(p.data) <= 2097152
     order by m.time_created desc, m.id desc, p.id desc limit ?2";

const SUBAGENT_COUNT_QUERY: &str = "select count(*) from session where parent_id = ?1";

struct SessionQueries {
    list: &'static str,
    find: &'static str,
    preview: &'static str,
    message_count: &'static str,
    subagent_count: &'static str,
    text: &'static str,
    /// Who spoke and one part of what was said or done, newest first.
    spoken: &'static str,
}

impl SessionQueries {
    const LEGACY: Self = Self {
        list: LIST_QUERY,
        find: FIND_QUERY,
        preview: PREVIEW_QUERY,
        message_count: MESSAGE_COUNT_QUERY,
        subagent_count: SUBAGENT_COUNT_QUERY,
        text: TEXT_QUERY,
        spoken: SPOKEN_QUERY,
    };

    const MIGRATING_LEGACY: Self = Self {
        list: "select id, title, directory, model, time_updated from session
               where time_archived is null and parent_id is null
                 and not exists (select 1 from session_v2 where session_v2.id = session.id)
               order by time_updated desc",
        ..Self::LEGACY
    };

    const V2: Self = Self {
        list: "select id, coalesce(title, ''), directory, model, time_updated
                       from session_v2 where time_archived is null and parent_id is null
                       order by time_updated desc",
        find: "select id, coalesce(title, ''), directory, model, time_updated
                       from session_v2 where id = ?1 limit 1",
        preview: "select json_object('role', type), json_object('text', text)
                  from (
                    select m.type, m.seq, case when not json_valid(m.data) then null
                      when m.type = 'user' then m.data ->> '$.text'
                      else coalesce(
                        (select case when json_valid(p.data) then p.data ->> '$.text' end
                         from session_part p
                         where p.message_id = m.id and p.type = 'text'
                           and json_valid(p.data) order by p.ordinal limit 1),
                        (select case when content.type = 'object'
                           then content.value ->> '$.text' end
                         from json_each(m.data, '$.content') content
                         where case when content.type = 'object'
                           then content.value ->> '$.type' end = 'text'
                         order by content.key limit 1)
                      ) end as text
                    from session_message m
                    where m.session_id = ?1 and m.type in ('user', 'assistant')
                  ) where length(trim(text)) > 0 order by seq desc limit 1",
        message_count: "select count(*) from session_message
                                where session_id = ?1 and type in ('user', 'assistant')",
        subagent_count: "select count(*) from session_v2 where parent_id = ?1",
        // The three places the preview query reads text from, every row of
        // each: a user message's own text, an assistant's text parts, and the
        // text blocks of an assistant message that inlines its content.
        text: "select text from (
                 select m.seq, 0 as ordinal,
                   case when json_valid(m.data) then m.data ->> '$.text' end as text
                 from session_message m where m.session_id = ?1 and m.type = 'user'
                 union all
                 select m.seq, p.ordinal,
                   case when json_valid(p.data) then p.data ->> '$.text' end
                 from session_message m join session_part p on p.message_id = m.id
                 where m.session_id = ?1 and m.type = 'assistant' and p.type = 'text'
                 union all
                 select m.seq, content.key,
                   case when content.type = 'object' then content.value ->> '$.text' end
                 from session_message m, json_each(
                   case when json_valid(m.data) then m.data else '{}' end, '$.content'
                 ) content
                 where m.session_id = ?1 and m.type = 'assistant'
                   and case when content.type = 'object'
                     then content.value ->> '$.type' end = 'text'
               ) where text is not null order by seq, ordinal",
        // A user message holds its text itself; an assistant's is in its
        // parts or inline in `content`.
        spoken: "select role, data from (
                   select 'user' as role, m.seq, 0 as ordinal, m.data
                   from session_message m where m.session_id = ?1 and m.type = 'user'
                   union all
                   select 'assistant', m.seq, p.ordinal, p.data
                   from session_message m join session_part p on p.message_id = m.id
                   where m.session_id = ?1 and m.type = 'assistant'
                   union all
                   select 'assistant', m.seq, content.key, content.value
                   from session_message m, json_each(
                     case when json_valid(m.data) then m.data else '{}' end, '$.content'
                   ) content
                   where m.session_id = ?1 and m.type = 'assistant' and content.type = 'object'
                 ) where length(data) <= 2097152 order by seq desc, ordinal desc limit ?2",
    };
}

fn legacy_import_pending(connection: &Connection) -> rusqlite::Result<bool> {
    let has_migration_tables = connection.query_row(
        "select count(*) = 3 from sqlite_schema where type = 'table'
         and name in ('session', 'session_v2', 'kv')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_migration_tables {
        return Ok(false);
    }
    connection.query_row(
        "select not exists (select 1 from kv where key = 'migration.v1-v2'
                             and case when json_valid(value)
                                 then value ->> '$.phase' end = 'completed')",
        [],
        |row| row.get(0),
    )
}

/// One part of a message into an excerpt.
fn excerpt_part(role: Option<&str>, data: Option<&str>, excerpt: &mut Excerpt) {
    let voice = match role {
        Some("user") => Voice::User,
        Some("assistant") => Voice::Agent,
        _ => return,
    };
    let Some(data) = data.and_then(|data| serde_json::from_str::<serde_json::Value>(data).ok())
    else {
        return;
    };
    let field = |name: &str| data.get(name).and_then(|value| value.as_str());
    match field("type") {
        Some("tool") => {
            if let Some(name) = field("tool").or_else(|| field("name")) {
                let input = data
                    .get("state")
                    .and_then(|state| state.get("input"))
                    .or_else(|| data.get("input"));
                excerpt.did(name, input);
            }
        }
        // A v2 user message has no type of its own.
        Some("text") | None => {
            if let Some(text) = field("text") {
                excerpt.say(voice, text);
            }
        }
        Some(_) => {}
    }
}

fn has_v2_store(connection: &Connection) -> rusqlite::Result<bool> {
    // V2 migrates the existing rows but leaves the old tables behind.
    connection.query_row(
        "select exists(select 1 from sqlite_schema where type = 'table' and name = 'session_v2')",
        [],
        |row| row.get(0),
    )
}

/// Read-only access to `~/.local/share/opencode/opencode.db`.
///
/// This database belongs to a program that may be running and writing to it
/// right now. Every open is `SQLITE_OPEN_READ_ONLY`, which makes "we do not
/// write here" a guarantee from sqlite rather than a promise from this
/// module -- opencode is the one store this editor cannot delete from
/// directly, and that is the whole reason [`Deletion::Command`] exists.
pub struct OpenCodeProvider {
    opencode_dir: PathBuf,
    /// The store's shape as of the last read, so `resume_command` -- built for
    /// every history row on render -- never opens the store itself.
    store_shape: AtomicU8,
    /// Whether this is the store of an account Zode keeps, and not the one of
    /// the CLI's own sign-in.
    is_of_account: bool,
}

const SHAPE_UNKNOWN: u8 = 0;
const SHAPE_LEGACY: u8 = 1;
const SHAPE_V2: u8 = 2;

/// Why the last listing of a store failed, by its folder, for those that look
/// readable from outside. Not in the provider: whoever lists the sessions and
/// whoever shows them have one each.
static UNLISTED: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Mutex::default);

fn unlisted() -> MutexGuard<'static, HashMap<PathBuf, String>> {
    UNLISTED.lock().unwrap_or_else(PoisonError::into_inner)
}

impl OpenCodeProvider {
    pub fn new(opencode_dir: PathBuf) -> Self {
        Self {
            opencode_dir,
            store_shape: AtomicU8::new(SHAPE_UNKNOWN),
            is_of_account: false,
        }
    }

    /// The store of an account, in the home Zode keeps for it.
    pub(crate) fn of_account(opencode_dir: PathBuf) -> Self {
        Self {
            is_of_account: true,
            ..Self::new(opencode_dir)
        }
    }

    fn queries_for(&self, connection: &Connection) -> rusqlite::Result<SessionQueries> {
        let is_v2 = has_v2_store(connection)?;
        self.store_shape.store(
            if is_v2 { SHAPE_V2 } else { SHAPE_LEGACY },
            Ordering::Relaxed,
        );
        Ok(if is_v2 {
            SessionQueries::V2
        } else {
            SessionQueries::LEGACY
        })
    }

    /// The queries for the tables that hold `id`: while the v1-to-v2 import is
    /// still pending, a session it has not reached is only in the old ones.
    fn queries_for_session(
        &self,
        connection: &Connection,
        id: &str,
    ) -> rusqlite::Result<SessionQueries> {
        let queries = self.queries_for(connection)?;
        if legacy_import_pending(connection)? {
            let in_v2 = connection.query_row(
                "select exists(select 1 from session_v2 where id = ?1)",
                [id],
                |row| row.get::<_, bool>(0),
            )?;
            if !in_v2 {
                return Ok(SessionQueries::LEGACY);
            }
        }
        Ok(queries)
    }

    fn is_v2_store(&self) -> bool {
        match self.store_shape.load(Ordering::Relaxed) {
            SHAPE_V2 => true,
            SHAPE_LEGACY => false,
            _ => match self.with_connection(|connection| Ok(self.queries_for(connection)?)) {
                Ok(_) => self.store_shape.load(Ordering::Relaxed) == SHAPE_V2,
                Err(error) => {
                    self.report_unreadable(&error);
                    self.store_shape.store(SHAPE_LEGACY, Ordering::Relaxed);
                    false
                }
            },
        }
    }

    /// `~/.local/share/opencode`. `XDG_DATA_HOME` is deliberately not
    /// consulted: Claude, Codex and Copilot each hardcode one root of their
    /// own, and honouring one environment variable for the fourth provider
    /// only is inconsistency, not flexibility. If it is ever wanted, this is a
    /// one-line change with a test -- recorded here so the question is not
    /// re-opened from scratch.
    pub fn default_root() -> PathBuf {
        util::paths::home_dir()
            .join(".local")
            .join("share")
            .join("opencode")
    }

    fn database_path(&self) -> PathBuf {
        self.opencode_dir.join(DB_NAME)
    }

    /// The end of the session `id`, which may be a child of another.
    fn excerpt(&self, id: &str, limits: Limits) -> Result<Vec<Utterance>> {
        if !self.database_path().is_file() {
            return Ok(Vec::new());
        }
        // Parts that say nothing take up rows too.
        let rows = limits.utterances.saturating_mul(8);
        let mut parts = self.with_connection(|connection| {
            let transaction = connection.unchecked_transaction()?;
            let queries = self.queries_for_session(&transaction, id)?;
            let mut statement = transaction.prepare(queries.spoken)?;
            let parts = statement
                .query_map(rusqlite::params![id, rows as i64], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(parts)
        })?;
        parts.reverse();
        let mut excerpt = Excerpt::new(limits);
        for (role, data) in parts {
            excerpt_part(role.as_deref(), data.as_deref(), &mut excerpt);
        }
        Ok(excerpt.into_utterances())
    }

    /// A store that is not there means the CLI was never run here: that is no
    /// reason for a warning on every sweep. A store that is there and still
    /// cannot be read is.
    fn report_unreadable(&self, error: &anyhow::Error) {
        if self.database_path().is_file() {
            log::warn!("opencode session store unreadable: {error}");
        } else {
            log::debug!("opencode session store unreadable: {error}");
        }
    }

    /// Runs `read` against the session store.
    ///
    /// No snapshot-copy fallback, unlike Codex's: the live store on the
    /// machine this was verified against is 52 MB after seven sessions, and
    /// `list` runs on every sweep -- worse, `availability` runs on every
    /// render of the filter box (H10), so a fallback that copies the file on
    /// failure would put a 52 MB copy on the keystroke path. A read-only open
    /// failing here degrades straight to `Unavailable`, which is what the
    /// sealed design calls for and what `list`/`find`'s callers already treat
    /// as a legitimate state rather than a crash.
    ///
    /// No `busy_timeout` is set, and that is a decision rather than an omission.
    /// The worry was a hot WAL: a read-only open against a database another
    /// process is actively writing could in principle wait on a lock, and since
    /// this path runs per keystroke a wait would freeze the UI rather than
    /// degrade.
    ///
    /// Measured instead of assumed, against the real store with an `opencode`
    /// process holding it open and appending across several write-then-read
    /// cycles: every read returned in 1-7ms and none blocked. SQLite's default
    /// busy-timeout is already zero, so contention surfaces as an immediate
    /// `SQLITE_BUSY` -- an `Err`, which `Unavailable` handles -- rather than as a
    /// wait. Setting a timeout here would only introduce the stall it was meant
    /// to prevent.
    fn with_connection<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let path = self.database_path();
        let connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("{} is not readable", path.display()))?;
        read(&connection)
    }

    fn children_of(
        &self,
        session: &SessionSummary,
        query: &str,
        active_since: Option<i64>,
    ) -> Result<Vec<SubagentSummary>> {
        let session_id: &str = &session.id;
        self.with_connection(|connection| {
            // An early v2 store has no busy stamps yet: no answer, not an error.
            let mut statement = match connection.prepare(query) {
                Ok(statement) => statement,
                Err(error) if is_missing_column(&error) => return Ok(Vec::new()),
                Err(error) => return Err(error.into()),
            };
            let mut parameters: Vec<&dyn rusqlite::ToSql> = vec![&session_id];
            if let Some(active_since) = &active_since {
                parameters.push(active_since);
            }
            let rows = statement.query_map(parameters.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })?;
            let mut subagents = Vec::new();
            for row in rows {
                let (id, agent, title, created) = row?;
                subagents.push(SubagentSummary {
                    tool_use_id: Arc::from(id.as_str()),
                    id: Arc::from(id),
                    kind: Arc::from(agent.unwrap_or_else(|| "subagent".to_string())),
                    description: Arc::from(title.unwrap_or_default()),
                    background: true,
                    spawned_at: created.map_or(std::time::UNIX_EPOCH, millis_to_time),
                });
            }
            Ok(subagents)
        })
    }
}

impl SessionProvider for OpenCodeProvider {
    fn agent(&self) -> AgentKind {
        AgentKind::OpenCode
    }

    fn availability(&self) -> Availability {
        let path = self.database_path();
        if !path.is_file() {
            return Availability::Unavailable(format!(
                "no {DB_NAME} in {}",
                self.opencode_dir.display()
            ));
        }
        let opened = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY);
        let connection = match opened {
            Ok(connection) => connection,
            Err(error) => {
                return Availability::Unavailable(format!(
                    "{} is not readable: {error}",
                    path.display()
                ));
            }
        };
        // Prepare the real query: it names every column the list needs, so a
        // schema that lost one -- opencode's own `__drizzle_migrations` says
        // the shape moves -- is caught here rather than row by row later.
        match self
            .queries_for(&connection)
            .and_then(|queries| connection.prepare(queries.list))
        {
            Ok(_) => match unlisted().get(&self.opencode_dir) {
                Some(reason) => Availability::Unavailable(format!(
                    "{} could not be read: {reason}",
                    path.display()
                )),
                None => Availability::Ready,
            },
            Err(error) => Availability::Unavailable(format!(
                "{} is not an opencode session store: {error}",
                path.display()
            )),
        }
    }

    fn list(&self) -> Result<Vec<SessionSummary>> {
        let rows = self.with_connection(|connection| {
            let transaction = connection.unchecked_transaction()?;
            let mut summaries = list_sessions(&transaction, self.queries_for(&transaction)?)?;
            if legacy_import_pending(&transaction)? {
                summaries.extend(list_sessions(
                    &transaction,
                    SessionQueries::MIGRATING_LEGACY,
                )?);
                summaries.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
            }
            transaction.commit()?;
            Ok(summaries)
        });
        // An unreadable or absent store is a state, not a failure: whoever has
        // never run opencode should still see their other agents' sessions.
        match rows {
            Ok(rows) => {
                unlisted().remove(&self.opencode_dir);
                Ok(rows)
            }
            Err(error) => {
                self.report_unreadable(&error);
                if self.database_path().is_file() {
                    unlisted().insert(self.opencode_dir.clone(), format!("{error:#}"));
                }
                Ok(Vec::new())
            }
        }
    }

    /// One indexed lookup by primary key, plus the same preview lookup `list`
    /// does for whichever single row this finds -- `find` still has to hand
    /// back a complete `SessionSummary`, and a caller that resumed through
    /// `find` deserves the same preview a sweep would have shown it.
    fn find(&self, id: &str) -> Result<Option<SessionSummary>> {
        let id = id.to_string();
        let found = self.with_connection(|connection| {
            let transaction = connection.unchecked_transaction()?;
            let queries = self.queries_for(&transaction)?;
            let mut found = find_session(&transaction, queries, &id)?;
            if found.is_none() && legacy_import_pending(&transaction)? {
                found = find_session(&transaction, SessionQueries::LEGACY, &id)?;
            }
            transaction.commit()?;
            Ok(found)
        });
        match found {
            Ok(found) => Ok(found),
            Err(error) => {
                self.report_unreadable(&error);
                Ok(None)
            }
        }
    }

    fn new_session_command(&self, _id: &str, _cwd: &Path) -> Option<AgentCommand> {
        // `-s` continues a session that already exists; there is no flag to
        // start a fresh one under an id of our choosing. Same reasoning Codex
        // records for its own `resume`: an id the CLI never agreed to is an
        // id that will not be there to resume.
        None
    }

    fn recent(&self, session: &SessionSummary) -> Result<Vec<Utterance>> {
        self.excerpt(&session.id, Limits::PREVIEW)
    }

    fn subagent_transcript(
        &self,
        _session: &SessionSummary,
        subagent: &str,
    ) -> Result<Option<Vec<Utterance>>> {
        self.excerpt(subagent, Limits::SUBAGENT).map(Some)
    }

    /// The child sessions still at work, newest first.
    ///
    /// Only a v2 store can say: it stamps a session busy and idle as it works,
    /// and one busy since it was last idle is still going. A v1 store records
    /// the children but never that, so it lists none -- a finished subagent
    /// drawn as running for good would be worse than no row.
    fn subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        if !self.database_path().exists() || !self.is_v2_store() {
            return Ok(Vec::new());
        }
        self.children_of(
            session,
            V2_SUBAGENTS_QUERY,
            Some(subagent_active_since_millis()),
        )
    }

    /// Only a v2 store can say, by the busy and idle stamps it keeps.
    fn work_is_settled(
        &self,
        id: &str,
        _first_turn: std::time::SystemTime,
        latest_turn: std::time::SystemTime,
    ) -> Result<bool> {
        if !self.database_path().exists() || !self.is_v2_store() {
            return Ok(false);
        }
        let since = latest_turn
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(i64::MAX, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            });
        self.with_connection(|connection| {
            let written_and_idle =
                connection.query_row(SETTLED_QUERY, rusqlite::params![id, since], |row| {
                    row.get::<_, bool>(0)
                });
            match written_and_idle {
                Ok(true) => {}
                Ok(false) | Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(false),
                Err(error) if is_missing_column(&error) => return Ok(false),
                Err(error) => return Err(error.into()),
            }
            let child_busy: bool =
                connection.query_row(CHILD_BUSY_QUERY, [id], |row| row.get(0))?;
            Ok(!child_busy)
        })
    }

    fn all_subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        if !self.database_path().exists() {
            return Ok(Vec::new());
        }
        let query = if self.is_v2_store() {
            ALL_V2_SUBAGENTS_QUERY
        } else {
            ALL_SUBAGENTS_QUERY
        };
        self.children_of(session, query, None)
    }

    fn counts(&self, session: &SessionSummary) -> Result<SessionCounts> {
        let id = session.id.to_string();
        let counts = self.with_connection(|connection| {
            // One snapshot: the v1-to-v2 import may finish between statements.
            let transaction = connection.unchecked_transaction()?;
            let queries = self.queries_for_session(&transaction, &id)?;
            let messages: i64 =
                transaction.query_row(queries.message_count, [&id], |row| row.get(0))?;
            let subagents: i64 =
                transaction.query_row(queries.subagent_count, [&id], |row| row.get(0))?;
            transaction.commit()?;
            Ok((messages, subagents))
        });
        match counts {
            Ok((messages, subagents)) => Ok(SessionCounts {
                messages: Some(messages.max(0) as usize),
                subagents: subagents.max(0) as usize,
            }),
            Err(error) => {
                // `SessionCounts::default()` is `messages: None`, never
                // `Some(0)` -- the doc comment on that struct forbids using
                // zero as a stand-in for "cannot answer", which would read as
                // an empty conversation rather than an unreadable store.
                self.report_unreadable(&error);
                Ok(SessionCounts::default())
            }
        }
    }

    fn search_transcript(
        &self,
        session: &SessionSummary,
        search: &TranscriptSearch,
    ) -> Result<Option<TranscriptHit>> {
        if !self.database_path().is_file() {
            return Ok(None);
        }
        let id = session.id.to_string();
        self.with_connection(|connection| {
            let transaction = connection.unchecked_transaction()?;
            let queries = self.queries_for_session(&transaction, &id)?;
            let mut statement = transaction.prepare(queries.text)?;
            let texts = statement
                .query_map([&id], |row| row.get::<_, Option<String>>(0))?
                .filter_map(|text| text.map_err(anyhow::Error::from).transpose());
            search.search_texts(texts)
        })
    }

    fn resume_command(&self, session: &SessionSummary, fork: Fork) -> Option<AgentCommand> {
        let mut args = vec!["-s".to_string(), session.id.to_string()];
        if fork == Fork::New {
            // The v2 full-screen CLI no longer accepts --fork. The store's
            // shape stands in for the CLI's version here: v2 creates
            // `session_v2` on its first run, and launches probe the version
            // only once a tab starts, too late for a history row.
            if self.is_v2_store() {
                return None;
            }
            args.push("--fork".to_string());
        }
        Some(AgentCommand {
            program: "opencode".to_string(),
            args,
            cwd: session.cwd.clone(),
        })
    }

    fn deletion(&self, session: &SessionSummary) -> Deletion {
        // No `--` before the id, despite an earlier draft of this design
        // calling for one as a second, belt-and-braces control (H1).
        // Verified against the installed CLI (1.14.20): a `--` placed
        // anywhere before the id does not protect it, it breaks the command.
        // `opencode session delete -- <id>` never reaches "Session not
        // found" -- it prints `session delete`'s own usage and exits 1,
        // because yargs treats everything after `--` as raw, unparsed
        // values and never binds the required `sessionID` positional from
        // them. A `--` placed before `session` is worse: `opencode -- session
        // delete <id>` stops subcommand matching outright and falls through
        // to the default `opencode [project]` action, launching the
        // interactive TUI as a detached child process -- exactly the hang
        // M6's timeout exists to survive, except every delete would take
        // that path, not just a wedged one.
        //
        // The `--` was defence in depth for a leading-dash id being read as
        // a flag. `is_valid_session_id` below is the actual guard, anchored
        // to `ses_` plus alphanumerics only, so nothing it lets through can
        // ever start with `-`. There is nothing left for a `--` to defend
        // against here, and on this CLI it does not defend -- it breaks the
        // command outright.
        let mut args = vec![
            "session".to_string(),
            "delete".to_string(),
            session.id.to_string(),
        ];
        // A v2 CLI hands this to a background server, on one port for all: the
        // user's own may answer, which does not have an account's sessions. The
        // flag goes last; before `session` the CLI does not take it. A v1 CLI,
        // which has no such server, refuses it.
        if self.is_of_account && self.is_v2_store() {
            args.push("--standalone".to_string());
        }
        Deletion::Command(AgentCommand {
            program: "opencode".to_string(),
            args,
            cwd: session.cwd.clone(),
        })
    }
}

/// H1 -- verified against the live store: every session id is `ses_`-prefixed,
/// 7 of 7, zero exceptions. Anchored to that shape rather than to a permissive
/// character class: `[A-Za-z0-9_-]` would admit `id = "--force"`, which is
/// exactly the value opencode's own argument parser would read as an option
/// rather than a positional.
///
/// This is a shape check and defence in depth, not an injection guard. For
/// `deletion` that is because it spawns through a real argv
/// (`util::command::Command::args`) with no shell in between, so there is
/// nowhere for the id to be interpreted except as opencode's own CLI reads it.
///
/// **`resume_command` does not get that guarantee, and the difference matters
/// to anyone loosening the pattern above.** Its output reaches `agent_task` and
/// `SpawnInTerminal`, and for a remote workspace `project::terminals` rebuilds a
/// joined, shell-quoted command line that a shell on the far end then runs. A
/// shell is therefore in the path for a resume, just not for a delete. Today the
/// anchored pattern admits no metacharacter so the distinction is academic —
/// which is exactly why it is written down rather than discovered later.
///
/// It is checked here, once, at the one place a [`SessionSummary`] comes
/// into being (H2): `resume_command` and `deletion` both build a command from
/// `session.id` with no check of their own, and `agent_task` drops a resumed
/// session's args straight into `SpawnInTerminal`, so validating anywhere
/// other than construction would mean re-proving the guarantee at every call
/// site rather than once.
fn is_valid_session_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("ses_") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric())
}

/// One `session` row before it becomes a [`SessionSummary`] or is dropped.
///
/// The one place column order is written down: `LIST_QUERY` and `FIND_QUERY`
/// select the same columns in the same order, and writing the mapping out
/// once per query would misparse silently the day one of them gained a
/// column -- every field would still have a type that fits, just the wrong
/// value in it. Matches the idiom `codex.rs` uses for the same reason.
struct Row {
    id: String,
    title: String,
    directory: String,
    model: Option<String>,
    time_updated: i64,
}

impl Row {
    fn from_sqlite(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            title: row.get(1)?,
            directory: row.get(2)?,
            model: row.get(3)?,
            time_updated: row.get(4)?,
        })
    }

    /// `preview` is whatever [`fetch_preview`] found for this row's id --
    /// `None` when the session has no text part to show, which still lists,
    /// just with an empty preview.
    ///
    /// Returns `None` -- dropping the row from the listing entirely -- when
    /// the id fails [`is_valid_session_id`] (H1/H2). A row that fails the
    /// shape check is unusable for every operation the panel offers: resume,
    /// fork and delete all build a command from `session.id`, so listing it
    /// would only produce a row whose every control fails. The id's contents
    /// are never logged, only the fact that the shape was wrong.
    fn into_summary(self, preview: Option<(Option<Speaker>, String)>) -> Option<SessionSummary> {
        if !is_valid_session_id(&self.id) {
            log::warn!(
                "dropping an opencode session whose id is not shaped like ^ses_[A-Za-z0-9]+$"
            );
            return None;
        }
        let title = non_empty(self.title).unwrap_or_else(|| self.id.clone());
        let (preview_speaker, preview_text) = match preview {
            Some((speaker, text)) => (speaker, text),
            None => (None, String::new()),
        };
        Some(SessionSummary {
            id: Arc::from(self.id.as_str()),
            agent: AgentKind::OpenCode,
            title,
            preview: preview_text,
            preview_speaker,
            cwd: PathBuf::from(self.directory),
            // opencode records no branch of its own.
            branch: None,
            model: self.model.filter(|model| !model.is_empty()),
            updated_at: millis_to_time(self.time_updated),
            // No transcript file -- everything opencode knows about a
            // session lives in the database, not on disk beside it.
            log_path: None,
            log_bytes: 0,
        })
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn list_sessions(
    connection: &Connection,
    queries: SessionQueries,
) -> rusqlite::Result<Vec<SessionSummary>> {
    let mut list = connection.prepare(queries.list)?;
    let mut preview = connection.prepare(queries.preview)?;
    let mut summaries = Vec::new();
    for row in list.query_map([], Row::from_sqlite)? {
        let row = row?;
        let preview = fetch_preview(&mut preview, &row.id)?;
        summaries.extend(row.into_summary(preview));
    }
    Ok(summaries)
}

fn find_session(
    connection: &Connection,
    queries: SessionQueries,
    id: &str,
) -> rusqlite::Result<Option<SessionSummary>> {
    let mut statement = connection.prepare(queries.find)?;
    let mut rows = statement.query_map([id], Row::from_sqlite)?;
    let Some(row) = rows.next().transpose()? else {
        return Ok(None);
    };
    let preview = fetch_preview(&mut connection.prepare(queries.preview)?, id)?;
    Ok(row.into_summary(preview))
}

fn fetch_preview(
    statement: &mut rusqlite::Statement,
    id: &str,
) -> rusqlite::Result<Option<(Option<Speaker>, String)>> {
    let mut rows = statement.query_map([id], |row| {
        let role_source: String = row.get(0)?;
        let text_data: String = row.get(1)?;
        Ok((role_source, text_data))
    })?;
    let Some((role_source, text_data)) = rows.next().transpose()? else {
        return Ok(None);
    };
    Ok(parse_preview(&role_source, &text_data))
}

/// Both queries keep the role and text tied to the same message. Reading
/// them separately could label an older user's words as the agent's when the
/// newest assistant message has no text.
///
/// An unrecognised role yields a preview with no speaker; without usable
/// text there is no preview to show.
fn parse_preview(role_source: &str, text_data: &str) -> Option<(Option<Speaker>, String)> {
    let data: serde_json::Value = serde_json::from_str(text_data).ok()?;
    let text = data.get("text").and_then(serde_json::Value::as_str)?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let message = serde_json::from_str::<serde_json::Value>(role_source).ok();
    let role = message
        .as_ref()
        .and_then(|message| message.get("role"))
        .and_then(serde_json::Value::as_str);
    let speaker = match role {
        Some("user") => Some(Speaker::User),
        Some("assistant") => Some(Speaker::Agent),
        _ => None,
    };
    Some((speaker, text.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    /// The schema is the one read from the live store on the author's
    /// machine (opencode 1.14.20), trimmed to the columns this provider
    /// reads. `__drizzle_migrations` is left out on purpose -- its presence
    /// or absence never matters to any query here, only the shape of
    /// `session`/`message`/`part` does.
    fn session_store(dir: &Path) -> Connection {
        let connection = Connection::open(dir.join(DB_NAME)).unwrap();
        connection
            .execute_batch(
                "create table session (
                    id text primary key, project_id text not null, parent_id text,
                    slug text not null, directory text not null, title text not null,
                    version text not null, share_url text,
                    time_created integer not null, time_updated integer not null,
                    time_compacting integer, time_archived integer,
                    workspace_id text, path text, agent text, model text
                 );
                 create index session_parent_idx on session (parent_id);

                 create table message (
                    id text primary key, session_id text not null,
                    time_created integer not null, time_updated integer not null,
                    data text not null
                 );
                 create index message_session_time_created_id_idx
                    on message (session_id, time_created, id);

                 create table part (
                    id text primary key, message_id text not null, session_id text not null,
                    time_created integer not null, data text not null
                 );
                 create index part_session_idx on part (session_id);
                 create index part_message_id_id_idx on part (message_id, id);",
            )
            .unwrap();
        connection
    }

    fn insert_session(
        connection: &Connection,
        id: &str,
        directory: &str,
        title: &str,
        time_updated: i64,
        parent_id: Option<&str>,
        time_archived: Option<i64>,
    ) {
        connection
            .execute(
                "insert into session
                    (id, project_id, parent_id, slug, directory, title, version,
                     time_created, time_updated, time_archived)
                 values (?1, 'proj', ?2, 'slug', ?3, ?4, '1.14.20', ?5, ?5, ?6)",
                rusqlite::params![id, parent_id, directory, title, time_updated, time_archived],
            )
            .unwrap();
    }

    #[test]
    fn reads_current_sessions_from_a_migrated_store() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(
            &connection,
            "ses_old",
            "/repo",
            "Stale v1 row",
            1,
            None,
            None,
        );
        connection
            .execute_batch(
                r#"create table session_v2 (id text primary key, title text, directory text,
                 model text, time_updated integer, time_archived integer, parent_id text);
             create table session_message (id text primary key, session_id text,
                 type text, seq integer, data text);
             create table session_part (message_id text, ordinal integer, type text, data text);
             insert into session_v2 values
                 ('ses_new', null, '/repo', null, 2, null, null),
                 ('ses_child', 'Child', '/repo', null, 3, null, 'ses_new'),
                 ('ses_hidden', 'Archived', '/repo', null, 4, 4, null);
             insert into session_message values
                 ('message1', 'ses_new', 'user', 1, '{"text":"Question"}'),
                 ('message2', 'ses_new', 'assistant', 2, '{}'),
                 ('message3', 'ses_new', 'idle', 3, '{}');
              insert into session_part values ('message2', 0, 'text', '{"text":"Answer"}');
              create table kv (key text primary key, value text);
              insert into kv values ('migration.v1-v2', '{"phase":"completed"}');"#,
            )
            .unwrap();
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(matches!(provider.availability(), Availability::Ready));
        let listed = provider.list().unwrap();
        assert_eq!(listed.len(), 1);
        let session = &listed[0];
        assert_eq!(session.id.as_ref(), "ses_new");
        assert_eq!(session.title, "ses_new");
        assert_eq!(session.preview, "Answer");
        assert_eq!(session.preview_speaker, Some(Speaker::Agent));
        assert!(provider.resume_command(session, Fork::New).is_none());
        assert_eq!(provider.find("ses_new").unwrap().as_ref(), Some(session));
        assert!(provider.find("ses_hidden").unwrap().is_some());
        assert!(provider.find("ses_old").unwrap().is_none());
        let counts = provider.counts(session).unwrap();
        assert_eq!(counts.messages, Some(2));
        assert_eq!(counts.subagents, 1);

        connection.execute("delete from session_part", []).unwrap();
        connection
            .execute(
                "update session_message set data = ?1 where id = 'message2'",
                [r#"{"content":[{"type":"reasoning","text":"Hidden"},{"type":"text","text":"Migrated answer"}]}"#],
            )
            .unwrap();
        let session = provider.find("ses_new").unwrap().unwrap();
        assert_eq!(session.preview, "Migrated answer");
        assert_eq!(session.preview_speaker, Some(Speaker::Agent));

        connection
            .execute(
                "update session_message set data = '{}' where id = 'message2'",
                [],
            )
            .unwrap();
        let session = provider.find("ses_new").unwrap().unwrap();
        assert_eq!(session.preview, "Question");
        assert_eq!(session.preview_speaker, Some(Speaker::User));

        connection.execute("delete from kv", []).unwrap();
        let sessions = provider.list().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[1].id.as_ref(), "ses_old");
        assert_eq!(
            provider.find("ses_old").unwrap().as_ref(),
            Some(&sessions[1])
        );
    }

    fn insert_message(
        connection: &Connection,
        id: &str,
        session_id: &str,
        time_created: i64,
        role: &str,
    ) {
        let data = format!(r#"{{"role":"{role}"}}"#);
        connection
            .execute(
                "insert into message (id, session_id, time_created, time_updated, data)
                 values (?1, ?2, ?3, ?3, ?4)",
                rusqlite::params![id, session_id, time_created, data],
            )
            .unwrap();
    }

    fn insert_text_part(
        connection: &Connection,
        id: &str,
        message_id: &str,
        session_id: &str,
        time_created: i64,
        text: &str,
    ) {
        let data = serde_json::json!({"type": "text", "text": text}).to_string();
        connection
            .execute(
                "insert into part (id, message_id, session_id, time_created, data)
                 values (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![id, message_id, session_id, time_created, data],
            )
            .unwrap();
    }

    #[test]
    fn a_missing_store_is_a_state_and_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().unwrap().is_empty());
    }

    #[test]
    fn a_file_that_is_not_sqlite_is_unavailable_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DB_NAME), b"not a database").unwrap();
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().unwrap().is_empty());
    }

    #[test]
    fn a_store_whose_session_table_lost_a_column_is_unavailable_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let connection = Connection::open(dir.path().join(DB_NAME)).unwrap();
        connection
            .execute("create table session (id text primary key)", [])
            .unwrap();
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(matches!(
            provider.availability(),
            Availability::Unavailable(_)
        ));
        assert!(provider.list().unwrap().is_empty());
    }

    #[test]
    fn a_well_formed_store_lists_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_older", "/w/one", "first", 100, None, None);
        insert_session(
            &connection,
            "ses_newer",
            "/w/two",
            "second",
            200,
            None,
            None,
        );
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(provider.availability().is_ready());
        let sessions = provider.list().unwrap();
        assert_eq!(
            sessions
                .iter()
                .map(|s| s.id.to_string())
                .collect::<Vec<_>>(),
            vec!["ses_newer", "ses_older"]
        );
        assert_eq!(sessions[0].cwd, PathBuf::from("/w/two"));
        assert_eq!(sessions[0].agent, AgentKind::OpenCode);
        assert_eq!(sessions[0].branch, None);
        assert_eq!(sessions[0].log_path, None);
        assert_eq!(sessions[0].log_bytes, 0);
    }

    #[test]
    fn an_archived_session_does_not_list() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(
            &connection,
            "ses_filed",
            "/w/one",
            "filed away",
            100,
            None,
            Some(50),
        );
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(provider.list().unwrap().is_empty());
    }

    #[test]
    fn a_child_session_does_not_list_and_counts_as_a_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(
            &connection,
            "ses_parent",
            "/w/one",
            "top level",
            100,
            None,
            None,
        );
        insert_session(
            &connection,
            "ses_child",
            "/w/one",
            "a subagent run",
            150,
            Some("ses_parent"),
            None,
        );
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let sessions = provider.list().unwrap();
        assert_eq!(
            sessions.len(),
            1,
            "the child must not appear as its own row"
        );
        assert_eq!(&*sessions[0].id, "ses_parent");

        let counts = provider.counts(&sessions[0]).unwrap();
        assert_eq!(counts.subagents, 1);
    }

    #[test]
    fn updated_at_is_read_as_milliseconds() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(
            &connection,
            "ses_time",
            "/w/one",
            "t",
            1_789_211_281_497,
            None,
            None,
        );
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let sessions = provider.list().unwrap();
        assert_eq!(
            sessions[0].updated_at,
            UNIX_EPOCH + Duration::from_millis(1_789_211_281_497)
        );
    }

    /// The test the naive version fails: the newest *message* is the
    /// assistant's, but the newest *text part* sits on an older user message.
    /// Reading the role and the text from separately-chosen rows would call
    /// this `Speaker::User`; reading both from one joined row calls it
    /// correctly.
    #[test]
    fn preview_speaker_and_text_come_from_the_same_message() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_conv", "/w/one", "t", 300, None, None);
        insert_message(&connection, "msg_user", "ses_conv", 100, "user");
        insert_text_part(
            &connection,
            "part_user",
            "msg_user",
            "ses_conv",
            100,
            "an older user message",
        );
        insert_message(&connection, "msg_assistant", "ses_conv", 200, "assistant");
        insert_text_part(
            &connection,
            "part_assistant",
            "msg_assistant",
            "ses_conv",
            200,
            "the newest reply",
        );
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let sessions = provider.list().unwrap();
        assert_eq!(sessions[0].preview, "the newest reply");
        assert_eq!(
            sessions[0].preview_speaker,
            Some(Speaker::Agent),
            "the newest message is the assistant's; taking speaker and text from \
             different rows would have called this Speaker::User instead"
        );
    }

    #[test]
    fn a_message_with_no_text_part_yields_an_empty_preview_and_still_lists() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_quiet", "/w/one", "t", 100, None, None);
        insert_message(&connection, "msg_1", "ses_quiet", 100, "user");
        // A tool-call part, not a text one -- `PREVIEW_QUERY`'s `like` filter
        // must not match it.
        connection
            .execute(
                "insert into part (id, message_id, session_id, time_created, data)
                 values ('part_1', 'msg_1', 'ses_quiet', 100, '{\"type\":\"tool\"}')",
                [],
            )
            .unwrap();
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let sessions = provider.list().unwrap();
        assert_eq!(sessions.len(), 1, "a quiet session still lists");
        assert_eq!(sessions[0].preview, "");
        assert_eq!(sessions[0].preview_speaker, None);
    }

    #[test]
    fn counts_returns_the_exact_message_count() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_conv", "/w/one", "t", 100, None, None);
        for n in 0..5 {
            insert_message(
                &connection,
                &format!("msg_{n}"),
                "ses_conv",
                100 + n,
                "user",
            );
        }
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let sessions = provider.list().unwrap();
        let counts = provider.counts(&sessions[0]).unwrap();
        assert_eq!(counts.messages, Some(5));
        assert_eq!(counts.subagents, 0);
    }

    #[test]
    fn find_answers_yes_for_a_held_id_and_no_for_an_absent_one() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_here", "/w/two", "t", 100, None, None);
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let found = provider.find("ses_here").unwrap().expect("held");
        assert_eq!(&*found.id, "ses_here");
        assert_eq!(found.cwd, PathBuf::from("/w/two"));
        assert!(provider.find("ses_absent").unwrap().is_none());
    }

    /// `find` deliberately ignores both of `LIST_QUERY`'s filters -- archiving
    /// or being a subagent does not make a tab's own session stop existing.
    #[test]
    fn find_sees_archived_and_child_sessions_that_list_hides() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_filed", "/w/one", "t", 100, None, Some(1));
        insert_session(&connection, "ses_parent", "/w/one", "t", 100, None, None);
        insert_session(
            &connection,
            "ses_child",
            "/w/one",
            "t",
            100,
            Some("ses_parent"),
            None,
        );
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        assert!(provider.find("ses_filed").unwrap().is_some());
        assert!(provider.find("ses_child").unwrap().is_some());
    }

    fn v2_store(dir: &Path) -> Connection {
        let connection = session_store(dir);
        connection
            .execute_batch(
                r#"create table session_v2 (id text primary key, title text, directory text,
                 model text, time_updated integer, time_archived integer, parent_id text);
             create table session_message (id text primary key, session_id text,
                 type text, seq integer, data text);
             create table session_part (message_id text, ordinal integer, type text, data text);
             create table kv (key text primary key, value text);
             insert into session_v2 values ('ses_new', 'New', '/repo', null, 2, null, null);
             insert into session_message values
                 ('message1', 'ses_new', 'user', 1, '{"text":"Question"}'),
                 ('message2', 'ses_new', 'assistant', 2, '{}');"#,
            )
            .unwrap();
        connection
    }

    /// opencode v2 marks a child session busy and idle as it works; a child
    /// busy since it was last idle is a subagent still at work.
    #[test]
    fn busy_child_sessions_of_a_v2_store_are_its_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let connection = v2_store(dir.path());
        connection
            .execute_batch(
                "alter table session_v2 add column agent text;
                 alter table session_v2 add column time_created integer;
                 alter table session_v2 add column time_busy integer;
                 alter table session_v2 add column time_idle integer;
                 insert into session_v2 (id, title, directory, time_updated, parent_id, agent,
                     time_created, time_busy, time_idle) values
                   ('ses_old', 'Read the docs', '/repo', 0, 'ses_new', 'general', 1000, 50, null),
                   ('ses_late', 'Fix the parser', '/repo', 0, 'ses_new', 'tobi/debugger', 3000, 90, 10),
                   ('ses_done', 'Done already', '/repo', 0, 'ses_new', 'general', 2000, 10, 90),
                   ('ses_crashed', 'Never came back', '/repo', 1, 'ses_new', 'general', 5000, 90, null),
                   ('ses_other', 'Elsewhere', '/repo', 0, 'ses_x', 'general', 4000, 90, null);",
            )
            .unwrap();
        // Recent for every row but the one a crashed CLI left busy days ago.
        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        connection
            .execute(
                "update session_v2 set time_updated = case id when 'ses_crashed' \
                 then ?1 - 691200000 else ?1 end",
                [now],
            )
            .unwrap();
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let parent = provider.find("ses_new").unwrap().expect("the parent lists");
        let subagents = provider.subagents(&parent).unwrap();
        let ids: Vec<&str> = subagents.iter().map(|agent| agent.id.as_ref()).collect();
        assert_eq!(
            ids,
            ["ses_late", "ses_old"],
            "busy children only, newest first"
        );
        assert_eq!(subagents[0].kind.as_ref(), "tobi/debugger");
        assert_eq!(subagents[0].description.as_ref(), "Fix the parser");
        assert!(subagents[0].background);
        assert_eq!(
            subagents[0].spawned_at,
            UNIX_EPOCH + Duration::from_millis(3000)
        );
    }

    /// A v1 store records children but never whether one is still working, so
    /// it lists none rather than spinning a finished one for good.
    #[test]
    fn a_v1_store_lists_no_subagents() {
        let dir = tempfile::tempdir().unwrap();
        drop(session_store(dir.path()));
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let parent = SessionSummary {
            id: Arc::from("ses_new"),
            agent: AgentKind::OpenCode,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from("/repo"),
            branch: None,
            model: None,
            updated_at: UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        };
        assert!(provider.subagents(&parent).unwrap().is_empty());
    }

    #[test]
    fn a_malformed_json_row_does_not_hide_the_whole_history() {
        let dir = tempfile::tempdir().unwrap();
        let connection = v2_store(dir.path());
        connection
            .execute_batch(
                "insert into session_part values ('message2', 0, 'text', 'not json');
                 insert into kv values ('migration.v1-v2', 'not json');",
            )
            .unwrap();
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let listed = provider.list().unwrap();
        assert_eq!(listed.len(), 1, "one bad row must not empty the list");
        assert_eq!(listed[0].preview, "Question");
        assert!(provider.find("ses_new").unwrap().is_some());

        connection
            .execute(
                "update session_message set data = ?1 where id = 'message2'",
                [r#"{"content":["plain words",{"type":"text","text":"Answer"}]}"#],
            )
            .unwrap();
        assert_eq!(provider.list().unwrap()[0].preview, "Answer");
        connection
            .execute(
                "update session_message set data = ?1 where id = 'message2'",
                [r#"{"content":"plain words"}"#],
            )
            .unwrap();
        assert_eq!(provider.list().unwrap()[0].preview, "Question");

        connection
            .execute(
                "update session_message set data = 'not json' where id = 'message1'",
                [],
            )
            .unwrap();
        assert_eq!(provider.list().unwrap().len(), 1);
    }

    #[test]
    fn whether_a_store_forks_is_known_without_reading_it_again() {
        let dir = tempfile::tempdir().unwrap();
        drop(v2_store(dir.path()));
        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let session = provider.list().unwrap().remove(0);
        assert!(provider.resume_command(&session, Fork::New).is_none());

        std::fs::remove_file(dir.path().join(DB_NAME)).unwrap();
        assert!(
            provider.resume_command(&session, Fork::New).is_none(),
            "rendering a history row must not open the store"
        );
    }

    fn bare_session(id: &str, cwd: &str) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::OpenCode,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from(cwd),
            branch: None,
            model: None,
            updated_at: UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    #[test]
    fn resume_is_dash_s_and_fork_adds_dash_dash_fork() {
        let provider = OpenCodeProvider::new(PathBuf::from("/does/not/exist"));
        let session = bare_session("ses_abc", "/w/one");

        let resume = provider
            .resume_command(&session, Fork::Continue)
            .expect("continue is supported");
        assert_eq!(resume.program, "opencode");
        assert_eq!(resume.args, vec!["-s".to_string(), "ses_abc".to_string()]);
        assert_eq!(resume.cwd, PathBuf::from("/w/one"));

        let fork = provider
            .resume_command(&session, Fork::New)
            .expect("opencode is the second agent, after Claude, that can honour Fork::New");
        assert_eq!(
            fork.args,
            vec![
                "-s".to_string(),
                "ses_abc".to_string(),
                "--fork".to_string()
            ]
        );
    }

    #[test]
    fn opencode_cannot_be_told_which_id_to_start_under() {
        let provider = OpenCodeProvider::new(PathBuf::from("/does/not/exist"));
        assert!(
            provider
                .new_session_command("some-id", Path::new("/w/one"))
                .is_none()
        );
    }

    #[test]
    fn deletion_is_a_command_with_no_dash_dash_before_the_id() {
        let provider = OpenCodeProvider::new(PathBuf::from("/does/not/exist"));
        let session = bare_session("ses_abc", "/w/one");
        let Deletion::Command(command) = provider.deletion(&session) else {
            panic!("opencode has no files of its own to trash");
        };
        assert_eq!(command.program, "opencode");
        assert_eq!(
            command.args,
            vec![
                "session".to_string(),
                "delete".to_string(),
                "ses_abc".to_string()
            ],
            "verified against the real CLI: a `--` anywhere before the id \
             breaks dispatch instead of protecting it -- see the comment on \
             `deletion` for the transcript"
        );
        assert_eq!(command.cwd, PathBuf::from("/w/one"));
    }

    /// H1/H2 -- a row shaped like an attempted flag injection never becomes a
    /// `SessionSummary` at all, so it cannot reach `resume_command` or
    /// `deletion` either: both take a `&SessionSummary`, and this row never
    /// produces one.
    #[test]
    fn a_row_whose_id_is_not_shaped_like_a_session_id_is_dropped_from_the_listing() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "--force", "/w/one", "t", 100, None, None);
        insert_session(&connection, "ses_ok", "/w/one", "t", 50, None, None);
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let sessions = provider.list().unwrap();
        assert_eq!(
            sessions
                .iter()
                .map(|s| s.id.to_string())
                .collect::<Vec<_>>(),
            vec!["ses_ok"],
            "the `--force`-shaped id must never reach a SessionSummary"
        );
    }

    #[test]
    fn is_valid_session_id_rejects_everything_but_the_verified_shape() {
        assert!(is_valid_session_id("ses_1e8dbbecfffeD7mchzalwXUIL1"));
        assert!(!is_valid_session_id("--force"));
        assert!(!is_valid_session_id("ses_"));
        assert!(!is_valid_session_id("ses_has-a-dash"));
        assert!(!is_valid_session_id(""));
        assert!(!is_valid_session_id("not_ses_prefixed"));
    }

    /// M5 -- the gate is a number, not a feeling. 500 sessions and roughly
    /// 50,000 messages (100 each), each with one text part, is enough to make
    /// an accidental full scan felt at a scale the bound below would catch;
    /// the bound itself stays generous on purpose so it fails on a real
    /// regression, not on machine noise.
    #[test]
    fn list_over_500_sessions_completes_well_under_the_measured_bound() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        connection.execute_batch("begin;").unwrap();
        for session_index in 0..500 {
            let session_id = format!("ses_perf{session_index:04}");
            insert_session(
                &connection,
                &session_id,
                "/w/perf",
                "performance fixture",
                session_index as i64,
                None,
                None,
            );
            for message_index in 0..100 {
                let message_id = format!("msg_{session_index}_{message_index}");
                let role = if message_index % 2 == 0 {
                    "user"
                } else {
                    "assistant"
                };
                insert_message(
                    &connection,
                    &message_id,
                    &session_id,
                    message_index as i64,
                    role,
                );
                let part_id = format!("part_{session_index}_{message_index}");
                insert_text_part(
                    &connection,
                    &part_id,
                    &message_id,
                    &session_id,
                    message_index as i64,
                    "hello",
                );
            }
        }
        connection.execute_batch("commit;").unwrap();
        drop(connection);

        let provider = OpenCodeProvider::new(dir.path().to_path_buf());
        let started = std::time::Instant::now();
        let sessions = provider.list().unwrap();
        let elapsed = started.elapsed();
        assert_eq!(sessions.len(), 500);
        assert!(
            elapsed < Duration::from_millis(250),
            "list() over 500 sessions took {elapsed:?}, expected under 250ms; an \
             accidental full-table scan would miss this bound by orders of \
             magnitude, not by a little"
        );
    }

    /// M7 -- everything this module believes about opencode's CLI comes from
    /// one probe of 1.14.20, and the test matrix forbids reading the real
    /// store in an ordinary test. This is the re-verification hook: run
    /// deliberately after an opencode upgrade, against the real binary, on a
    /// bogus id that cannot name a real session.
    #[test]
    #[ignore = "spawns the real opencode CLI; run by hand after an opencode upgrade"]
    fn reading_a_live_opencode_delete_of_a_bogus_id() {
        // `util::command::Command` rather than `std::process::Command`: the
        // workspace's clippy config forbids the blocking std form outright
        // (it can stall the thread it runs on for an unknown duration), so
        // even a one-off `#[ignore]`d test goes through the async wrapper --
        // driven here with `smol::block_on` since this is an ordinary test,
        // not an async one.
        let mut command = util::command::Command::new("opencode");
        command.args(["session", "delete", "ses_bogus0000000000000000"]);
        let output =
            smol::block_on(command.output()).expect("opencode must be on PATH for this test");
        assert_eq!(
            output.status.code(),
            Some(1),
            "a bogus id must fail, not succeed silently"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("not found") || stderr.contains("Not found"),
            "expected a not-found shape in stderr, got: {stderr}"
        );
    }

    fn found(dir: &Path, id: &str, query: &str) -> Option<String> {
        let provider = OpenCodeProvider::new(dir.to_path_buf());
        provider
            .search_transcript(
                &bare_session(id, "/repo"),
                &crate::TranscriptSearch::new(query).unwrap(),
            )
            .unwrap()
            .map(|hit| hit.snippet)
    }

    #[test]
    fn the_text_parts_of_a_v1_session_are_searched() {
        let dir = tempfile::tempdir().unwrap();
        let connection = session_store(dir.path());
        insert_session(&connection, "ses_one", "/repo", "One", 1, None, None);
        insert_session(&connection, "ses_two", "/repo", "Two", 2, None, None);
        insert_message(&connection, "msg_user", "ses_one", 1, "user");
        insert_text_part(
            &connection,
            "prt_1",
            "msg_user",
            "ses_one",
            1,
            "where is the Relay",
        );
        insert_message(&connection, "msg_agent", "ses_one", 2, "assistant");
        connection
            .execute(
                "insert into part (id, message_id, session_id, time_created, data)
                 values ('prt_2', 'msg_agent', 'ses_one', 2, ?1)",
                [r#"{"type":"tool","state":{"output":"toolword"}}"#],
            )
            .unwrap();
        insert_text_part(
            &connection,
            "prt_3",
            "msg_agent",
            "ses_one",
            3,
            "In the relay crate",
        );
        insert_message(&connection, "msg_other", "ses_two", 1, "user");
        insert_text_part(&connection, "prt_4", "msg_other", "ses_two", 1, "otherword");

        assert_eq!(
            found(dir.path(), "ses_one", "RELAY").as_deref(),
            Some("where is the Relay")
        );
        assert_eq!(
            found(dir.path(), "ses_one", "relay crate").as_deref(),
            Some("In the relay crate")
        );
        assert_eq!(found(dir.path(), "ses_one", "toolword"), None);
        assert_eq!(
            found(dir.path(), "ses_one", "otherword"),
            None,
            "another session's parts are not this one's"
        );
    }

    #[test]
    fn the_messages_and_text_parts_of_a_v2_session_are_searched() {
        let dir = tempfile::tempdir().unwrap();
        let connection = v2_store(dir.path());
        connection
            .execute_batch(
                r#"insert into session_part values ('message2', 0, 'text', '{"text":"An answer about relays"}');
                   insert into session_part values ('message2', 1, 'tool', '{"text":"toolword"}');
                   insert into session_message values
                     ('message3', 'ses_new', 'assistant', 3,
                      '{"content":[{"type":"text","text":"Inline content block"}]}'),
                     ('message4', 'ses_new', 'system', 4, '{"text":"systemword"}');"#,
            )
            .unwrap();

        assert_eq!(
            found(dir.path(), "ses_new", "question").as_deref(),
            Some("Question")
        );
        assert_eq!(
            found(dir.path(), "ses_new", "about relays").as_deref(),
            Some("An answer about relays")
        );
        assert_eq!(
            found(dir.path(), "ses_new", "inline content").as_deref(),
            Some("Inline content block")
        );
        assert_eq!(found(dir.path(), "ses_new", "toolword"), None);
        assert_eq!(found(dir.path(), "ses_new", "systemword"), None);
    }

    #[test]
    fn a_missing_store_finds_nothing_rather_than_failing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(found(dir.path(), "ses_one", "anything"), None);
    }
}
