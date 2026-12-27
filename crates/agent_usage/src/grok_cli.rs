//! Asking the `grok` program: what it can do, what it says of its own usage,
//! and a command that has it renew a lapsed sign-in.

use i18n::mark;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use gpui::BackgroundExecutor;
use sha2::{Digest as _, Sha256};

use crate::{
    Failure, FailureKind, Outcome, grok_billing,
    usage_cli::{Call, NotRun, Programs, Ran, strip_ansi},
};

const HELP_DEADLINE: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(8);
/// How long a `grok` that was not found is not looked for, and one token is not
/// renewed again.
const COOLDOWN: Duration = Duration::from_secs(5 * 60);
const COOLDOWNS_KEPT: usize = 16;

#[derive(Clone, Copy)]
pub(crate) struct Capabilities {
    usage: bool,
    sessions: bool,
}

/// A program file as it was when its help was read.
#[derive(PartialEq)]
struct Stamp {
    program: PathBuf,
    modified: SystemTime,
    size: u64,
}

impl Stamp {
    fn of(program: &Path) -> Option<Self> {
        let file = std::fs::metadata(program).ok()?;
        Some(Self {
            program: program.to_path_buf(),
            modified: file.modified().ok()?,
            size: file.len(),
        })
    }
}

#[derive(Default)]
struct Held {
    missing_until: Option<Instant>,
    help: Option<(Stamp, Capabilities)>,
    /// Tokens `grok` was lately asked to renew, by hash, oldest first.
    renewed: Vec<([u8; 32], Instant)>,
}

#[derive(Clone, Default)]
pub(crate) struct Memory(Arc<Mutex<Held>>);

impl Memory {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The `grok` found on this machine, and the folder it is told to use.
pub(crate) struct Grok<'a> {
    pub(crate) program: PathBuf,
    pub(crate) home: &'a Path,
    pub(crate) programs: &'a Programs,
    pub(crate) executor: &'a BackgroundExecutor,
    pub(crate) memory: &'a Memory,
}

/// Where `grok` is, looked for at most every few minutes while it is absent.
pub(crate) fn find(programs: &Programs, memory: &Memory, now: Instant) -> Option<PathBuf> {
    if memory.held().missing_until.is_some_and(|until| now < until) {
        return None;
    }
    let program = programs.find("grok");
    memory.held().missing_until = program.is_none().then(|| now + COOLDOWN);
    program
}

impl Grok<'_> {
    async fn run(&self, args: &[&'static str], deadline: Duration) -> Result<Ran, NotRun> {
        let call = Call {
            program: self.program.clone(),
            args: args.iter().copied().map(Into::into).collect(),
            env: vec![("GROK_HOME", OsString::from(self.home))],
            deadline,
            limit: crate::usage_cli::OUTPUT_LIMIT,
        };
        self.programs.run(self.executor, call).await
    }

    /// What `grok --help` lists, `None` where it did not answer.
    async fn capabilities(&self) -> Option<Capabilities> {
        let stamp = Stamp::of(&self.program);
        if let Some((read, capabilities)) = &self.memory.held().help
            && Some(read) == stamp.as_ref()
        {
            return Some(*capabilities);
        }
        let help = self.run(&["--help"], HELP_DEADLINE).await.ok()?;
        if help.code != Some(0) {
            return None;
        }
        let mut text = String::from_utf8_lossy(&help.stdout).into_owned();
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&help.stderr));
        let capabilities = Capabilities {
            usage: lists_command(&text, "usage"),
            sessions: lists_command(&text, "sessions"),
        };
        self.memory.held().help = stamp.map(|stamp| (stamp, capabilities));
        Some(capabilities)
    }

    /// What `grok usage --json` says, `None` where this `grok` has no such
    /// command.
    pub(crate) async fn usage(&self) -> Option<Outcome> {
        let failed = |message: &'static str| {
            Some(Outcome::Keep(Failure::new(FailureKind::Unknown, message)))
        };
        let Some(capabilities) = self.capabilities().await else {
            return failed(mark("Grok CLI capability check failed"));
        };
        if !capabilities.usage {
            return None;
        }
        let ran = match self.run(&["usage", "--json"], DEADLINE).await {
            Ok(ran) => ran,
            Err(NotRun::TimedOut) => return failed(mark("Grok usage request timed out")),
            Err(NotRun::Failed | NotRun::TooLarge) => {
                return failed(mark("Grok usage request failed"));
            }
        };
        if ran.code != Some(0) {
            if refuses_command(&ran.stderr) {
                if let Some((_, capabilities)) = &mut self.memory.held().help {
                    capabilities.usage = false;
                }
                return None;
            }
            return failed(mark("Grok usage request failed"));
        }
        match grok_billing::cli_reading(&ran.stdout) {
            Some(reading) => Some(Outcome::Windows(reading)),
            None => failed(mark("Grok usage response could not be parsed")),
        }
    }

    /// Has `grok` renew `token` by listing its sessions, at most once in a
    /// while. Returns whether it ran to its end.
    pub(crate) async fn renew(&self, token: &str) -> bool {
        let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let now = self.executor.now();
        let lately = |held: &Held| {
            held.renewed
                .iter()
                .any(|(renewed, until)| *renewed == hash && now < *until)
        };
        if lately(&self.memory.held()) {
            return false;
        }
        if !self
            .capabilities()
            .await
            .is_some_and(|capabilities| capabilities.sessions)
        {
            return false;
        }
        let ran = self.run(&["sessions", "list"], DEADLINE).await;
        let mut held = self.memory.held();
        held.renewed
            .retain(|(renewed, until)| *renewed != hash && now < *until);
        if held.renewed.len() >= COOLDOWNS_KEPT {
            held.renewed.remove(0);
        }
        held.renewed.push((hash, now + COOLDOWN));
        ran.is_ok()
    }
}

/// Whether the help names `command` among its commands, or, with no such
/// heading, on an indented line.
fn lists_command(help: &str, command: &str) -> bool {
    let help = strip_ansi(help);
    let is_command = |line: &str| line.split_whitespace().next() == Some(command);
    let indented = |line: &str| line.starts_with([' ', '\t']);
    let mut in_commands = false;
    let mut headed = false;
    for line in help.lines() {
        if line.trim().eq_ignore_ascii_case("commands:") {
            in_commands = true;
            headed = true;
        } else if in_commands {
            if !line.is_empty() && !indented(line) {
                in_commands = false;
            } else if is_command(line) {
                return true;
            }
        }
    }
    !headed && help.lines().any(|line| indented(line) && is_command(line))
}

/// Whether what it wrote says it knows no such command.
fn refuses_command(stderr: &[u8]) -> bool {
    let said = String::from_utf8_lossy(stderr).to_lowercase();
    ["unknown", "unrecognized"].iter().any(|how| {
        ["command", "subcommand", "flag", "option", "argument"]
            .iter()
            .any(|what| said.contains(&format!("{how} {what}")))
    })
}
