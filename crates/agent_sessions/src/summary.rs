use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Which CLI wrote the session.
///
/// Five agents, five unrelated stores: Claude appends JSONL under
/// `~/.claude/projects`, Codex keeps a row per thread in
/// `~/.codex/state_*.sqlite`, Copilot keeps a directory per session under
/// `~/.copilot/session-state/`, opencode keeps everything -- sessions,
/// messages and parts -- in one sqlite database at
/// `~/.local/share/opencode/opencode.db`, and Antigravity keeps a summary row
/// per conversation in `~/.gemini/antigravity-cli/conversation_summaries.db`.
/// Nothing about them is shared except this enum and the trait that hides
/// them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum AgentKind {
    Claude,
    Codex,
    Copilot,
    OpenCode,
    Antigravity,
    Gemini,
    Cursor,
    Droid,
    Kimi,
}

impl AgentKind {
    /// Every agent whose sessions are read, in the order they are declared.
    pub const ALL: [Self; 9] = [
        Self::Claude,
        Self::Codex,
        Self::Copilot,
        Self::OpenCode,
        Self::Antigravity,
        Self::Gemini,
        Self::Cursor,
        Self::Droid,
        Self::Kimi,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Copilot => "Copilot",
            Self::OpenCode => "opencode",
            Self::Antigravity => "Antigravity",
            Self::Gemini => "Gemini",
            Self::Cursor => "Cursor",
            Self::Droid => "Droid",
            Self::Kimi => "Kimi",
        }
    }

    /// The id `project::builtin_agent` knows this agent by, so a resumed session
    /// reaches the same launch path a fresh one does.
    pub fn builtin_agent_id(self) -> &'static str {
        match self {
            Self::Claude => "claude-acp",
            Self::Codex => "codex-acp",
            Self::Copilot => "github-copilot-cli",
            // Matches `project::OPENCODE_AGENT_ID`. Not a shared constant: this
            // crate has no dependency on `project`, and the other three ids
            // above are already duplicated the same way rather than pulling
            // that dependency in for a handful of string literals.
            Self::OpenCode => "opencode",
            // Matches `project::ANTIGRAVITY_AGENT_ID`.
            Self::Antigravity => "antigravity-acp",
            Self::Gemini => "gemini",
            Self::Cursor => "cursor",
            Self::Droid => "droid",
            Self::Kimi => "kimi",
        }
    }

    /// The inverse of [`Self::builtin_agent_id`], for a caller holding only the
    /// id — an open tab knows which agent it runs but not which history store
    /// that agent keeps.
    ///
    /// `None` for a user-configured agent: this crate reads five stores and has
    /// nothing to say about another.
    ///
    /// Kept beside its inverse so the table is one thing read two ways rather
    /// than two tables that can disagree — `the_kind_bridge_round_trips` is what
    /// holds them together.
    pub fn from_builtin_agent_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.builtin_agent_id() == id)
    }
}

/// Who spoke last, so the preview can say so without the caller guessing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speaker {
    User,
    Agent,
}

impl Speaker {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Agent => "Agent",
        }
    }
}

/// One row of the history list.
///
/// Everything here is cheap to obtain — a bounded read of the log's head and
/// tail, or one sqlite row. The expensive numbers live in [`SessionCounts`],
/// fetched separately and only for rows that are actually on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    /// The id the agent's own `resume` takes.
    pub id: Arc<str>,
    pub agent: AgentKind,
    pub title: String,
    pub preview: String,
    pub preview_speaker: Option<Speaker>,
    /// Where the session ran. The group key of the list, and the cwd a resume
    /// runs in.
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub model: Option<String>,
    pub updated_at: SystemTime,
    /// The transcript itself. `None` for a Codex thread whose rollout file is
    /// gone — the row still lists, it just has no log to open.
    pub log_path: Option<PathBuf>,
    /// Of the transcript, for the delete confirmation to be able to say what it
    /// is about to move.
    pub log_bytes: u64,
}

