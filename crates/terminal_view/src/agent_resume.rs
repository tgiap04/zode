//! Bringing back an agent that was running in a plain terminal tab.
//!
//! A terminal tab remembers its folder and its name, so after a restart it used
//! to come back as a shell in the right folder with the conversation gone. When
//! the tab was running Claude Code it now also remembers which session, and the
//! restored tab types the resume command into its new shell. Leaving the agent
//! then leaves the shell behind, as it did before the restart.
//!
//! Only Claude Code: it is the one agent CLI that says, per process, which
//! session that process runs. For the others the session would be a guess, and
//! resuming a stranger's conversation is worse than resuming none.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_sessions::{
    AgentCommand, ClaudeProvider, Fork, SessionProvider, SessionSummary,
    last_claude_permission_mode,
};
use gpui::{AppContext as _, Context, Task};
use serde::{Deserialize, Serialize};
use terminal::ProcessInfo;
use util::ResultExt as _;
use workspace::item::ItemEvent;

use crate::TerminalView;

/// The least time between two looks at what runs in the terminal. Called on
/// every burst of output, so this is what keeps it to one small file read per
/// interval; a look that falls inside it is made at the interval's end instead,
/// so the last change before the terminal goes quiet is still seen.
const LOOKUP_INTERVAL: Duration = Duration::from_secs(2);

/// Flags taken over from the command the agent was started with, because the
/// restored agent should run the way the user ran it. Session-choosing flags and
/// a starting prompt are deliberately not among them: the session is chosen by
/// the resume, and a prompt would be sent a second time.
const CARRIED_SWITCHES: &[&str] = &[
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
];
const CARRIED_OPTIONS: &[&str] = &["--permission-mode", "--model"];

/// The modes `claude --permission-mode` accepts other than running without
/// prompts, which has its own switch. Any other mode the transcript names, the
/// CLI's default among them, is left to the CLI's default rather than passed to
/// a CLI that might refuse it and not start.
const RESUMABLE_PERMISSION_MODES: &[&str] = &["acceptEdits", "auto", "plan", "dontAsk", "manual"];
const BYPASS_PERMISSION_MODE: &str = "bypassPermissions";
const BYPASS_SWITCH: &str = "--dangerously-skip-permissions";
/// The launch switches under which the user could have run without prompts:
/// the bypass itself, and the one that lets them pick it with Shift+Tab.
const BYPASS_ENABLING_SWITCHES: &[&str] = &[BYPASS_SWITCH, "--allow-dangerously-skip-permissions"];
const PERMISSION_MODE_OPTION: &str = "--permission-mode";

/// How much of a transcript's start is read for the folder the session began
/// in. Its first lines carry it; a transcript whose first lines are longer than
/// this falls back to the folder its summary names.
const HEAD_CWD_BYTES: u64 = 256 * 1024;

/// What a terminal tab writes down about the agent running in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AgentSession {
    pub session_id: String,
    #[serde(default)]
    pub flags: Vec<String>,
}

impl AgentSession {
    /// This session with only the flags a live command line could have given
    /// it. What is stored is typed into a shell on restore, so a row written
    /// by another build or edited by hand gets no further than `argv` would.
    pub(crate) fn revalidated(mut self) -> Self {
        self.flags = allowed_flags(self.flags.iter());
        self
    }
}

/// What a restored tab types, and the session it then holds.
pub(crate) struct Resume {
    pub command: AgentCommand,
    pub session: AgentSession,
}

/// Follows which Claude Code session is in the foreground of one terminal.
#[derive(Default)]
pub(crate) struct AgentSessionWatch {
    pub(crate) current: Option<AgentSession>,
    /// Whether an agent has been seen running here. Until one has, finding
    /// none is not news: a restored tab's shell is in the foreground before
    /// the agent typed into it starts, and forgetting the session then would
    /// lose it to a quick second restart.
    seen_running: bool,
    /// Looks in a row that found no session while Claude Code still seemed to
    /// be in front. One is a read mid-write; more is the process cache still
    /// describing an agent that has exited.
    unconfirmed_looks: u8,
    last_look: Option<Instant>,
    lookup: Option<Task<()>>,
    deferred_look: Option<Task<()>>,
}

