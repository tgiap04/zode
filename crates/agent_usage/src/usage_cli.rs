//! Running another tool's program to read its quota: a deadline, a cap on what
//! it may print, no input, and no program of this machine in a test build.

use std::{
    borrow::Cow,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use agent_toolkit::accounts::{Provider, home_named};
use futures::{AsyncRead, AsyncReadExt as _};
use gpui::BackgroundExecutor;
use util::command::{Command, Stdio};
use zeroize::Zeroizing;

use crate::usage_parts::READS_THIS_MACHINE;

/// What is enough for either stream of most programs.
pub(crate) const OUTPUT_LIMIT: usize = 64 * 1024;
/// For one that prints a service's whole reply.
pub(crate) const REPLY_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Call {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<Cow<'static, str>>,
    pub(crate) env: Vec<(&'static str, OsString)>,
    pub(crate) deadline: Duration,
    /// The most either stream may hold.
    pub(crate) limit: usize,
}

/// What a program that ran to its end left. Not `Debug`: a keyring's tool
/// prints the secret.
pub(crate) struct Ran {
    /// `None` where a signal ended it.
    pub(crate) code: Option<i32>,
    pub(crate) stdout: Zeroizing<Vec<u8>>,
    pub(crate) stderr: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotRun {
    /// Not started, or lost while it ran.
    Failed,
    TimedOut,
    TooLarge,
}

/// The programs of this machine, or of a test.
#[derive(Clone, Default)]
pub(crate) struct Programs {
    #[cfg(test)]
    pub(crate) stand_in: Option<std::sync::Arc<crate::usage_test_cli::FakePrograms>>,
}

impl Programs {
    pub(crate) fn find(&self, name: &str) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.find(name);
        }
        if !READS_THIS_MACHINE {
            return None;
        }
        find_program(name)
    }

    pub(crate) async fn run(
        &self,
        executor: &BackgroundExecutor,
        call: Call,
    ) -> Result<Ran, NotRun> {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.run(call);
        }
        if !READS_THIS_MACHINE {
            return Err(NotRun::Failed);
        }
        run(executor, &call, &neutral_folder()).await
    }
}

/// The program `name` of this machine, from a folder of the path that is the
/// same wherever Zode was started. Blocking.
pub fn find_program(name: &str) -> Option<PathBuf> {
    if !READS_THIS_MACHINE {
        return None;
    }
    first_absolute(which::which_all(name).ok()?)
}

/// `program`, to be started from a folder of Zode's own. Every program run for
/// usage or an account goes through here: Zode's current folder can be a
/// cloned project, whose files must have no say in it.
pub(crate) fn neutral_command(program: &Path) -> Command {
    command_in(program, &neutral_folder())
}

fn neutral_folder() -> PathBuf {
    let folder = paths::temp_dir().join("usage-probe");
    // Without the folder the program does not start, which the caller reports.
    if let Err(error) = std::fs::create_dir_all(&folder) {
        log::warn!("agent usage: no folder to run programs in: {error}");
    }
    folder
}

fn command_in(program: &Path, folder: &Path) -> Command {
    let mut command = util::command::new_command(program);
    command.current_dir(folder);
    // `cmd`, which runs npm's shims, looks for the `node` they start in the
    // current folder first unless told not to.
    if cfg!(windows) {
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
    // Zode does not go by a relative home, and the program, which runs in
    // another folder, would take it for yet another place.
    for provider in Provider::ALL {
        let variable = provider.home_variable();
        if std::env::var_os(variable).and_then(home_named).is_none() {
            command.env_remove(variable);
        }
    }
    command
}

/// The first of `found` that is the same program from every folder: one found
/// through a relative entry of the path would be started from another folder
/// than it was found from.
fn first_absolute(mut found: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    found.find(|program| program.is_absolute())
}

/// Runs `call` in `folder`, and gives it up at its deadline.
pub(crate) async fn run(
    executor: &BackgroundExecutor,
    call: &Call,
    folder: &Path,
) -> Result<Ran, NotRun> {
    let mut command = command_in(&call.program, folder);
    command
        .args(call.args.iter().map(AsRef::<str>::as_ref))
        .envs(call.env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| NotRun::Failed)?;
    // A CLI installed by npm is a script that starts the real one, which would
    // outlive it.
    #[cfg(windows)]
    let tree = project::agent_print_mode::JobObject::holding(&child)
        .inspect_err(|error| log::debug!("agent usage: a program has no job object: {error:#}"))
        .ok();
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(NotRun::Failed);
    };
    let finished = async {
        let (stdout, stderr) =
            futures::try_join!(capped(stdout, call.limit), capped(stderr, call.limit))?;
        let status = child.status().await.map_err(|_| NotRun::Failed)?;
        Ok(Ran {
            code: status.code(),
            stdout,
            stderr: stderr.to_vec(),
        })
    };
    let deadline = async {
        executor.timer(call.deadline).await;
        Err(NotRun::TimedOut)
    };
    let outcome = smol::future::or(finished, deadline).await;
    if outcome.is_err() {
        if let Err(error) = child.kill() {
            log::debug!("agent usage: a program could not be stopped: {error}");
        }
        if let Err(error) = child.status().await {
            log::debug!("agent usage: a stopped program was lost: {error}");
        }
    }
    // What a program that ended well left running is its own business.
    #[cfg(windows)]
    if outcome.is_ok()
        && let Some(Err(error)) = tree.map(|tree| tree.release())
    {
        log::debug!("agent usage: a job object could not be released: {error:#}");
    }
    outcome
}

/// All `stream` holds, up to the cap. Past it the rest is read and dropped, so
/// that the program is not cut off at its work.
async fn capped(
    mut stream: impl AsyncRead + Unpin,
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>, NotRun> {
    let mut held = Zeroizing::new(Vec::new());
    (&mut stream)
        .take(limit as u64 + 1)
        .read_to_end(&mut held)
        .await
        .map_err(|_| NotRun::Failed)?;
    if held.len() > limit {
        futures::io::copy(stream, &mut futures::io::sink())
            .await
            .map_err(|_| NotRun::Failed)?;
        return Err(NotRun::TooLarge);
    }
    Ok(held)
}

/// `text` without the terminal's colour sequences.
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(next) = chars.next() {
        if next != '\u{1b}' {
            plain.push(next);
        } else if chars.next_if_eq(&'[').is_some() {
            for end in chars.by_ref() {
                if ('@'..='~').contains(&end) {
                    break;
                }
            }
        }
    }
    plain
}

#[cfg(test)]
#[path = "usage_cli_tests.rs"]
mod tests;