impl SessionSummary {
    /// Whether this session ran inside one of `roots`.
    ///
    /// Prefix matching on whole components, not on strings: `/a/zode` must not
    /// match `/a/zode-kit`. `Path::starts_with` compares components, which is
    /// exactly that.
    pub fn is_within(&self, roots: &[PathBuf]) -> bool {
        roots.iter().any(|root| self.cwd.starts_with(root))
    }

    /// A session with nothing but an id and a transcript, for tests that only
    /// read the transcript.
    #[cfg(test)]
    pub(crate) fn with_transcript(agent: AgentKind, id: &str, log_path: Option<PathBuf>) -> Self {
        Self {
            id: Arc::from(id),
            agent,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::new(),
            branch: None,
            model: None,
            updated_at: UNIX_EPOCH,
            log_path,
            log_bytes: 0,
        }
    }
}

/// One subagent a session spawned.
///
/// Cheap in the same way [`SessionSummary`] is: every field comes from a small
/// sidecar file written when the subagent started, never from a transcript.
///
/// Whether it is *still running* is deliberately not here. That answer lives in
/// the parent's transcript rather than beside the subagent, costs a scan, and is
/// [`SessionProvider::transcript_progress`](crate::SessionProvider::transcript_progress)'s
/// job — a field here would invite a caller to read it for free when it is not.
#[derive(Clone, Debug, PartialEq)]
pub struct SubagentSummary {
    /// The sidecar's own name for it (`agent-a0118bd794424296a`). Unique within
    /// the session and stable across refreshes, so a row keeps its identity.
    pub id: Arc<str>,
    /// What kind of agent was asked for — `reviewer`, `doc-writer`. What a row
    /// leads with.
    ///
    /// `Arc<str>` rather than `String` for both of these: a row redraws on every
    /// animation frame while a subagent spins, and a `String` would be copied
    /// each time where this is a refcount bump.
    pub kind: Arc<str>,
    /// The one-line brief the parent gave it.
    pub description: Arc<str>,
    /// The parent's tool call that spawned it, and the key its completion is
    /// reported under. See
    /// [`SessionProvider::transcript_progress`](crate::SessionProvider::transcript_progress).
    pub tool_use_id: Arc<str>,
    /// Started with `run_in_background`. Its tool call is answered within a
    /// second of launch, so that result says nothing about when it ends; only
    /// a [`SubagentEvent::Stopped`] does. A sidecar that does not say counts as
    /// foreground.
    pub background: bool,
    /// When the sidecar was written, which is when the subagent started.
    pub spawned_at: SystemTime,
}

/// One landmark on the main conversation chain of a transcript, in the order
/// the file wrote it. What a provider reports so a caller can tell a turn that
/// is over from one that is merely between tool calls, without knowing the
/// store's line format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnMark {
    /// The user sent a message.
    Prompt,
    /// The agent produced output that is followed by a tool call.
    Working,
    /// The agent made this tool call.
    ToolCall(Arc<str>),
    /// The agent produced output that ends its turn. A turn can write several
    /// of these in a row, one per content block.
    ///
    /// `message_id` names the reply the block belongs to: every block of one
    /// reply shares it, which is the only way to tell a second block of the
    /// reply just seen from the first block of a new one.
    EndTurn { message_id: Option<Arc<str>> },
    /// The store recorded the turn as finished. `background_pending` is whether
    /// work the turn started was still running when it did.
    TurnDuration { background_pending: bool },
    /// The user interrupted the turn.
    Interrupt,
}

/// A change in whether a background subagent is running, read from the
/// parent's transcript. Ids are [`SubagentSummary::id`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentEvent {
    /// The agent reported it stopped (any status: finished, failed, killed).
    Stopped(Arc<str>),
    /// The agent was started again by a later message to it.
    Resumed(Arc<str>),
}

