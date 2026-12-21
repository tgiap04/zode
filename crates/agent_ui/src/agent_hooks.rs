//! Claude Code's own word on whether it is asking for permission, through
//! hooks handed to one launch with `--settings`. Claude runs these beside the
//! user's own hooks rather than instead of them, and the user's settings files
//! are never written.
//!
//! Each hook appends the name of its event, one per line, to a file only this
//! tab reads, with nothing but `grep`, `head` and `sed`: no helper process of
//! Zode's has to start, and a hook that cannot write fails quietly instead of
//! holding the turn up. Only the name is kept because the payload carries what
//! the tool read and wrote -- a `cat .env` included -- and would leave it in
//! the temporary directory, growing without bound.

use std::{
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

/// Events every Claude Code version Zode supports knows. A name Claude does
/// not know is dropped with a warning printed into the tab, so a newer event
/// is only worth listing once older versions are gone.
const EVENTS: [&str; 5] = [
    "UserPromptSubmit",
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
];

/// What a hook says about the permission dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookEvent {
    /// Claude is about to show the dialog.
    PermissionRequested,
    /// The dialog, if there was one, is gone: a tool ran, a turn ended, or the
    /// user typed again.
    PermissionSettled,
}

/// The hooks of one Claude tab, and what they have said so far.
pub(crate) struct ClaudeHooks {
    /// Removed with the tab, and the events file with it.
    _dir: tempfile::TempDir,
    events: PathBuf,
    read_to: u64,
    asking: bool,
    heard: bool,
    /// The last read took a dialog the hooks had raised back down.
    just_settled: bool,
}

impl ClaudeHooks {
    /// Writes the settings file and returns the hooks with the arguments that
    /// hand it to Claude.
    pub(crate) fn create() -> anyhow::Result<(Self, Vec<String>)> {
        let dir = tempfile::Builder::new()
            .prefix("zode-claude-hooks")
            .tempdir()?;
        let events = dir.path().join("events");
        std::fs::write(&events, "")?;
        let settings = dir.path().join("settings.json");
        std::fs::write(&settings, settings_json(&events))?;
        let args = vec![format!("--settings={}", shell_path(&settings))];
        Ok((
            Self {
                _dir: dir,
                events,
                read_to: 0,
                asking: false,
                heard: false,
                just_settled: false,
            },
            args,
        ))
    }

    /// Whether Claude is asking, as its hooks tell it; `None` until a hook has
    /// spoken, so a Claude too old for them leaves the caller to judge alone.
    pub(crate) fn asking(&mut self) -> Option<bool> {
        match self.read_new() {
            Ok(bytes) => {
                let (events, consumed) = parse_events(&bytes);
                self.read_to += consumed as u64;
                self.heard |= consumed > 0;
                let was_asking = self.asking;
                self.asking = fold(self.asking, &events);
                self.just_settled = was_asking && !self.asking;
            }
            Err(error) => log::debug!("reading Claude's hook events failed: {error:#}"),
        }
        self.heard.then_some(self.asking)
    }

    /// Whether the last [`Self::asking`] heard a dialog the hooks had raised
    /// go away.
    pub(crate) fn just_settled(&self) -> bool {
        self.just_settled
    }

    #[cfg(test)]
    pub(crate) fn events_path(&self) -> &Path {
        &self.events
    }

    fn read_new(&self) -> anyhow::Result<Vec<u8>> {
        let mut file = std::fs::File::open(&self.events)?;
        if file.metadata()?.len() <= self.read_to {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.read_to))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// The `--settings` file: one hook per event, each appending its event's name
/// to `events`.
///
/// The first `"hook_event_name": "…"` is the payload's own: the same text
/// inside a string the payload carries has its quotes escaped, so it never
/// matches. Everything the group prints goes to the file, since Claude would
/// take a `UserPromptSubmit` hook's output as context for the model.
fn settings_json(events: &Path) -> String {
    let command = format!(
        r#"{{ grep -o '"hook_event_name" *: *"[A-Za-z]*"' | head -n 1 | sed 's/.*"\([A-Za-z]*\)"$/\1/'; }} >> {} 2>/dev/null || true"#,
        shell_quote(&shell_path(events))
    );
    let hooks: serde_json::Map<String, serde_json::Value> = EVENTS
        .iter()
        .map(|event| {
            (
                event.to_string(),
                serde_json::json!([{ "hooks": [{ "type": "command", "command": command }] }]),
            )
        })
        .collect();
    serde_json::json!({ "hooks": hooks }).to_string()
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
/// that names nothing this follows is skipped past.
fn parse_events(bytes: &[u8]) -> (Vec<HookEvent>, usize) {
    let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') else {
        return (Vec::new(), 0);
    };
    let complete = &bytes[..=last_newline];
    let events = complete
        .split(|byte| *byte == b'\n')
        .filter_map(|line| event_from_name(String::from_utf8_lossy(line).trim()))
        .collect();
    (events, complete.len())
}

fn event_from_name(name: &str) -> Option<HookEvent> {
    match name {
        "PermissionRequest" => Some(HookEvent::PermissionRequested),
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" | "Stop" => {
            Some(HookEvent::PermissionSettled)
        }
        _ => None,
    }
}

