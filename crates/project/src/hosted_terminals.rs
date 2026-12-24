//! Terminals whose process the agent host runs, so that it goes on when the app
//! is quit. See the `agent_host` crate.

use std::{path::PathBuf, process::ExitStatus, sync::Arc};

use agent_host::{Attached, FromHost, Launch, Size, ToHost};
use anyhow::{Context as _, Result};
use collections::HashMap;
use futures::{
    StreamExt as _,
    channel::mpsc::{self, UnboundedReceiver},
};
use gpui::{App, AppContext as _, Context, Entity, Task};
use settings::{Settings as _, SettingsLocation};
use smol::channel::{Sender, bounded};
use task::{Shell, ShellKind, SpawnInTerminal};
use terminal::{
    LocalProcess, RemoteBackedOptions, RemoteTerminalCommand, TaskState, TaskStatus, Terminal,
    TerminalBounds, TerminalBuilder, insert_zed_terminal_env, terminal_settings::TerminalSettings,
};
use util::{paths::PathStyle, rel_path::RelPath};

use crate::Project;

pub fn agent_host_directory() -> PathBuf {
    paths::data_dir().join("agent_host")
}

pub(crate) struct HostedLook {
    pub settings: TerminalSettings,
    pub task: Option<TaskState>,
    pub completion_tx: Sender<Option<ExitStatus>>,
    pub path_style: PathStyle,
    pub window_id: u64,
}

/// What a terminal and the host have to say to each other, until the terminal
/// is there to be connected.
pub(crate) struct HostedConnection {
    attached: Attached,
    commands: UnboundedReceiver<RemoteTerminalCommand>,
}

/// The id to run an agent under, and what the host is to remember of it.
pub struct HostedAs {
    pub id: String,
    pub note: String,
}

pub(crate) fn start(
    hosted_as: HostedAs,
    shell: Shell,
    shell_kind: ShellKind,
    mut env: HashMap<String, String>,
    working_directory: Option<PathBuf>,
    look: HostedLook,
    cx: &App,
) -> Task<Result<(TerminalBuilder, Option<HostedConnection>)>> {
    // What `TerminalBuilder::new` does for a process of its own.
    env.remove("SHLVL");
    if std::env::var("LANG").is_err() {
        env.entry("LANG".to_string())
            .or_insert_with(|| "en_US.UTF-8".to_string());
    }
    insert_zed_terminal_env(&mut env, &release_channel::AppVersion::global(cx));
    terminal::insert_agent_image_hints(&mut env, cx);
    let executor = cx.background_executor().clone();
    cx.background_spawn(async move {
        let (program, args) = match shell {
            Shell::WithArguments { program, args, .. } => (program, args),
            Shell::Program(program) => (program, Vec::new()),
            Shell::System => anyhow::bail!("There is no command for the agent host to run"),
        };
        let launch = Launch {
            program,
            args,
            env: with_own_environment(env),
            working_directory,
            size: default_size(),
            // As `tty_escape_args` has it, which there is only on Windows.
            escape_args: !matches!(shell_kind, ShellKind::Cmd),
            label: look
                .task
                .as_ref()
                .map(|task| task.spawned_task.label.clone())
                .unwrap_or_default(),
            note: hosted_as.note,
        };
        let zode =
            installed_program(std::env::current_exe().context("finding Zode's own program")?);
        // The call below runs to its end even if this task is dropped, and an
        // agent nobody waits for any more must not be left running.
        let waiting = Arc::new(());
        let waited_for = Arc::downgrade(&waiting);
        let attached = smol::unblock(move || {
            let attached = agent_host::start(&agent_host_directory(), &zode, hosted_as.id, launch)?;
            if waited_for.upgrade().is_none() {
                attached.commands.send_blocking(ToHost::Kill)?;
                anyhow::bail!("the tab was closed while its agent started");
            }
            anyhow::Ok(attached)
        })
        .await?;
        drop(waiting);
        let (builder, connection) = build(attached, look, &executor)?;
        Ok((builder, Some(connection)))
    })
}

/// `env` over this process's own, which the host does not have.
fn with_own_environment(env: HashMap<String, String>) -> std::collections::HashMap<String, String> {
    let is_set = |name: &str| {
        env.contains_key(name)
            || (cfg!(windows) && env.keys().any(|known| known.eq_ignore_ascii_case(name)))
    };
    let own: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        // Each shell counts itself.
        .filter(|(name, _)| name != "SHLVL" && !is_set(name))
        .collect();
    own.into_iter().chain(env).collect()
}

/// Linux adds this to the path of a program that was replaced while it runs, as
/// an update does. The one now in its place is of use.
fn installed_program(program: PathBuf) -> PathBuf {
    match program
        .to_str()
        .and_then(|path| path.strip_suffix(" (deleted)"))
        .map(PathBuf::from)
    {
        Some(replaced) if replaced.is_file() => replaced,
        _ => program,
    }
}

fn default_size() -> Size {
    let bounds = TerminalBounds::default();
    Size {
        columns: u16::try_from(bounds.num_columns()).unwrap_or(u16::MAX),
        rows: u16::try_from(bounds.num_lines()).unwrap_or(u16::MAX),
    }
}

