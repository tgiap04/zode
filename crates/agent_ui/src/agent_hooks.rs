//! An agent CLI's own word on what it is doing, through hooks handed to one
//! launch: a `--settings` file for Claude, `-c` overrides for Codex, a plugin
//! directory for Copilot and OpenCode. Each runs beside the user's own hooks
//! rather than instead of them, and the user's configuration is never written.
//!
//! Each hook appends the name of its event, one per line, to a file only this
//! tab reads. A hook that cannot write fails quietly instead of holding the
//! turn up. Only the name is kept because the payload carries what the tool
//! read and wrote -- a `cat .env` included -- and would leave it in the
//! temporary directory, growing without bound.

use crate::turn_tracker::TurnEvent;
use status_line_launch::Launch;
use std::{
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

#[path = "agent_status_line.rs"]
pub(crate) mod status_line;
#[path = "agent_status_line_launch.rs"]
pub(crate) mod status_line_launch;
#[path = "agent_status_line_ownership.rs"]
mod status_line_ownership;

/// Events every Claude Code version Zode supports knows. A name Claude does
/// not know is dropped with a warning printed into the tab, so a newer event
/// is only worth listing once older versions are gone.
const CLAUDE_EVENTS: [&str; 5] = [
    "UserPromptSubmit",
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
];

/// The most one read takes from the events file. Lines are event names, so a
/// read this size is thousands of events; whatever is left waits for the next.
const MAX_READ_BYTES: u64 = 64 * 1024;

/// Turn changes kept for a view that has not taken them yet.
const MAX_PENDING_TURN_EVENTS: usize = 32;

/// The agent CLIs that take hooks for one launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookedAgent {
    Claude,
    Codex,
    OpenCode,
    Copilot,
}

impl HookedAgent {
    /// The hooks an `agent` launch can take. OpenCode's plugin only runs in a
    /// private server: the shared one was started with another environment.
    /// Codex and Copilot run their hooks in a POSIX shell, which Windows has
    /// no fixed one of.
    pub(crate) fn for_launch(agent: &str, opencode_standalone: bool) -> Option<Self> {
        match agent {
            project::agent_server_store::CLAUDE_CODE_AGENT_ID => Some(Self::Claude),
            project::CODEX_AGENT_ID if !cfg!(windows) => Some(Self::Codex),
            project::COPILOT_AGENT_ID if !cfg!(windows) => Some(Self::Copilot),
            project::OPENCODE_AGENT_ID if opencode_standalone => Some(Self::OpenCode),
            _ => None,
        }
    }

    /// Whether the hooks say when turns start and end. Claude's turns come
    /// from its transcript, so its hooks only speak to the permission dialog.
    pub(crate) fn drives_turns(self) -> bool {
        !matches!(self, Self::Claude)
    }

    fn event(self, name: &str) -> Option<HookEvent> {
        use HookEvent::*;
        match (self, name) {
            (_, "PermissionRequest") => Some(PermissionRequested),
            (Self::Claude, "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" | "Stop") => {
                Some(PermissionSettled)
            }
            (Self::Codex | Self::Copilot, "UserPromptSubmit" | "PreToolUse") => Some(TurnStarted),
            (Self::Codex | Self::Copilot, "PostToolUse") => Some(PermissionSettled),
            (Self::Copilot, "PostToolUseFailure") => Some(PermissionSettled),
            (Self::Codex | Self::Copilot, "Stop") => Some(TurnEnded),
            (Self::Codex, "Interrupt") => Some(TurnInterrupted),
            (Self::OpenCode, "session.execution.started") => Some(TurnStarted),
            (Self::OpenCode, "permission.asked" | "form.created") => Some(PermissionRequested),
            (Self::OpenCode, "permission.replied" | "form.replied" | "form.cancelled") => {
                Some(PermissionSettled)
            }
            (Self::OpenCode, "session.execution.succeeded" | "session.execution.failed") => {
                Some(TurnEnded)
            }
            (Self::OpenCode, "session.execution.interrupted") => Some(TurnInterrupted),
            _ => None,
        }
    }
}

/// What one hook line says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookEvent {
    /// The agent is about to ask the user.
    PermissionRequested,
    /// The question, if there was one, is gone: a tool ran or the user
    /// answered.
    PermissionSettled,
    /// The agent took a prompt or started a tool.
    TurnStarted,
    /// The agent finished and waits for the user.
    TurnEnded,
    /// The user cut the turn short.
    TurnInterrupted,
}