fn fold(asking: bool, events: &[HookEvent]) -> bool {
    events.iter().fold(asking, |_, event| match event {
        HookEvent::PermissionRequested => true,
        HookEvent::PermissionSettled => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str) -> String {
        format!("{name}\n")
    }

    #[test]
    fn a_permission_request_asks_until_the_tool_runs_or_the_turn_ends() {
        let text = [line("UserPromptSubmit"), line("PermissionRequest")].concat();
        let (events, consumed) = parse_events(text.as_bytes());
        assert_eq!(consumed, text.len());
        assert!(fold(false, &events));

        for settles in [
            "PostToolUse",
            "PostToolUseFailure",
            "Stop",
            "UserPromptSubmit",
        ] {
            let (events, _) = parse_events(line(settles).as_bytes());
            assert!(!fold(true, &events), "{settles} settles the dialog");
        }
    }

    #[test]
    fn a_line_still_being_written_waits_for_the_next_read() {
        let whole = line("PermissionRequest");
        let text = format!("{whole}PostTool");
        let (events, consumed) = parse_events(text.as_bytes());
        assert_eq!(events, [HookEvent::PermissionRequested]);
        assert_eq!(consumed, whole.len());
    }

    #[test]
    fn events_it_does_not_follow_and_garbage_change_nothing() {
        let (events, consumed) = parse_events(line("SessionStart").as_bytes());
        assert!(events.is_empty());
        assert_eq!(consumed, line("SessionStart").len());
        let (events, consumed) = parse_events(b"not json at all\n");
        assert!(events.is_empty());
        assert_eq!(consumed, "not json at all\n".len());
    }

    #[test]
    fn a_garbage_line_does_not_hide_the_events_after_it() {
        let text = format!("{{\"half\": \n{}", line("PermissionRequest"));
        let (events, consumed) = parse_events(text.as_bytes());
        assert_eq!(events, [HookEvent::PermissionRequested]);
        assert_eq!(consumed, text.len());
    }

    #[test]
    fn invalid_utf8_does_not_wedge_the_reader() {
        let mut bytes = b"\xff\xfe\n".to_vec();
        bytes.extend_from_slice(line("PermissionRequest").as_bytes());
        let (events, consumed) = parse_events(&bytes);
        assert_eq!(events, [HookEvent::PermissionRequested]);
        assert_eq!(consumed, bytes.len());
    }

    #[test]
    fn the_settings_append_only_the_event_name_to_the_tab_file() {
        let settings: serde_json::Value =
            serde_json::from_str(&settings_json(Path::new("/tmp/it's here/events"))).unwrap();
        let hooks = settings["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), EVENTS.len());
        let command = hooks["PermissionRequest"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(!command.starts_with("cat"), "{command}");
        assert!(
            command.ends_with(r" >> '/tmp/it'\''s here/events' 2>/dev/null || true"),
            "{command}"
        );
    }

    /// The hook command run the way Claude runs it: the payload on stdin, the
    /// file getting the event name and none of what the tool read or wrote.
    #[test]
    #[cfg(unix)]
    fn the_hook_keeps_the_event_name_and_drops_the_payload() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("it's events");
        let settings: serde_json::Value = serde_json::from_str(&settings_json(&events)).unwrap();
        let command = settings["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string();
        let payload = r#"{"session_id":"s","hook_event_name": "PostToolUse","tool_name":"Bash","tool_response":{"stdout":"SECRET=1 \"hook_event_name\":\"Stop\""}}"#;
        for _ in 0..2 {
            smol::block_on(async {
                use smol::io::AsyncWriteExt as _;

                let mut child = smol::process::Command::new("sh")
                    .arg("-c")
                    .arg(&command)
                    .stdin(smol::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(payload.as_bytes()).await.unwrap();
                drop(stdin);
                assert!(child.status().await.unwrap().success());
            });
        }
        assert_eq!(
            std::fs::read_to_string(&events).unwrap(),
            "PostToolUse\nPostToolUse\n"
        );
    }

    #[test]
    fn the_hooks_say_nothing_until_claude_writes_and_then_track_the_dialog() {
        let (mut hooks, args) = ClaudeHooks::create().unwrap();
        assert_eq!(args.len(), 1);
        assert!(args[0].starts_with("--settings="));
        assert_eq!(
            hooks.asking(),
            None,
            "silent hooks leave the screen read in charge"
        );

        let events = hooks.events.clone();
        let append = |bytes: &[u8]| {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&events)
                .unwrap()
                .write_all(bytes)
                .unwrap();
        };
        append(line("UserPromptSubmit").as_bytes());
        assert_eq!(hooks.asking(), Some(false));
        append(line("PermissionRequest").as_bytes());
        assert_eq!(hooks.asking(), Some(true));
        assert_eq!(hooks.asking(), Some(true), "nothing new keeps the answer");
        append(b"\xff\n");
        append(line("PostToolUse").as_bytes());
        assert_eq!(hooks.asking(), Some(false));
    }
}
