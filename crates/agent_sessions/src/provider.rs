use crate::{
    AgentCommand, Availability, Deletion, Fork, SessionCounts, SessionSummary, SubagentSummary,
    TranscriptHit, TranscriptProgress, TranscriptSearch, Utterance,
};
use anyhow::Result;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

/// Whether `id` is safe to use as a single path component.
///
/// Session ids reach this crate from a database the editor owns, and two of the
/// three stores locate a session by joining the id onto a directory. An id
/// carrying a separator or `..` would therefore read outside the store, so the
/// join sites check first. Callers validate shape (a UUID) at their own layer;
/// this is the narrower guarantee that a lookup cannot escape its root.
///
/// Public because a remote host receives ids over the wire from a client, and
/// checks them with this before it looks anything up.
pub fn is_safe_component(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
}

/// What a session with no name of its own is worth to the caller.
///
/// A store answers two different questions with one read. `list` asks which
/// sessions are worth browsing, and a session nobody named and nobody spoke in
/// is not one of them. `find` asks whether an id still names a transcript, and a
/// session with no title is still a transcript — answering "no" would send the
/// caller off to start a fresh session on top of one that already exists, which
/// is the very thing the `Err` arms of both `find` implementations refuse to do.
///
/// The same split `codex` keeps between its two queries, where `find`
/// deliberately drops the `archived = 0` filter that `list` carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Untitled {
    /// Leave it out. Nothing names it, and a uuid is not a name.
    Drop,
    /// Keep it, listed under its id.
    KeepAsId,
}

/// One agent's session store.
///
/// Every method is blocking: these read files and sqlite. Callers run them on a
/// background executor — keeping the trait synchronous is what lets the whole
/// crate be tested without a window or an async runtime.
///
/// [`Self::deletion`] only *builds* what a delete would take — a list of paths
/// to trash, or a command to hand another CLI — and the caller performs it:
/// paths through its own `Fs`, a command through a process spawn. The one
/// exception is [`Self::remove_from_store`], for a store with neither: it is
/// called only by the layer that also owns the confirmation dialog, and only
/// when `deletion` answered [`Deletion::Store`].
pub trait SessionProvider: Send + Sync {
    fn agent(&self) -> crate::AgentKind;

    /// Whether the store can be read right now. Checked cheaply, without
    /// listing.
    fn availability(&self) -> Availability;

    /// Every session in the store, newest first. An unavailable store returns an
    /// empty list rather than an error — see [`Availability`].
    fn list(&self) -> Result<Vec<SessionSummary>>;

    /// The session with this id, if this store holds it.
    ///
    /// Returns the summary rather than a bool because the caller's next move is
    /// [`Self::resume_command`], which takes exactly this — a bool would force a
    /// second pass over the store.
    ///
    /// `Ok(None)` covers every "no" there is: the store does not hold it, the
    /// store cannot be read, the store does not exist. A caller deciding whether
    /// to resume has the same response to all three, and an `Err` here would
    /// only invite it to treat an absent CLI as a failure.
    ///
    /// Implementations must not degrade into [`Self::list`] where the store is
    /// large enough for that to be felt — Claude's is.
    fn find(&self, id: &str) -> Result<Option<SessionSummary>>;

    /// The command that starts a **new** session under an id the caller chose,
    /// rather than one the CLI picks for itself.
    ///
    /// `None` when the agent has no way to be told: only Claude has a flag for
    /// it (`--session-id`). The caller must not invent one — an id the CLI never
    /// agreed to is an id that will not be there to resume.
    fn new_session_command(&self, id: &str, cwd: &Path) -> Option<AgentCommand>;

    /// The numbers that need a full scan of one transcript.
    fn counts(&self, session: &SessionSummary) -> Result<SessionCounts>;

    /// The subagents this session spawned, newest first.
    ///
    /// Claude names them in sidecar files, Codex in open `thread_spawn_edges`,
    /// and an opencode v2 store in child sessions stamped busy. Empty for the
    /// rest, and that is the honest answer rather than an unfinished one: an
    /// opencode v1 store never says whether a child still works, and Copilot
    /// reports its subagents only to hooks, writing no start or stop of its own.
    fn subagents(&self, _session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        Ok(Vec::new())
    }

    /// The subagents this session spawned, finished ones too, newest first: for
    /// reading what one said and did after it is over.
    fn all_subagents(&self, session: &SessionSummary) -> Result<Vec<SubagentSummary>> {
        self.subagents(session)
    }

    /// Whether the store shows that the turn of session `id` which began at
    /// `latest_turn` is written to it, and that no subagent started since
    /// `first_turn` is still at work. The caller ends a CLI on this answer, so
    /// it is `false` whenever the store cannot say.
    fn work_is_settled(
        &self,
        _id: &str,
        _first_turn: SystemTime,
        _latest_turn: SystemTime,
    ) -> Result<bool> {
        Ok(false)
    }

    /// The last things the person and the agent said, oldest first, for a look
    /// at a session without starting it. Blocking, read only and bounded.
    /// Empty for a store with no readable transcript.
    fn recent(&self, _session: &SessionSummary) -> Result<Vec<Utterance>> {
        Ok(Vec::new())
    }

    /// What the subagent `subagent` of `session` said and did, oldest first.
    /// `None` for an agent whose store does not keep that.
    fn subagent_transcript(
        &self,
        _session: &SessionSummary,
        _subagent: &str,
    ) -> Result<Option<Vec<Utterance>>> {
        Ok(None)
    }