impl AgentSessionWatch {
    /// Takes up a tab whose terminal went on without it: the session may have
    /// been left in the meantime, which is then to be noticed.
    pub(crate) fn found_running(&mut self, session: Option<AgentSession>) {
        self.seen_running = session.is_some();
        self.current = session;
    }

    /// Takes in what one look found, and says whether what the tab should
    /// write down changed.
    ///
    /// `claude_in_front` is whether Claude Code still looked like the
    /// foreground program. Finding no session while it does is not the agent
    /// leaving: Claude Code rewrites its per-process file while it runs, and a
    /// read that lands mid-write finds no id. Forgetting the session then would
    /// lose it to a restart at that moment. But that cache also lags an agent
    /// that exited, so the benefit of the doubt lasts one look: a second miss
    /// in a row is the agent gone, and a conversation closed on purpose must
    /// not come back after a restart.
    ///
    /// A session is taken only while Claude Code is in front. Its per-process
    /// file can outlive a crash, and the pid it names can be handed to any
    /// other program later; without this, a tab running `vim` under that pid
    /// would resume a conversation it never had.
    ///
    /// `command_line_read` is whether the agent's `argv` could be read at all.
    /// Only when it could not do the flags held stand; a command line that was
    /// read and carries no flags means the agent runs without them now, and a
    /// bypass held over from an earlier launch must not outlive that.
    fn observe(
        &mut self,
        found: Option<AgentSession>,
        claude_in_front: bool,
        command_line_read: bool,
    ) -> bool {
        if found.is_some() || !claude_in_front {
            self.unconfirmed_looks = 0;
        }
        match found {
            Some(_) if !claude_in_front => false,
            Some(mut session) => {
                self.seen_running = true;
                if let Some(current) = &self.current {
                    if current.session_id == session.session_id && !command_line_read {
                        session.flags = current.flags.clone();
                    }
                }
                if self.current.as_ref() == Some(&session) {
                    return false;
                }
                self.current = Some(session);
                true
            }
            None if claude_in_front && self.unconfirmed_looks == 0 => {
                self.unconfirmed_looks = 1;
                false
            }
            None => {
                self.unconfirmed_looks = 0;
                if !self.seen_running {
                    return false;
                }
                self.seen_running = false;
                self.current.take().is_some()
            }
        }
    }

    /// Whether the last look left the agent's exit unconfirmed, and so another
    /// look has to follow even if the terminal stays quiet.
    fn awaiting_confirmation(&self) -> bool {
        self.unconfirmed_looks > 0
    }
}

impl TerminalView {
    /// Looks, off the main thread, at which session the agent in the
    /// foreground is in, and marks the tab for writing when that changed.
    pub(crate) fn watch_agent_session(&mut self, cx: &mut Context<Self>) {
        let terminal = self.terminal.read(cx);
        // A tab no workspace records — an agent tab's own terminal, a mirror of
        // another machine's — is never restored, so what runs in it is moot.
        if self.workspace_id.is_none() || terminal.task().is_some() {
            return;
        }
        let now = Instant::now();
        if let Some(last_look) = self.agent_session.last_look
            && now - last_look < LOOKUP_INTERVAL
        {
            if self.agent_session.deferred_look.is_none() {
                let wait = LOOKUP_INTERVAL - (now - last_look);
                self.agent_session.deferred_look = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    this.update(cx, |this, cx| {
                        this.agent_session.deferred_look = None;
                        this.watch_agent_session(cx);
                    })
                    .ok();
                }));
            }
            return;
        }
        self.agent_session.last_look = Some(now);

        // On Unix the pid is the terminal's foreground process as it is now. On
        // Windows it is the shell the tab started, which never has a session
        // file, so nothing is found there and no tab changes.
        let pid = terminal.pid().map(|pid| pid.as_u32());
        let claude = terminal.foreground_process().filter(looks_like_claude);
        let claude_in_front = claude.is_some();
        // Nothing a lookup could find would change what is held: a session is
        // taken only while Claude Code is in front, and none is held to forget.
        if !claude_in_front && !self.agent_session.seen_running {
            self.agent_session.observe(None, false, false);
            return;
        }
        let command_line_read = claude
            .as_ref()
            .is_some_and(|process| !process.argv.is_empty());
        let flags = claude
            .map(|process| carried_flags(&process.argv))
            .unwrap_or_default();
        let lookup = cx.background_spawn(async move {
            let pid = pid?;
            ClaudeProvider::new(ClaudeProvider::default_root()).session_of_process(pid)
        });
        self.agent_session.lookup = Some(cx.spawn(async move |this, cx| {
            let found = lookup
                .await
                .map(|session_id| AgentSession { session_id, flags });
            this.update(cx, |this, cx| {
                if this
                    .agent_session
                    .observe(found, claude_in_front, command_line_read)
                {
                    this.needs_serialize = true;
                    cx.emit(ItemEvent::UpdateTab);
                }
                if this.agent_session.awaiting_confirmation() {
                    // An agent that exited may print nothing more, and then no
                    // output would ever ask for the look that settles it.
                    this.watch_agent_session(cx);
                }
            })
            .ok();
        }));
    }
}