/// What one incremental pass over a transcript found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TranscriptProgress {
    /// The tool calls reported finished within the bytes just read.
    pub tool_use_ids: Vec<Arc<str>>,
    /// The main chain's turn landmarks within the bytes just read, in file
    /// order. Empty for a provider that does not [report turns].
    ///
    /// [report turns]: crate::SessionProvider::reports_turns
    pub turn_marks: Vec<TurnMark>,
    /// Subagents that stopped or resumed within the bytes just read, in file
    /// order — order matters, a run can stop, resume and stop again.
    pub subagent_events: Vec<SubagentEvent>,
    /// Where the next pass should resume. Never moves backwards except when the
    /// transcript itself shrank, which means a different file is under the same
    /// path and the whole scan starts again.
    pub scanned_to: u64,
    /// The transcript was shorter than where the last pass stopped, so this
    /// pass read a different file from its start. Whatever the caller derived
    /// from the earlier file no longer describes anything.
    pub restarted: bool,
    /// A fingerprint of the transcript's first line, once that line is whole.
    ///
    /// A transcript only ever grows, so its first line never changes: a value
    /// that differs from the last pass's means a different file stands at the
    /// path, even one at least as long as the cursor, which `restarted` cannot
    /// see. `None` while the first line is still being written, or for a store
    /// that has no such line.
    pub identity: Option<u64>,
    /// The pass stopped at the cap it was given, with more of the transcript
    /// after `scanned_to` than it read. Not the same as `scanned_to` falling
    /// short of the file's length: a pass that reads to the end still stops
    /// before a last line that is not whole yet.
    pub more_to_read: bool,
}

/// The numbers that cost a full scan of the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionCounts {
    /// `None` when the store cannot answer — never `Some(0)` as a stand-in,
    /// which would read as "an empty conversation".
    pub messages: Option<usize>,
    pub subagents: usize,
}

/// Continue the same session, or branch a new one off it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fork {
    /// Keep writing to this session.
    Continue,
    /// Start a new session seeded with this one's history. Not every agent
    /// can do this — a provider that can't returns `None` from
    /// [`SessionProvider::resume_command`](crate::SessionProvider::resume_command)
    /// for this variant rather than inventing a command.
    New,
}

/// A resume, as data. This crate spawns nothing — the caller turns this into
/// whatever its terminal wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl AgentCommand {
    /// The line to put on the clipboard. Quoted for a POSIX shell, because that
    /// is where the user is going to paste it.
    pub fn to_shell_string(&self) -> String {
        let mut out = shell_quote(&self.program);
        for arg in &self.args {
            out.push(' ');
            out.push_str(&shell_quote(arg));
        }
        out
    }
}

/// Single-quote anything that is not plainly safe, and escape embedded quotes
/// the only way a POSIX shell allows: end the quote, emit `\'`, reopen it.
fn shell_quote(value: &str) -> String {
    let safe = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '=' | ':'));
    if safe {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// What a delete has to do to really remove this session.
///
/// Two stores, two different answers. Claude, Codex and Copilot keep their
/// sessions as files, so a delete is the editor moving those files to the OS
/// trash through its own `Fs` — recoverable, and visible in the confirmation.
/// opencode keeps its sessions as rows in a database it owns and offers a
/// subcommand for removing one, so a delete is asking the CLI. Antigravity
/// keeps a row and a set of files per conversation and has no command that
/// deletes one, so its own provider removes exactly that conversation's row
/// and files, and nothing else of the store.
#[derive(Clone, Debug, PartialEq)]
pub enum Deletion {
    /// Nothing this session owns is still reachable.
    Nothing,
    /// Move these to the OS trash, outermost first. Never empty — an empty
    /// list is [`Self::Nothing`], so the caller has one question to ask, not two.
    Trash(Vec<PathBuf>),
    /// Ask the agent to remove it from its own store. Not recoverable, and the
    /// confirmation has to say so.
    Command(AgentCommand),
    /// Have the provider remove it from the agent's own store, through
    /// [`crate::SessionProvider::remove_from_store`]. Not recoverable, and the
    /// confirmation has to say so.
    Store,
}

/// Whether a store can be read at all right now.
///
/// A missing store is a legitimate state, not an error: someone who has never
/// run Codex should see the Claude list, not a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Ready,
    Unavailable(String),
}

