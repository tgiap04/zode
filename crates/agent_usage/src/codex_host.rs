//! A remote host's Codex home: what is run there for the app-server and for
//! the sign-in.

use std::{sync::Arc, time::Duration};

use gpui::BackgroundExecutor;
use util::command::{Command, CommandHost, Stdio};
use zeroize::Zeroizing;

use crate::codex_auth::read_bounded;

/// How long a host gets to run one of the scripts, waking its distro included.
const HOST_TIMEOUT: Duration = Duration::from_secs(10);

/// Constant, with nothing spliced in: the home reaches them as a variable.
///
/// With no sign-in file it exits [`NO_FILE_EXIT`] after printing the config,
/// which says where else the sign-in may be. `-e` is false behind a folder
/// that cannot be entered, so the nearest one that is there is asked first.
pub(crate) const HOST_PRESENCE_SCRIPT: &str = "home=\"${CODEX_HOME:-$HOME/.codex}\"; \
     [ -e \"$home/auth.json\" ] && exit 0; folder=$home; \
     while [ ! -e \"$folder\" ] && [ \"$folder\" != / ] && [ \"$folder\" != . ]; \
     do folder=$(dirname -- \"$folder\"); done; \
     [ -d \"$folder\" ] && [ ! -x \"$folder\" ] && exit 4; \
     [ ! -f \"$home/config.toml\" ] || cat -- \"$home/config.toml\" || exit 4; exit 3";
pub(crate) const HOST_READ_SCRIPT: &str = "file=\"${CODEX_HOME:-$HOME/.codex}/auth.json\"; \
     [ -e \"$file\" ] || exit 3; exec cat -- \"$file\"";
pub(crate) const NO_FILE_EXIT: i32 = 3;
/// The home is there and cannot be looked into.
pub(crate) const NO_ENTRY_EXIT: i32 = 4;

/// A host with its `CODEX_HOME` as it was asked once, so that the app-server
/// and the sign-in are of one home.
#[derive(Clone)]
pub(crate) struct HostHome {
    host: Arc<dyn CommandHost>,
    codex_home: Option<String>,
    /// How the host is reached, which tells two of one name apart.
    connection: String,
}

/// Why a script gave nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotRun {
    TimedOut,
    /// It could not be started or waited for, as on a host that is not
    /// connected.
    Failed,
}

impl HostHome {
    pub(crate) fn of(host: Arc<dyn CommandHost>) -> Self {
        let codex_home = host
            .environment_variable("CODEX_HOME")
            .filter(|home| !home.trim().is_empty());
        let connection = host.remote_name().unwrap_or_default();
        Self {
            host,
            codex_home,
            connection,
        }
    }

    /// Reached over `connection`.
    pub(crate) fn over(self, connection: &str) -> Self {
        Self {
            connection: connection.to_string(),
            ..self
        }
    }

    /// Which home this is, apart from any on this machine or another host.
    pub(crate) fn key(&self) -> String {
        format!(
            "host://{}/{}",
            self.connection,
            self.codex_home.as_deref().unwrap_or_default()
        )
    }

    /// `program` run on the host with its Codex home.
    pub(crate) fn command(&self, program: &str, args: &[&str]) -> anyhow::Result<Command> {
        let env: Vec<(&str, &str)> = self
            .codex_home
            .as_deref()
            .map(|home| ("CODEX_HOME", home))
            .into_iter()
            .collect();
        self.host.command(program, args, &env, None)
    }

    /// Runs `script` and returns how it exited and what it printed.
    pub(crate) async fn run(
        &self,
        script: &str,
        executor: &BackgroundExecutor,
    ) -> Result<(Option<i32>, Option<Zeroizing<Vec<u8>>>), NotRun> {
        let run = async {
            let mut child = self
                .command("sh", &["-c", script])
                .and_then(|mut command| {
                    Ok(command
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .kill_on_drop(true)
                        .spawn()?)
                })
                .map_err(|error| {
                    log::warn!("codex usage: the sign-in on the project's host: {error:#}");
                    NotRun::Failed
                })?;
            let contents = match child.stdout.take() {
                Some(stdout) => read_bounded(stdout).await,
                None => None,
            };
            if contents.is_none()
                && let Err(error) = child.kill()
            {
                log::debug!("codex usage: could not stop the sign-in read: {error}");
            }
            let status = child.status().await.map_err(|error| {
                log::warn!("codex usage: the sign-in read was lost: {error}");
                NotRun::Failed
            })?;
            Ok((status.code(), contents))
        };
        let deadline = async {
            executor.timer(HOST_TIMEOUT).await;
            log::warn!("codex usage: the project's host did not answer about the sign-in in time");
            Err(NotRun::TimedOut)
        };
        smol::future::or(run, deadline).await
    }
}