/// What a launch adds to the agent's command line and environment.
#[derive(Debug, Default)]
pub(crate) struct HookLaunch {
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
}

/// The hooks of one agent tab, and what they have said so far.
pub(crate) struct AgentHooks {
    agent: HookedAgent,
    /// Removed with the tab, and the events file with it.
    dir: tempfile::TempDir,
    events: PathBuf,
    read_to: u64,
    asking: bool,
    heard: bool,
    /// The last read took a dialog the hooks had raised back down.
    just_settled: bool,
    turn_running: bool,
    turn_events: Vec<TurnEvent>,
    /// Set for a Claude tab that was given a status line.
    status_line: Option<status_line::Reports>,
}

impl AgentHooks {
    #[cfg(test)]
    pub(crate) fn create(agent: HookedAgent) -> anyhow::Result<(Self, HookLaunch)> {
        Self::create_with_status_line(agent, None)
    }

    /// Writes what `agent` reads its hooks from into a directory of this tab's
    /// own and returns the hooks with what hands them to the launch, with a
    /// status line for a Claude one where `status_line` allows it.
    pub(crate) fn create_with_status_line(
        agent: HookedAgent,
        status_line: Option<Launch>,
    ) -> anyhow::Result<(Self, HookLaunch)> {
        // `tempdir` creates the directory 0700 on Unix: only this user can
        // read what the hooks write or swap the files they run.
        let dir = tempfile::Builder::new()
            .prefix("zode-agent-hooks")
            .tempdir()?;
        let events = dir.path().join("events");
        std::fs::write(&events, "")?;
        let status_line = status_line.filter(|_| agent == HookedAgent::Claude);
        let entry = status_line
            .as_ref()
            .map(|_| status_line::settings_entry(dir.path()));
        let status_line = status_line.map(|launch| status_line::Reports::new(dir.path(), launch));
        let launch = match agent {
            HookedAgent::Claude => claude_launch(dir.path(), &events, entry)?,
            HookedAgent::Codex => crate::agent_hooks_launch::codex_launch(&events),
            HookedAgent::Copilot => crate::agent_hooks_launch::copilot_launch(dir.path(), &events)?,
            HookedAgent::OpenCode => crate::agent_hooks_launch::opencode_launch(
                dir.path(),
                &events,
                std::env::var("OPENCODE_CONFIG_CONTENT").ok().as_deref(),
            )?,
        };
        Ok((
            Self {
                agent,
                dir,
                events,
                read_to: 0,
                asking: false,
                heard: false,
                just_settled: false,
                turn_running: false,
                turn_events: Vec::new(),
                status_line,
            },
            launch,
        ))
    }

    pub(crate) fn agent(&self) -> HookedAgent {
        self.agent
    }

    /// Whether any hook has spoken. Until one has, a CLI too old for them
    /// leaves the caller to judge alone.
    pub(crate) fn heard(&self) -> bool {
        self.heard
    }

    /// Whether the agent is asking, as its hooks tell it; `None` until a hook
    /// has spoken.
    pub(crate) fn asking(&mut self) -> Option<bool> {
        match self.read_new() {
            Ok(bytes) => {
                let full = bytes.len() as u64 == MAX_READ_BYTES;
                let (events, mut consumed) = parse_events(self.agent, &bytes);
                // A full read with no line end in it is no event name: skip it
                // rather than read the same bytes forever.
                if full && consumed == 0 {
                    consumed = bytes.len();
                }
                self.read_to += consumed as u64;
                self.heard |= consumed > 0;
                let was_asking = self.asking;
                self.apply(&events);
                self.just_settled = was_asking && !self.asking;
            }
            Err(error) => log::debug!("reading {:?}'s hook events failed: {error:#}", self.agent),
        }
        self.heard.then_some(self.asking)
    }

    /// Whether the last [`Self::asking`] heard a dialog the hooks had raised
    /// go away.
    pub(crate) fn just_settled(&self) -> bool {
        self.just_settled
    }

    /// The turn changes read since the last call, for an agent whose hooks
    /// [drive its turns](HookedAgent::drives_turns).
    pub(crate) fn take_turn_events(&mut self) -> Vec<TurnEvent> {
        std::mem::take(&mut self.turn_events)
    }

