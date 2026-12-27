//! Reading the session histories that agent CLIs leave on disk.
//!
//! Five agents, five unrelated stores, one trait:
//!
//! - **Claude Code** appends JSONL to `~/.claude/projects/<encoded-cwd>/<uuid>.jsonl`
//!   with a sidecar directory of subagent transcripts beside it.
//! - **Codex** keeps one row per thread in `~/.codex/state_<schema>.sqlite` and a
//!   rollout transcript under `~/.codex/sessions/`.
//! - **Copilot** keeps a directory per session under `~/.copilot/session-state/`,
//!   pairing a `workspace.yaml` of flat scalars with an `events.jsonl` of typed
//!   events.
//! - **opencode** keeps sessions, messages and parts as rows in one sqlite
//!   database, `~/.local/share/opencode/opencode.db`, and offers no way for
//!   another program to write to it -- so unlike the other three, deleting an
//!   opencode session means asking its own CLI, not moving a file to the trash.
//! - **Antigravity** keeps a summary row per conversation in
//!   `~/.gemini/antigravity-cli/conversation_summaries.db`; the conversations
//!   themselves are binary, so it has a history list and no transcript. `agy`
//!   has no command that deletes, so a delete removes that one conversation's
//!   rows and files here, through [`SessionProvider::remove_from_store`].
//!
//! Neither format is documented and neither belongs to this editor, so the rule
//! throughout is that a field degrades on its own: a store that has changed shape
//! costs a column, never the panel. Nothing here is async — callers run these on
//! a background executor — and the destructive act goes through the app's own
//! `Fs`, the agent's own CLI, or `remove_from_store`, always from the layer that
//! owns the confirmation.

mod account_stores;
mod antigravity;
mod claude;
mod claude_log;
mod codex;
mod copilot;
mod cursor;
mod droid;
#[cfg(test)]
mod excerpt_tests;
mod file_provider;
mod gemini;
mod kimi;
mod opencode;
mod provider;
mod session_index;
#[cfg(test)]
mod sleep_store_tests;
#[cfg(test)]
mod store_tests;
mod summary;
mod transcript_excerpt;
mod transcript_search;
pub mod wire;

/// The first line of every prompt this editor sends an agent CLI for a one-off
/// answer (a commit message), so a session the CLI saves for it is recognised
/// and left out of the history: it is not a conversation the user had.
pub const EDITOR_PROMPT_MARKER: &str = "[zode:one-off-prompt]";

/// How the empty directory a one-off prompt runs in is named. Every agent
/// records the directory a session ran in, so this catches the sessions whose
/// store keeps no first message to see the marker in.
pub const EDITOR_DIRECTORY_PREFIX: &str = "zode-one-off-";

/// Whether `session` is one the editor started for a one-off answer rather
/// than a conversation the user had.
pub fn is_editor_session(session: &SessionSummary) -> bool {
    session
        .cwd
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(EDITOR_DIRECTORY_PREFIX))
        || session.title.trim_start().starts_with(EDITOR_PROMPT_MARKER)
        || session
            .preview
            .trim_start()
            .starts_with(EDITOR_PROMPT_MARKER)
}

pub use account_stores::{
    AccountStore, SessionHolder, find_session_holder, session_holder, set_account_stores,
};
pub use antigravity::AntigravityProvider;
pub use claude::{
    ClaudeProvider, PermissionModeLine, PermissionModeScan, ReplyError,
    error_at_end as claude_error_at_end, last_permission_mode as last_claude_permission_mode,
};
pub use codex::CodexProvider;
pub use copilot::CopilotProvider;
pub use cursor::CursorProvider;
pub use droid::DroidProvider;
pub use gemini::GeminiProvider;
pub use kimi::KimiProvider;
pub use opencode::OpenCodeProvider;
pub use provider::{SessionProvider, is_safe_component};
pub use session_index::SessionIndex;
pub use summary::{
    AgentCommand, AgentKind, Availability, Deletion, Fork, SessionCounts, SessionSummary, Speaker,
    SubagentEvent, SubagentSummary, TranscriptProgress, TurnMark,
};
pub use transcript_excerpt::{Limits, Utterance, Voice};
pub use transcript_search::{TranscriptHit, TranscriptSearch};

use std::sync::Arc;

/// The stores this editor knows how to read, in the order their sessions should
/// be merged.
pub fn default_providers() -> Vec<Arc<dyn SessionProvider>> {
    vec![
        Arc::new(ClaudeProvider::new(ClaudeProvider::default_root())),
        Arc::new(CodexProvider::new(CodexProvider::default_root())),
        Arc::new(CopilotProvider::new(CopilotProvider::default_root())),
        provider_for(AgentKind::OpenCode),
        Arc::new(AntigravityProvider::new(AntigravityProvider::default_root())),
        Arc::new(GeminiProvider::new(GeminiProvider::default_root())),
        Arc::new(CursorProvider::new(CursorProvider::default_root())),
        Arc::new(DroidProvider::new(DroidProvider::default_root())),
        provider_for(AgentKind::Kimi),
    ]
}