/// Whether the foreground program is Claude Code by its command line. A native
/// install runs as a file named after its version and the npm package runs as
/// `node`, so the name alone would miss both; the `claude` is in the first
/// argument or, after `node`, the second.
fn looks_like_claude(process: &ProcessInfo) -> bool {
    std::iter::once(&process.name)
        .chain(process.argv.iter().take(2))
        .any(|part| part.to_ascii_lowercase().contains("claude"))
}

/// The flags in `argv` worth passing to the resumed agent, in order.
fn carried_flags(argv: &[String]) -> Vec<String> {
    allowed_flags(argv.iter().skip(1))
}

/// The flags among `args` that are carried, with their values, in order.
fn allowed_flags<'a>(mut args: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut flags = Vec::new();
    while let Some(arg) = args.next() {
        if CARRIED_SWITCHES.contains(&arg.as_str()) {
            flags.push(arg.clone());
        } else if let Some((name, value)) = arg.split_once('=')
            && CARRIED_OPTIONS.contains(&name)
        {
            if is_plain(value) {
                flags.push(arg.clone());
            }
        } else if CARRIED_OPTIONS.contains(&arg.as_str())
            && let Some(value) = args.next()
            && is_plain(value)
        {
            flags.push(arg.clone());
            flags.push(value.clone());
        }
    }
    flags
}