    /// What the status line reported since the last call.
    /// The tab's own folder, which no other tab shares.
    pub(crate) fn directory(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn take_status_line(&mut self) -> Option<status_line::Report> {
        self.status_line.as_mut()?.take_new()
    }

    #[cfg(test)]
    pub(crate) fn events_path(&self) -> &Path {
        &self.events
    }

    fn apply(&mut self, events: &[HookEvent]) {
        for event in events {
            self.asking = *event == HookEvent::PermissionRequested;
            if !self.agent.drives_turns() {
                continue;
            }
            let turn: &[TurnEvent] = match event {
                HookEvent::TurnStarted if !self.turn_running => &[TurnEvent::Started],
                HookEvent::TurnEnded if self.turn_running => &[TurnEvent::Ended],
                HookEvent::TurnInterrupted if self.turn_running => {
                    &[TurnEvent::Ended, TurnEvent::Interrupted]
                }
                _ => &[],
            };
            match event {
                HookEvent::TurnStarted => self.turn_running = true,
                HookEvent::TurnEnded | HookEvent::TurnInterrupted => self.turn_running = false,
                HookEvent::PermissionRequested | HookEvent::PermissionSettled => {}
            }
            self.turn_events.extend_from_slice(turn);
            if self.turn_events.len() > MAX_PENDING_TURN_EVENTS {
                let excess = self.turn_events.len() - MAX_PENDING_TURN_EVENTS;
                self.turn_events.drain(..excess);
            }
        }
    }

    fn read_new(&self) -> anyhow::Result<Vec<u8>> {
        let mut file = std::fs::File::open(&self.events)?;
        if file.metadata()?.len() <= self.read_to {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.read_to))?;
        let mut bytes = Vec::new();
        file.take(MAX_READ_BYTES).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

fn claude_launch(
    dir: &Path,
    events: &Path,
    status_line: Option<serde_json::Value>,
) -> anyhow::Result<HookLaunch> {
    let settings = dir.join("settings.json");
    std::fs::write(&settings, settings_json(events, status_line))?;
    Ok(HookLaunch {
        args: vec![format!("--settings={}", shell_path(&settings))],
        env: Vec::new(),
    })
}

/// The `--settings` file: one hook per event, each appending its event's name
/// to `events`, and the tab's status line where it gets one.
///
/// The first `"hook_event_name": "…"` is the payload's own: the same text
/// inside a string the payload carries has its quotes escaped, so it never
/// matches. Everything the group prints goes to the file, since Claude would
/// take a `UserPromptSubmit` hook's output as context for the model.
fn settings_json(events: &Path, status_line: Option<serde_json::Value>) -> String {
    let command = format!(
        r#"{{ grep -o '"hook_event_name" *: *"[A-Za-z]*"' | head -n 1 | sed 's/.*"\([A-Za-z]*\)"$/\1/'; }} >> {} 2>/dev/null || true"#,
        shell_quote(&shell_path(events))
    );
    let hooks: serde_json::Map<String, serde_json::Value> = CLAUDE_EVENTS
        .iter()
        .map(|event| {
            (
                event.to_string(),
                serde_json::json!([{ "hooks": [{ "type": "command", "command": command }] }]),
            )
        })
        .collect();
    let mut settings = serde_json::json!({ "hooks": hooks });
    if let Some(status_line) = status_line {
        settings["statusLine"] = status_line;
    }
    settings.to_string()
}

/// A path as the shell Claude runs hooks in reads it. On Windows that is Git
/// Bash, which takes forward slashes where a backslash would need escaping.
fn shell_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// The events in `bytes` and how many bytes of it they took: one event name a
/// line. A last line still being written is left for the next read, and a line
/// that names nothing `agent` follows is skipped past.
fn parse_events(agent: HookedAgent, bytes: &[u8]) -> (Vec<HookEvent>, usize) {
    let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') else {
        return (Vec::new(), 0);
    };
    let complete = &bytes[..=last_newline];
    let events = complete
        .split(|byte| *byte == b'\n')
        .filter_map(|line| agent.event(String::from_utf8_lossy(line).trim()))
        .collect();
    (events, complete.len())
}

#[cfg(test)]
#[path = "agent_hooks_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "agent_status_line_tests.rs"]
mod status_line_tests;