fn build(
    attached: Attached,
    look: HostedLook,
    executor: &gpui::BackgroundExecutor,
) -> Result<(TerminalBuilder, HostedConnection)> {
    let (commands_tx, commands) = mpsc::unbounded();
    let builder = TerminalBuilder::new_remote_backed(
        commands_tx,
        RemoteBackedOptions {
            task: look.task,
            completion_tx: Some(look.completion_tx),
            title_override: None,
            local_process: Some(LocalProcess {
                pid: attached.agent.pid,
                working_directory: attached.agent.working_directory.clone(),
                path_hyperlink_regexes: look.settings.path_hyperlink_regexes,
                path_hyperlink_timeout_ms: look.settings.path_hyperlink_timeout_ms,
            }),
        },
        look.settings.cursor_shape,
        look.settings.alternate_scroll,
        look.settings.max_scroll_history_lines,
        look.window_id,
        executor,
        look.path_style,
    )?;
    Ok((builder, HostedConnection { attached, commands }))
}

impl HostedConnection {
    /// Carries output to `terminal` and what is typed there back. Once the
    /// terminal is dropped the agent is let go of, not ended: only a `Close`
    /// ends it.
    pub(crate) fn connect(self, terminal: &Entity<Terminal>, cx: &mut Context<Project>) {
        let Self {
            attached,
            mut commands,
        } = self;
        let Attached {
            output,
            commands: to_host,
            ..
        } = attached;
        let typing = cx.background_spawn(async move {
            while let Some(command) = commands.next().await {
                let command = match command {
                    RemoteTerminalCommand::Input(bytes) => ToHost::Input(bytes),
                    RemoteTerminalCommand::Resize { columns, rows } => {
                        ToHost::Resize(Size { columns, rows })
                    }
                    RemoteTerminalCommand::Close => ToHost::Kill,
                };
                if to_host.send(command).await.is_err() {
                    return;
                }
            }
        });
        let terminal = terminal.downgrade();
        cx.spawn(async move |_, cx| {
            // The end of the output ends the typing, which lets the connection
            // close though the terminal stays open on what was written.
            let mut typing = Some(typing);
            while let Ok(event) = output.recv().await {
                let shown = terminal.update(cx, |terminal, cx| match event {
                    FromHost::Replay(bytes) => terminal.replay_output(&bytes, cx),
                    FromHost::Output(bytes) => terminal.feed_remote_output(&bytes, cx),
                    FromHost::Exited(code) => {
                        typing.take();
                        terminal.remote_process_exited(code, cx);
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
            // A closing tab may have just asked for the agent to be ended, and
            // that has to be passed on before the connection goes.
            match terminal.update(cx, |terminal, cx| {
                if typing.is_some() {
                    log::warn!("a background agent's tab lost it: its host went away");
                    terminal.remote_process_exited(None, cx);
                }
            }) {
                Ok(()) => drop(typing),
                Err(_) => {
                    if let Some(typing) = typing {
                        typing.await;
                    }
                }
            }
        })
        .detach();
    }
}

impl Project {
    /// Runs a local task under the agent host.
    pub fn create_hosted_terminal_task(
        &mut self,
        spawn_task: SpawnInTerminal,
        hosted_as: HostedAs,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<Terminal>>> {
        let hosted_as = self.is_local().then_some(hosted_as);
        self.create_terminal_task_in(spawn_task, hosted_as, cx)
    }

    /// Shows an agent the host is already running; `None` when it no longer is.
    pub fn attach_hosted_terminal(
        &mut self,
        spawn_task: SpawnInTerminal,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<Entity<Terminal>>>> {
        if !self.is_local() {
            return Task::ready(Ok(None));
        }
        let location = spawn_task
            .cwd
            .as_deref()
            .and_then(|cwd| self.find_worktree(cwd, cx))
            .map(|(worktree, _)| SettingsLocation {
                worktree_id: worktree.read(cx).id(),
                path: RelPath::empty(),
            });
        let (completion_tx, completion_rx) = bounded(1);
        let look = HostedLook {
            settings: TerminalSettings::get(location, cx).clone(),
            task: Some(TaskState {
                spawned_task: spawn_task,
                status: TaskStatus::Running,
                completion_rx,
            }),
            completion_tx,
            path_style: self.path_style(cx),
            window_id: cx.entity_id().as_u64(),
        };
        let executor = cx.background_executor().clone();
        cx.spawn(async move |project, cx| {
            let attached = smol::unblock(move || {
                agent_host::attach(&agent_host_directory(), id, default_size())
            })
            .await?;
            let Some(attached) = attached else {
                return Ok(None);
            };
            let (builder, connection) = build(attached, look, &executor)?;
            project.update(cx, |project, cx| {
                let terminal = project.add_local_terminal(builder, cx);
                connection.connect(&terminal, cx);
                Some(terminal)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_gets_the_environment_of_the_app_that_starts_it() {
        let (name, value) = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .unwrap();
        assert_eq!(
            with_own_environment(HashMap::default()).get(&name),
            Some(&value)
        );
        let given = with_own_environment(
            [("PATH".to_string(), "mine".to_string())]
                .into_iter()
                .collect(),
        );
        let paths: Vec<_> = given
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .collect();
        assert_eq!(paths, [(&"PATH".to_string(), &"mine".to_string())]);
    }

    #[test]
    fn a_program_replaced_by_an_update_is_found_where_it_was() {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("zode");
        let replaced = folder.path().join("zode (deleted)");
        assert_eq!(installed_program(replaced.clone()), replaced);
        std::fs::write(&program, "").unwrap();
        assert_eq!(installed_program(replaced), program);
        assert_eq!(installed_program(program.clone()), program);
    }
}