/// A value that needs no quoting in any shell a terminal tab might run. One
/// that would, such as a model named `opus[1m]`, is dropped with its flag on
/// purpose: the resumed agent then runs its default rather than a value typed
/// into a shell unquoted.
fn is_plain(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `flags` with their permission switches replaced by the ones that start the
/// agent back in `last_mode`, the mode its transcript last records.
///
/// The launch flags say only how the agent started; Shift+Tab changes the mode
/// mid-session, and a bypass launch later switched to plan must come back in
/// plan. With no mode recorded the launch flags are all there is to go by.
/// `--allow-dangerously-skip-permissions` stays: it lets the user choose the
/// bypass later and does not choose it.
///
/// The transcript may lower the permissions the launch had, but raise them to
/// a bypass only when the launch carried a switch that bypasses or lets the
/// user pick it. A bypass it records otherwise is an earlier run's, not this
/// one's, and resumes in the CLI's default.
fn flags_for_last_mode(flags: &[String], last_mode: Option<&str>) -> Vec<String> {
    let Some(last_mode) = last_mode else {
        return flags.to_vec();
    };
    let could_bypass = flags
        .iter()
        .any(|flag| BYPASS_ENABLING_SWITCHES.contains(&flag.as_str()));
    let mut kept = Vec::with_capacity(flags.len() + 2);
    let mut args = flags.iter();
    while let Some(arg) = args.next() {
        if arg == BYPASS_SWITCH
            || arg
                .strip_prefix(PERMISSION_MODE_OPTION)
                .is_some_and(|rest| rest.starts_with('='))
        {
            continue;
        }
        if arg == PERMISSION_MODE_OPTION {
            args.next();
            continue;
        }
        kept.push(arg.clone());
    }
    if last_mode == BYPASS_PERMISSION_MODE {
        if could_bypass {
            kept.push(BYPASS_SWITCH.to_string());
        }
    } else if RESUMABLE_PERMISSION_MODES.contains(&last_mode) {
        kept.push(PERMISSION_MODE_OPTION.to_string());
        kept.push(last_mode.to_string());
    }
    kept
}

/// What resumes `session`, or `None` when it cannot be resumed here: its
/// transcript is not on this machine — a session that was opened and never
/// spoken in has an id and no transcript — or the folder it ran in is gone,
/// which is where its CLI looks for it. Either would only fail in the new
/// shell. Reads files, so it belongs off the main thread.
pub(crate) fn resume_command(
    session: &AgentSession,
    provider: &dyn SessionProvider,
) -> Option<Resume> {
    let session_id = &session.session_id;
    let Some(summary) = provider.find(session_id).log_err().flatten() else {
        log::info!("terminal tab: not resuming Claude session {session_id}: no transcript");
        return None;
    };
    let cwd = session_start_folder(&summary);
    if !cwd.is_dir() {
        log::info!(
            "terminal tab: not resuming Claude session {session_id}: folder {} is gone",
            cwd.display()
        );
        return None;
    }
    let last_mode = summary
        .log_path
        .as_deref()
        .and_then(|log_path| last_claude_permission_mode(log_path, None).log_err())
        .and_then(|scan| scan.last)
        .map(|line| line.mode);
    let flags = flags_for_last_mode(&session.flags, last_mode.as_deref());
    let mut command = provider.resume_command(&summary, Fork::Continue)?;
    command.cwd = cwd;
    command.args.extend(flags.iter().cloned());
    log::info!(
        "terminal tab: resuming Claude session {session_id} in {}",
        command.cwd.display()
    );
    Some(Resume {
        command,
        session: AgentSession {
            session_id: session_id.clone(),
            flags,
        },
    })
}

/// The folder `claude --resume` finds this session from: the one it started
/// in, since Claude Code files a transcript under that folder's name. The
/// summary's cwd is where the session ended, which a `cd` mid-session moves.
/// Of the start and the end, the one whose name the transcript is filed under
/// wins; when neither matches, the start is still the better guess.
fn session_start_folder(summary: &SessionSummary) -> PathBuf {
    let Some(log_path) = summary.log_path.as_deref() else {
        return summary.cwd.clone();
    };
    let filed_under = log_path
        .parent()
        .and_then(|project| project.file_name())
        .and_then(|name| name.to_str());
    let started_in = first_cwd(log_path).log_err().flatten();
    started_in
        .iter()
        .chain(std::iter::once(&summary.cwd))
        .find(|cwd| Some(claude_project_name(cwd).as_str()) == filed_under)
        .or(started_in.as_ref())
        .unwrap_or(&summary.cwd)
        .clone()
}

/// The first `cwd` the transcript at `log_path` records.
fn first_cwd(log_path: &Path) -> anyhow::Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    struct Line {
        cwd: Option<PathBuf>,
    }
    let mut head = Vec::new();
    std::fs::File::open(log_path)?
        .take(HEAD_CWD_BYTES)
        .read_to_end(&mut head)?;
    Ok(head
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Line>(line).ok())
        .find_map(|line| line.cwd))
}

