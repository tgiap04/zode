//! The status line Zode gives a Claude tab: Claude hands it what it knows of the
//! session, and it keeps the last of that in the tab's own directory, where the
//! tab reads the plan limits. See `agent_status_line_launch` for which tabs get
//! one.

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    time::SystemTime,
};

use agent_usage::{MAX_STATUS_LINE_BYTES, SignIn};
use anyhow::Result;
use gpui::App;

use crate::agent_hooks::{AgentHooks, shell_path, shell_quote, status_line_launch::Launch};

/// The first Claude Code that puts its plan limits in what a status line is
/// handed.
const MIN_VERSION: (u64, u64, u64) = (2, 1, 80);

/// The last report, in the tab's directory.
const FILE_NAME: &str = "statusline";

/// Whether a CLI of this `version` takes Zode's status line. One whose version
/// cannot be told is taken for an old one.
pub(crate) fn takes_status_line(version: Result<(u64, u64, u64)>) -> bool {
    match version {
        Ok(version) => version >= MIN_VERSION,
        Err(error) => {
            log::debug!("no status line for Claude: {error:#}");
            false
        }
    }
}

/// Whether Claude Code would run the status line's command in a POSIX shell.
/// On Windows that is the Git Bash named by `CLAUDE_CODE_GIT_BASH_PATH`, here
/// `configured`, else the one installed; without either it falls back to
/// PowerShell, which cannot read the command.
pub(super) fn runs_posix_commands(
    operating_system: &str,
    configured: Option<&str>,
    installed: impl FnOnce() -> Option<String>,
) -> bool {
    if operating_system != "windows" {
        return true;
    }
    match configured.filter(|path| !path.is_empty()) {
        Some(path) => Path::new(path).is_file(),
        None => installed().is_some(),
    }
}

/// The `statusLine` entry of a tab whose directory is `directory`. The command
/// prints nothing, since Claude would show it under its prompt, and moves a
/// whole report into place, so that a reader never finds half of one.
pub(super) fn settings_entry(directory: &Path) -> serde_json::Value {
    let quoted = |name: &str| shell_quote(&shell_path(&directory.join(name)));
    let file = quoted(FILE_NAME);
    let written = quoted(&format!("{FILE_NAME}.tmp"));
    let command =
        format!("cat 2>/dev/null > {written} && mv -f {written} {file} 2>/dev/null || true");
    serde_json::json!({ "type": "command", "command": command })
}

/// One report, with whose it is as far as the tab's launch tells.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) contents: Vec<u8>,
    /// The home of the account the tab runs under.
    pub(crate) account_home: Option<PathBuf>,
    /// Who was signed in there when the tab was started.
    pub(crate) sign_in: Option<SignIn>,
}

/// What a tab's status line has reported, read as it changes.
pub(super) struct Reports {
    file: PathBuf,
    account_home: Option<PathBuf>,
    sign_in: Option<SignIn>,
    /// When the file last read was written, and how long it was.
    seen: Option<(SystemTime, u64)>,
}

impl Reports {
    pub(super) fn new(directory: &Path, launch: Launch) -> Self {
        Self {
            file: directory.join(FILE_NAME),
            account_home: launch.account_home,
            sign_in: launch.sign_in,
            seen: None,
        }
    }

    /// The report written since the last call.
    pub(super) fn take_new(&mut self) -> Option<Report> {
        match self.read_new() {
            Ok(contents) => Some(Report {
                contents: contents?,
                account_home: self.account_home.clone(),
                sign_in: self.sign_in.clone(),
            }),
            Err(error) => {
                log::debug!("reading Claude's status line failed: {error:#}");
                None
            }
        }
    }

    fn read_new(&mut self) -> Result<Option<Vec<u8>>> {
        let metadata = match std::fs::metadata(&self.file) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let written = (metadata.modified()?, metadata.len());
        if !metadata.is_file() || self.seen == Some(written) {
            return Ok(None);
        }
        self.seen = Some(written);
        let limit = MAX_STATUS_LINE_BYTES as u64;
        anyhow::ensure!(metadata.len() <= limit, "a report too large to be one");
        let mut report = Vec::new();
        std::fs::File::open(&self.file)?
            .take(limit)
            .read_to_end(&mut report)?;
        Ok(Some(report))
    }
}

/// Hands what the tab's status line last reported to the usage bar.
pub(crate) fn report(hooks: &mut AgentHooks, cx: &mut App) {
    if let Some(report) = hooks.take_status_line() {
        agent_usage::claude_status_line(
            hooks.directory(),
            &report.contents,
            report.account_home,
            report.sign_in.as_ref(),
            cx,
        );
    }
}