/// The store for one agent.
///
/// Built on demand rather than looked up in a registry: a provider is a path and
/// nothing else, so constructing one costs less than caching it would. Kept
/// beside [`default_providers`] so the roster of known stores stays in one place.
pub fn provider_for(agent: AgentKind) -> Arc<dyn SessionProvider> {
    match agent {
        AgentKind::Claude => Arc::new(ClaudeProvider::new(ClaudeProvider::default_root())),
        AgentKind::Codex => Arc::new(CodexProvider::new(CodexProvider::default_root())),
        AgentKind::Copilot => Arc::new(CopilotProvider::new(CopilotProvider::default_root())),
        AgentKind::OpenCode => {
            let root = OpenCodeProvider::default_root();
            account_stores::with_accounts(OpenCodeProvider::new(root.clone()), root)
        }
        AgentKind::Antigravity => {
            Arc::new(AntigravityProvider::new(AntigravityProvider::default_root()))
        }
        AgentKind::Gemini => Arc::new(GeminiProvider::new(GeminiProvider::default_root())),
        AgentKind::Cursor => Arc::new(CursorProvider::new(CursorProvider::default_root())),
        AgentKind::Droid => Arc::new(DroidProvider::new(DroidProvider::default_root())),
        AgentKind::Kimi => {
            let root = KimiProvider::default_root();
            account_stores::with_accounts(KimiProvider::new(root.clone()), root)
        }
    }
}

/// Every session every provider can see, newest first.
///
/// A provider that fails is logged and skipped rather than failing the sweep: one
/// unreadable store must not hide the other's history.
pub fn list_all(providers: &[Arc<dyn SessionProvider>]) -> Vec<SessionSummary> {
    let mut sessions = Vec::new();
    for provider in providers {
        match provider.list() {
            Ok(found) => sessions.extend(
                found
                    .into_iter()
                    .filter(|session| !is_editor_session(session)),
            ),
            Err(error) => log::warn!(
                "listing {} sessions failed: {error}",
                provider.agent().label()
            ),
        }
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(cwd: &str, title: &str, preview: &str) -> SessionSummary {
        SessionSummary {
            id: Arc::from("id"),
            agent: AgentKind::Codex,
            title: title.to_string(),
            preview: preview.to_string(),
            preview_speaker: None,
            cwd: std::path::PathBuf::from(cwd),
            branch: None,
            model: None,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    #[test]
    fn a_session_the_editor_started_is_recognised() {
        let marked = format!("{EDITOR_PROMPT_MARKER}\nWrite a git commit message");
        assert!(is_editor_session(&session("/home/me/app", &marked, "")));
        assert!(is_editor_session(&session("/home/me/app", "", &marked)));
        assert!(is_editor_session(&session(
            &format!("/tmp/{EDITOR_DIRECTORY_PREFIX}AbC123"),
            "Some title the agent chose",
            ""
        )));

        assert!(!is_editor_session(&session(
            "/home/me/app",
            "Fix the login bug",
            ""
        )));
        assert!(
            !is_editor_session(&session(
                &format!("/tmp/{EDITOR_DIRECTORY_PREFIX}x/src"),
                "Work in a subdirectory",
                ""
            )),
            "only the directory itself, not one inside a folder of that name"
        );
        assert!(
            !is_editor_session(&session(
                "/home/me/app",
                &format!("Explain {EDITOR_PROMPT_MARKER}"),
                ""
            )),
            "a conversation about the marker is still a conversation"
        );
    }

    struct Listing(Vec<SessionSummary>);

    impl SessionProvider for Listing {
        fn agent(&self) -> AgentKind {
            AgentKind::Codex
        }
        fn availability(&self) -> Availability {
            Availability::Ready
        }
        fn list(&self) -> anyhow::Result<Vec<SessionSummary>> {
            Ok(self.0.clone())
        }
        fn find(&self, _id: &str) -> anyhow::Result<Option<SessionSummary>> {
            Ok(None)
        }
        fn new_session_command(&self, _id: &str, _cwd: &std::path::Path) -> Option<AgentCommand> {
            None
        }
        fn counts(&self, _session: &SessionSummary) -> anyhow::Result<SessionCounts> {
            Ok(SessionCounts::default())
        }
        fn resume_command(&self, _session: &SessionSummary, _fork: Fork) -> Option<AgentCommand> {
            None
        }
        fn deletion(&self, _session: &SessionSummary) -> Deletion {
            Deletion::Nothing
        }
    }

    #[test]
    fn the_history_leaves_out_what_the_editor_started() {
        let marked = format!("{EDITOR_PROMPT_MARKER}\nWrite a git commit message");
        let provider: Arc<dyn SessionProvider> = Arc::new(Listing(vec![
            session("/home/me/app", "Fix the login bug", ""),
            session("/home/me/app", &marked, ""),
            session(
                &format!("/tmp/{EDITOR_DIRECTORY_PREFIX}1"),
                "Agent title",
                "",
            ),
        ]));
        let listed = list_all(&[provider]);
        let titles: Vec<&str> = listed
            .iter()
            .map(|session| session.title.as_str())
            .collect();
        assert_eq!(titles, ["Fix the login bug"]);
    }

    /// A store left out of the defaults is a history list that never shows.
    #[test]
    fn every_agent_has_a_default_store() {
        let agents: Vec<AgentKind> = default_providers()
            .iter()
            .map(|provider| provider.agent())
            .collect();
        for agent in AgentKind::ALL {
            assert!(agents.contains(&agent), "{} has no store", agent.label());
            assert_eq!(provider_for(agent).agent(), agent);
        }
    }
}
