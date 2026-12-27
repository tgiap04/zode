//! Muse's subscription allowance, read with `muse usage --json`: no model turn,
//! and no update, sign-in or install started by the launcher.
//!
//! Whose allowance it is cannot be told: Muse names no account, and where it
//! keeps its sign-in is not known to Zode. Numbers are held under a failure as if
//! nobody else had signed in meanwhile.

use i18n::{mark, tr_message};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use futures::{FutureExt as _, future::BoxFuture};
use util::paths::SanitizedPath;

use crate::{
    Failure, FailureKind, Outcome, muse_reply,
    usage_agents::Reach,
    usage_cli::{Call, NotRun, Programs, Ran},
    usage_machine::Handed,
    zcode_credentials::read_capped,
};

const VERSION_LIMIT: usize = 256;
const HELP_DEADLINE: Duration = Duration::from_secs(2);
const USAGE_DEADLINE: Duration = Duration::from_secs(6);

/// A launcher as it was when its help was read.
#[derive(Clone, PartialEq)]
struct Stamp {
    launcher: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
}

/// Whether the help of an install with no version file listed `usage`.
#[derive(Clone, Default)]
pub(crate) struct Memory(Arc<Mutex<Option<(Stamp, bool)>>>);

/// How one call of `muse` is made.
struct Muse<'a> {
    program: PathBuf,
    programs: &'a Programs,
    executor: &'a gpui::BackgroundExecutor,
}

impl Muse<'_> {
    async fn run(&self, args: &[&'static str], deadline: Duration) -> Result<Ran, NotRun> {
        let off = |name: &'static str, value: &str| (name, OsString::from(value));
        let call = Call {
            program: self.program.clone(),
            args: args.iter().copied().map(Into::into).collect(),
            env: vec![
                off("MUSE_NO_AUTO_UPDATE", "1"),
                off("MUSE_LOGIN", "0"),
                off("MUSE_LAUNCHER_INSTALL", "0"),
            ],
            deadline,
            limit: crate::usage_cli::OUTPUT_LIMIT,
        };
        self.programs.run(self.executor, call).await
    }
}

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move {
        match read(&reach, &handed).await {
            Ok(outcome) => outcome,
            Err(failure) => Outcome::Keep(failure),
        }
    }
    .boxed()
}

fn failure(kind: FailureKind, why: &str) -> Failure {
    Failure::new(kind, tr_message!("Muse usage is unavailable. {why}", why))
}

fn not_started() -> Failure {
    failure(
        FailureKind::CliUnavailable,
        mark("The Muse CLI could not be started."),
    )
}

fn unrecognized() -> Failure {
    failure(
        FailureKind::Parse,
        mark("The Muse CLI returned an unrecognized usage response."),
    )
}

fn version_of(file: &Path) -> Option<String> {
    let content = read_capped(file, VERSION_LIMIT).ok()?;
    let version = std::str::from_utf8(&content).ok()?.trim().to_string();
    muse_reply::release(&version).map(|_| version)
}

fn is_executable(file: &Path) -> bool {
    let Ok(file) = std::fs::metadata(file) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.is_file() && file.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        file.is_file()
    }
}

/// `Outcome::Absent` for a `muse` that is not there, cannot tell its usage or
/// is signed in to nothing with an allowance.
async fn read(reach: &Reach, handed: &Handed) -> Result<Outcome, Failure> {
    let programs = &handed.machine.programs;
    let Some(command) = programs.find("muse") else {
        return Ok(Outcome::Absent);
    };
    // The launcher follows its own links to find where it is installed.
    let launcher = std::fs::canonicalize(&command).map_or_else(
        |_| command.clone(),
        |path| SanitizedPath::new(&path).as_path().to_path_buf(),
    );
    let folder = launcher.parent().unwrap_or(Path::new("."));
    let version_file = folder.join(".muse-version");
    let version = version_of(&version_file);
    let mut muse = Muse {
        program: command.clone(),
        programs,
        executor: &reach.executor,
    };

    match version.as_deref().and_then(muse_reply::release) {
        Some(release) if muse_reply::has_usage_command(release) => {
            // The build itself skips the launcher's update and sign-in.
            let build = folder.join(format!(
                "muse-bin-{}",
                version.as_deref().unwrap_or_default()
            ));
            if is_executable(&build) {
                muse.program = build;
            }
        }
        Some(_) => return Ok(Outcome::Absent),
        None => {
            if !lists_usage(&muse, &launcher, &handed.memory.muse).await? {
                return Ok(Outcome::Absent);
            }
        }
    }

    let ran = muse.run(&["usage", "--json"], USAGE_DEADLINE).await;
    if matches!(ran, Err(NotRun::Failed)) {
        return Err(not_started());
    }
    // Another build may have answered than the one that was checked.
    if version.is_some() && version_of(&version_file) != version {
        return Err(failure(
            FailureKind::UsageUnavailable,
            mark("Muse updated during the refresh."),
        ));
    }
    let ran = match ran {
        Ok(ran) => ran,
        Err(NotRun::TooLarge) => return Err(unrecognized()),
        Err(NotRun::TimedOut | NotRun::Failed) => {
            return Err(failure(
                FailureKind::UsageUnavailable,
                mark("The Muse CLI did not answer in time."),
            ));
        }
    };
    if ran.code != Some(0) {
        let said = format!(
            "{}\n{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        return if muse_reply::says_signed_out(&said) {
            Ok(Outcome::Absent)
        } else {
            Err(failure(
                FailureKind::Server,
                mark("The Muse allowance request failed."),
            ))
        };
    }
    let reading = muse_reply::reading(&ran.stdout).map_err(|()| unrecognized())?;
    Ok(reading.map_or(Outcome::Absent, Outcome::Windows))
}

/// Asks `muse --help`, once for each state of the launcher.
async fn lists_usage(muse: &Muse<'_>, launcher: &Path, memory: &Memory) -> Result<bool, Failure> {
    let stamp = std::fs::metadata(launcher).ok().map(|file| Stamp {
        launcher: launcher.to_path_buf(),
        modified: file.modified().ok(),
        size: file.len(),
    });
    let held = memory
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some((read, lists)) = held
        && Some(&read) == stamp.as_ref()
    {
        return Ok(lists);
    }
    let unanswered = || {
        failure(
            FailureKind::UsageUnavailable,
            mark("The Muse CLI did not answer `muse --help`."),
        )
    };
    let help = muse
        .run(&["--help"], HELP_DEADLINE)
        .await
        .map_err(|not_run| match not_run {
            NotRun::Failed => not_started(),
            NotRun::TimedOut | NotRun::TooLarge => unanswered(),
        })?;
    if help.code != Some(0) {
        return Err(unanswered());
    }
    let lists = muse_reply::help_lists_usage(&String::from_utf8_lossy(&help.stdout));
    if let Some(stamp) = stamp {
        *memory.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((stamp, lists));
    }
    Ok(lists)
}

#[cfg(test)]
#[path = "muse_tests.rs"]
mod tests;
