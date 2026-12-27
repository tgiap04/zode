//! Git for a paired device, in processes that can be ended.
//!
//! The repository's own calls wait for git however long it takes, and leave it
//! running when nobody waits any more. A hook that waits for something, or a
//! server that says nothing, would hold up every other git job of the folder
//! until Zode is restarted, with nobody at the computer to see why.

use std::{
    path::{Path, PathBuf},
    process::{ExitStatus, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use futures::{
    AsyncRead, AsyncReadExt as _, FutureExt as _,
    channel::oneshot,
    future::{FusedFuture as _, Shared, join, select},
};
use git::repository::{AskPassDelegate, AskPassSession};
use gpui::{AsyncApp, Entity};
use parking_lot::Mutex;
use project::{
    Project,
    git_store::{Repository, RepositoryState},
};
use remote_relay_protocol::workspace_error;
use task::Shell;
use util::command::Stdio;

use crate::{file_browse::BrowseError, workspace_changes::refused};

/// How long git has to tidy up its lock files once it is asked to end.
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(2);
/// How long output is still read once git has exited: what a hook left running
/// can hold the pipes open for good.
const EXIT_GRACE: Duration = Duration::from_secs(1);
/// The most of what git and its hooks say that is kept: the end of it.
const MAX_SAID_BYTES: usize = 64 * 1024;

#[cfg(target_os = "macos")]
use util::command::{Child as GitChild, Command as GitCommand};

#[cfg(not(target_os = "macos"))]
use smol::process::{Child as GitChild, Command as GitCommand};

/// A command in a process group of its own, so that ending the group ends the
/// hooks and the connections git started too.
#[cfg(target_os = "macos")]
fn command(binary: &Path) -> GitCommand {
    // The app's own command, where waiting for a child through smol can miss
    // its exit.
    let mut command = util::command::new_command(binary);
    command.own_process_group();
    command
}

#[cfg(not(target_os = "macos"))]
fn command(binary: &Path) -> GitCommand {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut command = util::command::new_std_command(binary);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.into()
}

/// Git in the folder of one repository, found and run as that folder's
/// environment says.
#[derive(Clone)]
pub(crate) struct Git {
    binary: PathBuf,
    directory: Arc<Path>,
    environment: Arc<Vec<(String, String)>>,
}

impl Git {
    pub(crate) async fn of(
        project: &Entity<Project>,
        repository: &Entity<Repository>,
        cx: &mut AsyncApp,
    ) -> Self {
        let directory = repository.read_with(cx, |repository, _| {
            repository.work_directory_abs_path.clone()
        });
        let environment = project.update(cx, |project, cx| {
            project.environment().update(cx, |environment, cx| {
                environment.local_directory_environment(&Shell::System, directory.clone(), cx)
            })
        });
        let environment: Vec<_> = environment.await.into_iter().flatten().collect();
        let name = format!("git{}", std::env::consts::EXE_SUFFIX);
        let binary = environment
            .iter()
            .find(|(variable, _)| variable == "PATH")
            .and_then(|(_, folders)| {
                std::env::split_paths(folders)
                    .map(|folder| folder.join(&name))
                    .find(|binary| binary.is_file())
            })
            .unwrap_or_else(|| PathBuf::from("git"));
        Self {
            binary,
            directory,
            environment: Arc::new(environment),
        }
    }

    fn command(&self) -> GitCommand {
        let mut command = command(&self.binary);
        command
            .current_dir(&self.directory)
            .args(["-c", "core.fsmonitor=false"])
            .args(["--no-optional-locks", "--no-pager"])
            .envs(self.environment.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    /// Runs git to read something, which starts nothing the repository names:
    /// a folder nobody trusts is looked at too.
    pub(crate) async fn look(&self, args: &[&str]) -> Result<Output> {
        let child = self
            .command()
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .spawn()
            .context("could not start git")?;
        // On an executor whose tasks keep one waker: smol wakes a pipe's old
        // waker whenever it is polled with another, and the app's would spin.
        Ok(smol::spawn(child.output()).await?)
    }

    /// What git printed, if it was content.
    pub(crate) async fn read(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = self.look(args).await?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    }

    /// Does `work` in its turn among the repository's git jobs. Git is ended
    /// when the future this gives is dropped, which is how a write is stopped,
    /// and `work` never starts if that was before its turn.
    pub(crate) async fn in_turn<Work>(
        self,
        repository: &Entity<Repository>,
        name: &'static str,
        cx: &mut AsyncApp,
        work: impl FnOnce(Writing) -> Work + 'static,
    ) -> Result<(), BrowseError>
    where
        Work: Future<Output = Result<(), BrowseError>> + 'static,
    {
        let (askpass, delegate) = RefusingAskPass::new(cx);
        let session = AskPassSession::new(cx.background_executor().clone(), delegate)
            .await
            .map_err(|error| refused(&error))?;
        let (_stop, stopped) = oneshot::channel();
        let stopped = stopped.shared();
        let done = repository.update(cx, |repository, _| {
            repository.send_job(Some(name.into()), move |repository, cx| async move {
                let writing = Writing {
                    git: self,
                    repository,
                    cx,
                    askpass,
                    session,
                    stopped,
                };
                writing.go_on()?;
                work(writing).await
            })
        });
        done.await
            .unwrap_or_else(|_| Err(refused(&anyhow::anyhow!("git was stopped"))))
    }
}

/// Git at its turn to change something.
pub(crate) struct Writing {
    pub(crate) git: Git,
    pub(crate) repository: RepositoryState,
    pub(crate) cx: AsyncApp,
    askpass: RefusingAskPass,
    session: AskPassSession,
    stopped: Shared<oneshot::Receiver<()>>,
}

impl Writing {
    /// Refuses once the write was stopped, for work of several steps.
    pub(crate) fn go_on(&self) -> Result<(), BrowseError> {
        match self.stopped.clone().now_or_never() {
            Some(_) => Err(refused(&anyhow::anyhow!("git was stopped"))),
            None => Ok(()),
        }
    }

    /// Started from the thread this is called on, the app's: credential
    /// helpers and some hooks do not work when git is started from another.
    pub(crate) async fn run(&self, args: &[&str]) -> Result<(), BrowseError> {
        let mut command = self.git.command();
        // Somebody's own helper may know the answer without asking anyone.
        if !self
            .git
            .environment
            .iter()
            .any(|(variable, _)| variable == "GIT_ASKPASS")
        {
            command
                .env("GIT_ASKPASS", self.session.script_path())
                .env("SSH_ASKPASS", self.session.script_path())
                .env("SSH_ASKPASS_REQUIRE", "force");
        }
        let stopped = self.stopped.clone();
        let asked = self.askpass.asked.clone();
        let stop = async move {
            select(stopped, asked).await;
        };
        let finished = match command.args(args).spawn() {
            Ok(child) => smol::spawn(finish(child, stop)).await,
            Err(error) => Err(error).context("could not start git"),
        };
        finished
            .and_then(|finished| {
                let said = match finished.stderr.trim_ascii() {
                    [] => &finished.stdout,
                    _ => &finished.stderr,
                };
                ensure!(
                    finished.status.success(),
                    "{}",
                    String::from_utf8_lossy(said)
                );
                Ok(())
            })
            .map_err(|error| self.askpass.explain(error))
    }
}

/// Answers nothing git asks, and says that it asked.
pub(crate) struct RefusingAskPass {
    has_asked: Arc<AtomicBool>,
    asked: Shared<oneshot::Receiver<()>>,
}

impl RefusingAskPass {
    pub(crate) fn new(cx: &mut AsyncApp) -> (Self, AskPassDelegate) {
        let has_asked = Arc::new(AtomicBool::new(false));
        let (tell, asked) = oneshot::channel();
        let delegate = AskPassDelegate::new(cx, {
            let has_asked = has_asked.clone();
            let tell = Mutex::new(Some(tell));
            move |_prompt, answer, _| {
                has_asked.store(true, Ordering::SeqCst);
                if let Some(tell) = tell.lock().take() {
                    // Git may have ended meanwhile.
                    tell.send(()).ok();
                }
                // Dropping it is how a prompt is cancelled.
                drop(answer);
            }
        });
        let asked = asked.shared();
        (Self { has_asked, asked }, delegate)
    }

    pub(crate) fn explain(&self, error: anyhow::Error) -> BrowseError {
        if self.has_asked.load(Ordering::SeqCst) {
            BrowseError::new(
                workspace_error::NEEDS_COMPUTER,
                "Git asked for a passphrase or a sign-in. Do this on the computer.",
            )
        } else {
            refused(&error)
        }
    }
}

struct Finished {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Waits for `child`, or ends it and everything it started once `stop` is over.
#[allow(
    clippy::disallowed_methods,
    reason = "waits for a real process, which a test's clock knows nothing of"
)]
async fn finish(mut child: GitChild, stop: impl Future<Output = ()>) -> Result<Finished> {
    let mut group = Group::of(&child);
    let stdout = child.stdout.take().context("git has no output to read")?;
    let stderr = child.stderr.take().context("git has no errors to read")?;
    let (mut stdout_said, mut stderr_said) = (Vec::new(), Vec::new());
    let status = {
        let reading = join(
            read_tail(stdout, &mut stdout_said),
            read_tail(stderr, &mut stderr_said),
        )
        .fuse();
        let exited = child.status().fuse();
        let stop = stop.fuse();
        futures::pin_mut!(reading, exited, stop);
        let status = loop {
            futures::select_biased! {
                status = exited => break status.context("could not wait for git")?,
                () = stop => {
                    group.ask_to_end();
                    #[cfg(unix)]
                    select(&mut exited, smol::Timer::after(STOP_GRACE)).await;
                    bail!("git was stopped");
                }
                _ = reading => {}
            }
        };
        group.leave_running();
        if !reading.is_terminated() {
            select(reading, smol::Timer::after(EXIT_GRACE)).await;
        }
        status
    };
    Ok(Finished {
        status,
        stdout: stdout_said,
        stderr: stderr_said,
    })
}

/// Reads `reader` to its end, keeping about the last [`MAX_SAID_BYTES`].
async fn read_tail(mut reader: impl AsyncRead + Unpin, said: &mut Vec<u8>) {
    let mut chunk = [0; 8 * 1024];
    while let Ok(read @ 1..) = reader.read(&mut chunk).await {
        said.extend_from_slice(chunk.get(..read).unwrap_or_default());
        if said.len() > MAX_SAID_BYTES * 2 {
            said.drain(..said.len() - MAX_SAID_BYTES);
        }
    }
}

/// Git and everything it started, ended when this is dropped before git was
/// done.
struct Group {
    #[cfg(unix)]
    id: Option<libc::pid_t>,
    /// Windows has no process groups to signal; what a process in a job starts
    /// is in the job too.
    #[cfg(windows)]
    job: Option<project::agent_print_mode::JobObject>,
}

#[cfg(unix)]
impl Group {
    fn of(child: &GitChild) -> Self {
        Self {
            id: libc::pid_t::try_from(child.id()).ok(),
        }
    }

    fn signal(&self, signal: libc::c_int) {
        if let Some(id) = self.id {
            // SAFETY: `killpg` takes plain integers; a group that has gone
            // answers ESRCH, which is the outcome wanted.
            unsafe {
                libc::killpg(id, signal);
            }
        }
    }

    /// Git removes its lock files when it is asked, and not when it is killed.
    fn ask_to_end(&mut self) {
        self.signal(libc::SIGTERM);
    }

    fn leave_running(&mut self) {
        self.id = None;
    }
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

#[cfg(windows)]
impl Group {
    fn of(child: &GitChild) -> Self {
        use util::ResultExt as _;
        // Without the job only git itself is ended.
        Self {
            job: project::agent_print_mode::JobObject::holding(child).log_err(),
        }
    }

    fn ask_to_end(&mut self) {
        self.job = None;
    }

    fn leave_running(&mut self) {
        use util::ResultExt as _;
        if let Some(job) = self.job.take() {
            job.release().log_err();
        }
    }
}