    /// The first place this session's conversation mentions `search`'s query,
    /// with a snippet around it. Blocking and read-only.
    ///
    /// Only what the person and the agent said counts, never tool calls or
    /// their output: a search for a word should find the conversation about it,
    /// not every session that happened to read a file containing it.
    ///
    /// `Ok(None)` for no mention, for a store with no readable transcript
    /// (Antigravity keeps its conversations in a binary format), and once
    /// `search` is cancelled or its byte budget is spent.
    fn search_transcript(
        &self,
        _session: &SessionSummary,
        _search: &TranscriptSearch,
    ) -> Result<Option<TranscriptHit>> {
        Ok(None)
    }

    /// The tool calls this session has reported a result for, and the turn
    /// landmarks it wrote, reading from byte `from` onward.
    ///
    /// Incremental because the whole-file alternative is not affordable: a live
    /// transcript grows continuously and reaches megabytes, so re-reading it on
    /// every refresh would scan the same bytes over and over to learn one new
    /// fact. A result is only ever appended, never amended, so a forward scan
    /// never has to look back at what it already read.
    ///
    /// The caller pairs these against [`SubagentSummary::tool_use_id`]: spawned,
    /// and not yet reported, is a subagent still running. Nothing here decides
    /// that — a provider reports what the store says and no more.
    fn transcript_progress(
        &self,
        _session: &SessionSummary,
        from: u64,
    ) -> Result<TranscriptProgress> {
        Ok(TranscriptProgress {
            tool_use_ids: Vec::new(),
            turn_marks: Vec::new(),
            subagent_events: Vec::new(),
            scanned_to: from,
            restarted: false,
            identity: None,
            more_to_read: false,
        })
    }

    /// [`Self::transcript_progress`], reading at most about `max_bytes` of the
    /// transcript in one pass.
    ///
    /// For a caller that ships the result somewhere: a first pass over a
    /// transcript of tens of megabytes would otherwise answer with every mark
    /// in it at once. `scanned_to` says where the next pass picks up, so a
    /// capped pass loses nothing. A single line longer than the cap is still
    /// read whole -- a pass that read nothing would never move.
    fn transcript_progress_within(
        &self,
        session: &SessionSummary,
        from: u64,
        _max_bytes: u64,
    ) -> Result<TranscriptProgress> {
        self.transcript_progress(session, from)
    }

    /// The session this one handed over to, if the agent's CLI has moved on to
    /// another transcript since `since` while a tab was still running it.
    ///
    /// What clearing a conversation does: the CLI opens a new transcript beside
    /// the old one and never writes to the old one again, so a reader that
    /// stays with the id it started on goes quiet without anything having
    /// failed. `since` is when the tab began, because a transcript last written
    /// before then cannot belong to a process that started after it. `claimed`
    /// is every session another tab is already following; none of those is this
    /// one's successor.
    ///
    /// `Ok(None)` for every store that cannot say, and for one that has nothing
    /// to report. The caller asks only when the current transcript has stopped
    /// growing while the CLI keeps writing, so a store may do real directory
    /// reads here.
    fn successor(
        &self,
        _session: &SessionSummary,
        _since: SystemTime,
        _claimed: &[Arc<str>],
    ) -> Result<Option<SessionSummary>> {
        Ok(None)
    }

    /// How long it has been since the most recent write by any of this
    /// session's subagents, or `None` when there is nothing to judge by.
    ///
    /// Read from the subagents' own transcripts' modification times, never their
    /// contents. A subagent started in the background is reported "launched" to
    /// the parent within a second and keeps working for minutes, so the parent's
    /// transcript cannot say whether it is still alive; its own file can.
    fn background_quiet_for(&self, _session: &SessionSummary) -> Result<Option<Duration>> {
        Ok(None)
    }

    /// Whether [`TranscriptProgress::turn_marks`] is meaningful for this store.
    /// A store that cannot say reports nothing, which a caller must not read as
    /// "no turn ever ended".
    fn reports_turns(&self) -> bool {
        false
    }

    /// `None` when this agent cannot honour the request — Codex and Copilot have
    /// no fork flag, so [`Fork::New`] has no command to build for them. The caller
    /// disables the control rather than inventing one.
    fn resume_command(&self, session: &SessionSummary, fork: Fork) -> Option<AgentCommand>;

    /// What a delete has to do to really remove this session. See [`Deletion`].
    fn deletion(&self, session: &SessionSummary) -> Deletion;

    /// Whether a delete is on offer at all. `false` for a store that is not
    /// this editor's to edit and whose CLI has no command that deletes; the
    /// caller disables the control rather than offering one that cannot work.
    fn offers_delete(&self) -> bool {
        true
    }

    /// Removes the session `id` from the agent's own store, for a store whose
    /// [`Self::deletion`] answers [`Deletion::Store`]. Blocking.
    ///
    /// The one method here that deletes. Only the layer that has already asked
    /// for confirmation calls it, and only after `deletion` said so; every
    /// other store refuses.
    fn remove_from_store(&self, _id: &str) -> Result<()> {
        anyhow::bail!(
            "{} sessions are not removed from their store by Zode",
            self.agent().label()
        )
    }

    /// Whether the session was opened over more than one folder, so it belongs
    /// to no single checkout and is not removed with one. Blocking.
    ///
    /// A session this cannot read counts as spanning several: removing a
    /// checkout never takes a session on a guess.
    fn spans_several_folders(&self, _session: &SessionSummary) -> bool {
        false
    }
}