/// The folder name Claude Code files a session under: its cwd with every
/// character that is not an ASCII letter or digit turned into `-`.
fn claude_project_name(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(name: &str, argv: &[&str]) -> ProcessInfo {
        ProcessInfo {
            name: name.to_string(),
            cwd: Default::default(),
            argv: argv.iter().map(|arg| arg.to_string()).collect(),
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn claude_is_recognised_however_it_was_installed() {
        assert!(looks_like_claude(&process("claude", &["claude"])));
        // A native install runs as a file named after its version.
        assert!(looks_like_claude(&process(
            "2.1.337",
            &["/Users/me/.local/bin/claude", "--resume", "x"]
        )));
        // The npm package runs as `node`, with the script second.
        assert!(looks_like_claude(&process(
            "node",
            &[
                "node",
                "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
            ]
        )));
        assert!(!looks_like_claude(&process("zsh", &["-zsh"])));
        assert!(!looks_like_claude(&process("cargo", &["cargo", "test"])));
    }

    fn session(id: &str, flags: &[&str]) -> AgentSession {
        AgentSession {
            session_id: id.to_string(),
            flags: strings(flags),
        }
    }

    /// A restored tab's shell comes up before the agent typed into it does.
    #[test]
    fn a_restored_session_outlasts_the_shell_before_the_agent_starts() {
        let mut watch = AgentSessionWatch {
            current: Some(session("one", &[])),
            ..Default::default()
        };
        assert!(!watch.observe(None, false, true));
        assert!(!watch.observe(None, false, true));
        assert_eq!(watch.current, Some(session("one", &[])));
    }

    #[test]
    fn an_agent_seen_and_then_gone_is_forgotten() {
        let mut watch = AgentSessionWatch::default();
        assert!(watch.observe(Some(session("one", &[])), true, true));
        assert!(
            !watch.observe(Some(session("one", &[])), true, true),
            "nothing new"
        );
        assert!(watch.observe(None, false, true));
        assert_eq!(watch.current, None);
        assert!(!watch.observe(None, false, true), "already forgotten");
    }

    /// Claude Code rewrites its per-process file as it runs; a read that finds
    /// no id while it is still in front must not forget the session.
    #[test]
    fn a_read_mid_write_while_claude_runs_keeps_the_session() {
        let mut watch = AgentSessionWatch::default();
        watch.observe(Some(session("one", &[])), true, true);
        assert!(!watch.observe(None, true, true));
        assert!(watch.awaiting_confirmation(), "a second look must follow");
        assert_eq!(watch.current, Some(session("one", &[])));
        assert!(!watch.observe(Some(session("one", &[])), true, true));
        assert!(!watch.awaiting_confirmation());
        assert!(
            !watch.observe(None, true, true),
            "a later mid-write read is forgiven too"
        );
        assert_eq!(watch.current, Some(session("one", &[])));
    }

    /// The process cache can go on describing an agent after it exits; a
    /// conversation closed on purpose must not come back after a restart.
    #[test]
    fn two_misses_in_a_row_are_the_agent_gone_even_if_it_still_looks_in_front() {
        let mut watch = AgentSessionWatch::default();
        watch.observe(Some(session("one", &[])), true, true);
        assert!(!watch.observe(None, true, true));
        assert!(watch.observe(None, true, true));
        assert_eq!(watch.current, None);
        assert!(!watch.awaiting_confirmation());
    }

    /// Claude Code with no per-process file yet, before any session was seen,
    /// settles after one follow-up look instead of being looked at forever.
    #[test]
    fn claude_without_a_session_file_settles() {
        let mut watch = AgentSessionWatch::default();
        assert!(!watch.observe(None, true, true));
        assert!(watch.awaiting_confirmation());
        assert!(!watch.observe(None, true, true));
        assert!(!watch.awaiting_confirmation());
    }

    /// A per-process file left by a crash names a pid the system can hand to
    /// any program later; a tab not running Claude Code must not take it.
    #[test]
    fn a_session_found_while_claude_is_not_in_front_is_not_taken() {
        let mut watch = AgentSessionWatch::default();
        assert!(!watch.observe(Some(session("stale", &[])), false, true));
        assert_eq!(watch.current, None);
    }

    /// `/clear` and `/resume` move a running agent to another session.
    #[test]
    fn a_new_session_in_the_same_agent_replaces_the_old() {
        let mut watch = AgentSessionWatch::default();
        watch.observe(Some(session("one", &["--model", "opus"])), true, true);
        assert!(watch.observe(Some(session("two", &[])), true, true));
        assert_eq!(watch.current, Some(session("two", &[])));
    }

    /// An agent restarted under the same session without its bypass switch is
    /// no longer bypassing, and must not come back after a restart as if it were.
    #[test]
    fn a_look_that_read_no_flags_drops_the_ones_held() {
        let mut watch = AgentSessionWatch::default();
        watch.observe(
            Some(session("one", &["--dangerously-skip-permissions"])),
            true,
            true,
        );
        assert!(watch.observe(Some(session("one", &[])), true, true));
        assert_eq!(watch.current, Some(session("one", &[])));
    }

    /// A look whose `argv` came back empty learned nothing about the flags.
    #[test]
    fn a_look_that_could_not_read_the_command_line_keeps_the_flags_held() {
        let mut watch = AgentSessionWatch::default();
        watch.observe(
            Some(session("one", &["--dangerously-skip-permissions"])),
            true,
            true,
        );
        assert!(!watch.observe(Some(session("one", &[])), true, false));
        assert_eq!(
            watch.current,
            Some(session("one", &["--dangerously-skip-permissions"]))
        );
        assert!(
            watch.observe(Some(session("two", &[])), true, false),
            "another session's flags are not this one's"
        );
        assert_eq!(watch.current, Some(session("two", &[])));
    }

    #[test]
    fn the_permission_and_model_flags_come_along() {
        assert_eq!(
            carried_flags(&strings(&[
                "claude",
                "--dangerously-skip-permissions",
                "--model",
                "opus",
                "--permission-mode=plan",
            ])),
            strings(&[
                "--dangerously-skip-permissions",
                "--model",
                "opus",
                "--permission-mode=plan",
            ])
        );
    }

    /// The session is the resume's to choose, and a prompt given at launch
    /// would be sent again if it came along.
    #[test]
    fn the_session_flags_and_the_prompt_stay_behind() {
        assert_eq!(
            carried_flags(&strings(&[
                "claude",
                "--resume",
                "52350b06-89c9-4d88-b65b-ccc7f914a079",
                "--continue",
                "--fork-session",
                "fix the bug",
            ])),
            Vec::<String>::new()
        );
    }

    /// A value is typed into a shell, so one that would need quoting is
    /// dropped together with its flag rather than typed as it is.
    #[test]
    fn a_value_that_is_not_plain_drops_its_flag() {
        assert_eq!(
            carried_flags(&strings(&[
                "claude",
                "--model",
                "opus; rm -rf ~",
                "--model"
            ])),
            Vec::<String>::new()
        );
        assert_eq!(
            carried_flags(&strings(&["claude", "--model=$(whoami)"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_session_with_a_transcript_resumes_with_its_flags() {
        let folder = tempfile::tempdir().unwrap();
        let (_config, provider) = transcript_for(folder.path(), &[user_line(folder.path())]);
        let id = "52350b06-89c9-4d88-b65b-ccc7f914a079";

        let resume = resume_command(&session(id, &["--dangerously-skip-permissions"]), &provider)
            .expect("a transcript on disk resumes");

        assert_eq!(resume.command.program, "claude");
        assert_eq!(
            resume.command.args,
            strings(&["--resume", id, "--dangerously-skip-permissions"])
        );
        assert_eq!(resume.command.cwd, folder.path());
        assert_eq!(
            resume.session,
            session(id, &["--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn a_session_whose_folder_is_gone_is_not_resumed() {
        let folder = tempfile::tempdir().unwrap();
        let gone = folder.path().join("gone");
        let (_config, provider) = transcript_for(&gone, &[user_line(&gone)]);
        assert!(
            resume_command(
                &session("52350b06-89c9-4d88-b65b-ccc7f914a079", &[]),
                &provider
            )
            .is_none()
        );
    }

    #[test]
    fn a_session_never_spoken_in_is_not_resumed() {
        let config = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(config.path().join("projects")).unwrap();
        let provider = ClaudeProvider::new(config.path().join("projects"));
        assert!(
            resume_command(
                &AgentSession {
                    session_id: "52350b06-89c9-4d88-b65b-ccc7f914a079".to_string(),
                    flags: Vec::new(),
                },
                &provider,
            )
            .is_none()
        );
    }

    fn transcript_for(
        cwd: &std::path::Path,
        lines: &[String],
    ) -> (tempfile::TempDir, ClaudeProvider) {
        let config = tempfile::tempdir().unwrap();
        let project = config
            .path()
            .join("projects")
            .join(claude_project_name(cwd));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("52350b06-89c9-4d88-b65b-ccc7f914a079.jsonl"),
            lines.join("\n"),
        )
        .unwrap();
        let provider = ClaudeProvider::new(config.path().join("projects"));
        (config, provider)
    }

    fn user_line(cwd: &std::path::Path) -> String {
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "hi"},
            "cwd": cwd,
        })
        .to_string()
    }

    fn mode_line(mode: &str) -> String {
        serde_json::json!({"type": "permission-mode", "permissionMode": mode}).to_string()
    }

    /// A bypass launch later switched to plan with Shift+Tab is in plan.
    #[test]
    fn the_mode_the_transcript_ended_in_overrides_the_launch_flags() {
        let folder = tempfile::tempdir().unwrap();
        let (_config, provider) = transcript_for(
            folder.path(),
            &[user_line(folder.path()), mode_line("plan")],
        );
        let resume = resume_command(
            &session(
                "52350b06-89c9-4d88-b65b-ccc7f914a079",
                &["--dangerously-skip-permissions", "--model", "opus"],
            ),
            &provider,
        )
        .expect("a transcript on disk resumes");
        assert_eq!(
            resume.command.args,
            strings(&[
                "--resume",
                "52350b06-89c9-4d88-b65b-ccc7f914a079",
                "--model",
                "opus",
                "--permission-mode",
                "plan",
            ])
        );
    }

    /// A bypass the transcript kept from an earlier run does not raise a launch
    /// that carried no bypass switch: it resumes in the CLI's default.
    #[test]
    fn a_transcripts_bypass_does_not_raise_a_launch_without_the_switch() {
        let folder = tempfile::tempdir().unwrap();
        let (_config, provider) = transcript_for(
            folder.path(),
            &[user_line(folder.path()), mode_line("bypassPermissions")],
        );
        let resume = resume_command(
            &session("52350b06-89c9-4d88-b65b-ccc7f914a079", &["--model", "opus"]),
            &provider,
        )
        .expect("a transcript on disk resumes");
        assert_eq!(
            resume.command.args,
            strings(&[
                "--resume",
                "52350b06-89c9-4d88-b65b-ccc7f914a079",
                "--model",
                "opus",
            ])
        );
    }

    /// `claude --resume` looks the session up under the folder it started in;
    /// the folder it ended in may hold no such session.
    #[test]
    fn the_resume_runs_where_the_session_started() {
        let started = tempfile::tempdir().unwrap();
        let moved_to = tempfile::tempdir().unwrap();
        let (_config, provider) = transcript_for(
            started.path(),
            &[user_line(started.path()), user_line(moved_to.path())],
        );
        let resume = resume_command(
            &session("52350b06-89c9-4d88-b65b-ccc7f914a079", &[]),
            &provider,
        )
        .expect("a transcript on disk resumes");
        assert_eq!(resume.command.cwd, started.path());
    }

    #[test]
    fn the_last_mode_decides_the_permission_switches() {
        let launched = strings(&[
            "--model",
            "opus",
            "--dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
            "--permission-mode",
            "acceptEdits",
            "--permission-mode=auto",
        ]);
        let kept = ["--model", "opus", "--allow-dangerously-skip-permissions"];
        let with = |extra: &[&str]| {
            let mut flags = strings(&kept);
            flags.extend(strings(extra));
            flags
        };

        assert_eq!(flags_for_last_mode(&launched, None), launched);
        assert_eq!(
            flags_for_last_mode(&launched, Some("bypassPermissions")),
            with(&["--dangerously-skip-permissions"])
        );
        assert_eq!(
            flags_for_last_mode(
                &strings(&[
                    "--allow-dangerously-skip-permissions",
                    "--permission-mode",
                    "plan"
                ]),
                Some("bypassPermissions")
            ),
            strings(&[
                "--allow-dangerously-skip-permissions",
                "--dangerously-skip-permissions"
            ]),
            "a bypass the launch let the user pick mid-session comes back"
        );
        assert_eq!(
            flags_for_last_mode(
                &strings(&["--model", "opus", "--permission-mode", "plan"]),
                Some("bypassPermissions")
            ),
            strings(&["--model", "opus"]),
            "a launch that could not bypass is not raised to one by its transcript"
        );
        assert_eq!(
            flags_for_last_mode(&[], Some("bypassPermissions")),
            Vec::<String>::new()
        );
        for mode in ["plan", "acceptEdits", "auto", "dontAsk", "manual"] {
            assert_eq!(
                flags_for_last_mode(&launched, Some(mode)),
                with(&["--permission-mode", mode]),
                "{mode}"
            );
        }
        assert_eq!(
            flags_for_last_mode(&launched, Some("default")),
            with(&[]),
            "a mode the CLI does not take drops the stale ones and adds none"
        );
    }
}