impl Availability {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// A millisecond epoch, as both Codex's `at_ms` and opencode's `time_updated`
/// store it. Shared here rather than duplicated in each provider: two sites
/// reading the same six lines is the kind of divergence that only shows up the
/// day one of them is fixed and the other is not.
/// How long a subagent may go without writing before a store that never
/// records its end is taken to mean it has ended. A store's "open" or "busy"
/// flag outlives a CLI that crashed or simply never closed it, and a row that
/// spins for days is worse than one that drops a quiet worker a little early.
pub(crate) const SUBAGENT_QUIET_LIMIT: std::time::Duration = std::time::Duration::from_secs(180);

/// The earliest last-write, in Unix milliseconds, of a subagent still counted
/// as working.
pub(crate) fn subagent_active_since_millis() -> i64 {
    SystemTime::now()
        .checked_sub(SUBAGENT_QUIET_LIMIT)
        .and_then(|since| since.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// A query naming a column an older schema lacks: no answer, not a failure.
pub(crate) fn is_missing_column(error: &rusqlite::Error) -> bool {
    error.to_string().contains("no such column")
}

pub(crate) fn millis_to_time(millis: i64) -> SystemTime {
    if millis <= 0 {
        return UNIX_EPOCH;
    }
    UNIX_EPOCH + Duration::from_millis(millis as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_within_a_root_only_on_whole_components() {
        let session = |cwd: &str| SessionSummary {
            id: "x".into(),
            agent: AgentKind::Claude,
            title: String::new(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from(cwd),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        };
        let roots = vec![PathBuf::from("/a/zode")];

        assert!(session("/a/zode").is_within(&roots));
        assert!(session("/a/zode/crates/ui").is_within(&roots));
        // The whole point: a sibling whose name merely starts with the root's
        // name is a different project.
        assert!(!session("/a/zode-kit").is_within(&roots));
        assert!(!session("/b/zode").is_within(&roots));
        assert!(!session("/a").is_within(&roots));
    }

    #[test]
    fn a_resume_command_survives_a_path_with_spaces() {
        let command = AgentCommand {
            program: "claude".into(),
            args: vec!["--resume".into(), "abc-123".into()],
            cwd: PathBuf::from("/tmp"),
        };
        assert_eq!(command.to_shell_string(), "claude --resume abc-123");

        let awkward = AgentCommand {
            program: "/Users/a b/claude".into(),
            args: vec!["--resume".into(), "it's".into()],
            cwd: PathBuf::from("/tmp"),
        };
        assert_eq!(
            awkward.to_shell_string(),
            r#"'/Users/a b/claude' --resume 'it'\''s'"#
        );
    }
    /// `builtin_agent_id` and `from_builtin_agent_id` are one table read two
    /// ways. Nothing makes them agree at compile time, so this is what does.
    #[test]
    fn the_kind_bridge_round_trips() {
        for kind in AgentKind::ALL {
            assert_eq!(
                AgentKind::from_builtin_agent_id(kind.builtin_agent_id()),
                Some(kind),
                "{} does not survive the round trip",
                kind.label()
            );
        }
    }

    /// Antigravity's tab and its history rows must reach the same launcher
    /// entry, which `project` registers under the ACP registry's id.
    #[test]
    fn antigravity_is_known_by_its_launcher_id() {
        assert_eq!(
            AgentKind::from_builtin_agent_id("antigravity-acp"),
            Some(AgentKind::Antigravity)
        );
        assert_eq!(AgentKind::Antigravity.label(), "Antigravity");
    }

    #[test]
    fn an_agent_this_crate_does_not_read_has_no_kind() {
        assert_eq!(AgentKind::from_builtin_agent_id("some-other-agent"), None);
        assert_eq!(AgentKind::from_builtin_agent_id(""), None);
    }
}
