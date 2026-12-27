//! Terminals whose process the agent host runs, so that it goes on when the app
//! is quit. See the `agent_host` crate.

use std::{path::PathBuf, process::ExitStatus, sync::Arc};

use agent_host::{
    Attached, AttachedTerminal, FoundTerminal, FromHost, Launch, Replayed, Size, ToHost,
};
use anyhow::{Context as _, Result};
use collections::HashMap;
use futures::{
    StreamExt as _,
    channel::mpsc::{self, UnboundedReceiver},
};
use gpui::{App, AppContext as _, BackgroundExecutor, Context, Entity, Task};
use i18n::mark;
use serde::{Deserialize, Serialize};
use settings::{Settings as _, SettingsLocation};
use smol::channel::{Sender, bounded};
use std::time::{Duration, Instant};
use task::{Shell, ShellKind, SpawnInTerminal};
use terminal::{
    KeptTerminal, LocalProcess, RemoteBackedOptions, RemoteTerminalCommand, TaskState, TaskStatus,
    Terminal, TerminalBounds, TerminalBuilder, insert_zed_terminal_env,
    terminal_settings::TerminalSettings,
};
use util::{paths::PathStyle, rel_path::RelPath};

use crate::Project;

pub fn agent_host_directory() -> PathBuf {
    paths::data_dir().join("agent_host")
}

/// How long a tab that is going may take to let go of its terminal, as when
/// Zode is started again while the last one still quits.
const LET_GO_WITHIN: Duration = Duration::from_secs(2);

/// What the host remembers of a terminal: what a tab of it needs, and the
/// Background page to open its project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptNote {
    #[serde(default)]
    pub title: Option<String>,
    /// The folders of the project it was opened in.
    #[serde(default)]
    pub project: Vec<PathBuf>,
}

impl KeptNote {
    pub fn from_stored(stored: &str) -> Self {
        serde_json::from_str(stored)
            .inspect_err(|error| log::warn!("what is kept with a terminal: {error}"))
            .unwrap_or_default()
    }
}

/// A terminal that a tab showed before Zode was quit.
pub enum KeptTab {
    Running(Entity<Terminal>),
    /// Another tab shows it, here or in another Zode.
    InUse,
    Ended,
}

pub(crate) struct HostedLook {
    pub settings: TerminalSettings,
    pub task: Option<TaskState>,
    pub completion_tx: Option<Sender<Option<ExitStatus>>>,
    pub path_style: PathStyle,
    pub window_id: u64,
    pub title: Option<String>,
    pub kept: Option<KeptTerminal>,
}

/// What a terminal and the host have to say to each other, until the terminal
/// is there to be connected.
pub(crate) struct HostedConnection {
    attached: Attached,
    commands: UnboundedReceiver<RemoteTerminalCommand>,
    /// Only of a process that was just started.
    unused: Option<EndUnlessConnected>,
}

/// Ends a process that was started for a tab which then never came to be: the
/// project went away, or building the terminal failed.
struct EndUnlessConnected(Option<Sender<ToHost>>);

impl Drop for EndUnlessConnected {
    fn drop(&mut self) {
        if let Some(commands) = self.0.take()
            && let Err(error) = commands.try_send(ToHost::Kill)
        {
            log::warn!("a terminal that no tab shows could not be ended: {error}");
        }
    }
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
    prepare_environment(&mut env, cx);
    let executor = cx.background_executor().clone();
    cx.background_spawn(async move {
        let (program, args) = match shell {
            Shell::WithArguments { program, args, .. } => (program, args),
            Shell::Program(program) => (program, Vec::new()),
            Shell::System => anyhow::bail!(mark("There is no command for the agent host to run")),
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
            installed_program(std::env::current_exe().context(mark("finding Zode's own program"))?);
        // The call below runs to its end even if this task is dropped, and an
        // agent nobody waits for any more must not be left running.
        let waiting = Arc::new(());
        let waited_for = Arc::downgrade(&waiting);
        let attached = smol::unblock(move || {
            let attached = agent_host::start(&agent_host_directory(), &zode, hosted_as.id, launch)?;
            if waited_for.upgrade().is_none() {
                attached.commands.send_blocking(ToHost::Kill)?;
                anyhow::bail!(mark("the tab was closed while its agent started"));
            }
            anyhow::Ok(attached)
        })
        .await?;
        drop(waiting);
        let unused = EndUnlessConnected(Some(attached.commands.clone()));
        let (builder, mut connection) = build(attached, look, &executor)?;
        connection.unused = Some(unused);
        Ok((builder, Some(connection)))
    })
}

/// What `TerminalBuilder::new` does for a process of its own.
fn prepare_environment(env: &mut HashMap<String, String>, cx: &App) {
    env.remove("SHLVL");
    if std::env::var("LANG").is_err() {
        env.entry("LANG".to_string())
            .or_insert_with(|| "en_US.UTF-8".to_string());
    }
    insert_zed_terminal_env(env, &release_channel::AppVersion::global(cx));
    terminal::insert_agent_image_hints(env, cx);
}

/// Has the host run an ordinary terminal. Fails when it will not: the caller
/// then runs the terminal itself.
pub(crate) fn start_terminal(
    note: KeptNote,
    shell: Shell,
    mut env: HashMap<String, String>,
    working_directory: Option<PathBuf>,
    activation_script: Vec<String>,
    look: HostedLook,
    cx: &App,
) -> Task<Result<(TerminalBuilder, HostedConnection)>> {
    prepare_environment(&mut env, cx);
    let executor = cx.background_executor().clone();
    cx.background_spawn(async move {
        let shell_kind = shell.shell_kind(cfg!(windows));
        let shell_program = shell.program();
        let (program, args, title) = match shell {
            // Left to the pty, which starts it as a login shell where that is
            // what terminals do.
            Shell::System if cfg!(unix) => (String::new(), Vec::new(), None),
            Shell::System => (shell_program.clone(), Vec::new(), None),
            Shell::Program(program) => (program, Vec::new(), None),
            Shell::WithArguments {
                program,
                args,
                title_override,
            } => (program, args, title_override),
        };
        let note = KeptNote { title, ..note };
        let launch = Launch {
            program,
            args,
            env: with_own_environment(env),
            working_directory,
            size: default_size(),
            escape_args: !matches!(shell_kind, ShellKind::Cmd),
            label: shell_program,
            note: serde_json::to_string(&note)?,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let zode =
            installed_program(std::env::current_exe().context(mark("finding Zode's own program"))?);
        // As for an agent, below.
        let waiting = Arc::new(());
        let waited_for = Arc::downgrade(&waiting);
        let started = smol::unblock(move || {
            let directory = agent_host_directory();
            let started = agent_host::start_terminal(&directory, &zode, id.clone(), launch)
                .inspect_err(|_| {
                    // It may have been started all the same and only the answer
                    // been lost, with nobody left to end it.
                    if let Err(error) = agent_host::kill(&directory, id) {
                        log::warn!("giving up on a terminal: {error:#}");
                    }
                })?;
            if waited_for.upgrade().is_none() {
                started.attached.commands.send_blocking(ToHost::Kill)?;
                anyhow::bail!(mark("the tab was closed while its terminal started"));
            }
            anyhow::Ok(started)
        })
        .await?;
        drop(waiting);
        let (builder, connection) = build_terminal(started, true, look, &executor)?;
        builder.type_activation_script(activation_script, shell_kind);
        Ok((builder, connection))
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
    executor: &BackgroundExecutor,
) -> Result<(TerminalBuilder, HostedConnection)> {
    let (commands_tx, commands) = mpsc::unbounded();
    let builder = TerminalBuilder::new_remote_backed(
        commands_tx,
        RemoteBackedOptions {
            task: look.task,
            completion_tx: look.completion_tx,
            title_override: look.title,
            local_process: Some(LocalProcess {
                pid: attached.agent.pid,
                working_directory: attached.agent.working_directory.clone(),
                path_hyperlink_regexes: look.settings.path_hyperlink_regexes,
                path_hyperlink_timeout_ms: look.settings.path_hyperlink_timeout_ms,
                kept: look.kept,
            }),
        },
        look.settings.cursor_shape,
        look.settings.alternate_scroll,
        look.settings.max_scroll_history_lines,
        look.window_id,
        executor,
        look.path_style,
    )?;
    let connection = HostedConnection {
        attached,
        commands,
        unused: None,
    };
    Ok((builder, connection))
}

fn build_terminal(
    terminal: AttachedTerminal,
    is_new: bool,
    look: HostedLook,
    executor: &BackgroundExecutor,
) -> Result<(TerminalBuilder, HostedConnection)> {
    let AttachedTerminal { attached, replay } = terminal;
    let look = HostedLook {
        kept: Some(KeptTerminal {
            id: attached.agent.id.clone(),
            shell_program: attached.agent.label.clone(),
            foreground: attached.agent.foreground,
            awaits_tab: is_new,
        }),
        title: KeptNote::from_stored(&attached.agent.note).title,
        ..look
    };
    let unused = is_new.then(|| EndUnlessConnected(Some(attached.commands.clone())));
    let (mut builder, connection) = build(attached, look, executor)?;
    builder.read_kept_process();
    // Drawn here, off the foreground thread, before there is a tab to show it
    // or to type into it.
    for piece in replay {
        match piece {
            Replayed::Size(size) => builder.replay_size(size.columns, size.rows),
            Replayed::Output(bytes) => builder.replay_output(&bytes),
        }
    }
    Ok((
        builder,
        HostedConnection {
            unused,
            ..connection
        },
    ))
}

impl HostedConnection {
    /// Carries output to `terminal` and what is typed there back. Once the
    /// terminal is dropped the agent is let go of, not ended: only a `Close`
    /// ends it.
    pub(crate) fn connect(self, terminal: &Entity<Terminal>, cx: &mut Context<Project>) {
        let Self {
            attached,
            mut commands,
            unused,
        } = self;
        if let Some(mut unused) = unused {
            unused.0.take();
        }
        let Attached {
            agent,
            output,
            commands: to_host,
        } = attached;
        let typing = cx.background_spawn(async move {
            while let Some(command) = commands.next().await {
                let command = match command {
                    RemoteTerminalCommand::Input(bytes) => ToHost::Input(bytes),
                    RemoteTerminalCommand::Resize { columns, rows } => {
                        ToHost::Resize(Size { columns, rows })
                    }
                    RemoteTerminalCommand::Close => ToHost::Kill,
                    RemoteTerminalCommand::Reset(bytes) => {
                        // On a connection of its own: a host of an earlier
                        // Zode closes the one it cannot read.
                        let id = agent.id.clone();
                        smol::unblock(move || {
                            if let Err(error) =
                                agent_host::record(&agent_host_directory(), id, bytes)
                            {
                                log::warn!("a reset is not kept with its terminal: {error:#}");
                            }
                        })
                        .detach();
                        continue;
                    }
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
                    FromHost::Foreground(pid) => terminal.kept_foreground_changed(pid, cx),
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
                if typing.is_none() {
                    return;
                }
                if terminal.kept_id().is_some() {
                    terminal.reset_modes(cx);
                    terminal.say(
                        "This terminal has ended: it was stopped, or the process that kept it \
                         running is gone",
                        cx,
                    );
                } else {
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
            completion_tx: Some(completion_tx),
            path_style: self.path_style(cx),
            window_id: cx.entity_id().as_u64(),
            title: None,
            kept: None,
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

    /// Whether a terminal tab opened now is to outlive the app.
    pub(crate) fn keeps_terminals(&self, cx: &App) -> bool {
        self.is_local() && TerminalSettings::get_global(cx).keep_running
    }

    /// What the host is to remember of a terminal opened here, when it is to
    /// run it.
    pub(crate) fn note_for_kept_terminal(&self, cx: &App) -> Option<KeptNote> {
        self.keeps_terminals(cx).then(|| KeptNote {
            title: None,
            project: self
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                .collect(),
        })
    }

    /// Shows the kept terminal a tab showed before. Never one that is shown
    /// already, here or in another Zode.
    pub fn attach_kept_terminal(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<KeptTab>> {
        if !self.is_local() {
            return Task::ready(Ok(KeptTab::Ended));
        }
        let look = HostedLook {
            settings: TerminalSettings::get_global(cx).clone(),
            task: None,
            completion_tx: None,
            path_style: self.path_style(cx),
            window_id: cx.entity_id().as_u64(),
            title: None,
            kept: None,
        };
        let executor = cx.background_executor().clone();
        cx.spawn(async move |project, cx| {
            let found = smol::unblock(move || {
                let asked = Instant::now();
                loop {
                    match agent_host::attach_terminal(&agent_host_directory(), id.clone())? {
                        FoundTerminal::InUse if asked.elapsed() < LET_GO_WITHIN => {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        found => return anyhow::Ok(found),
                    }
                }
            })
            .await?;
            let terminal = match found {
                FoundTerminal::Attached(terminal) => terminal,
                FoundTerminal::InUse => return Ok(KeptTab::InUse),
                FoundTerminal::Ended => return Ok(KeptTab::Ended),
            };
            let (builder, connection) = cx
                .background_spawn(async move { build_terminal(terminal, false, look, &executor) })
                .await?;
            project.update(cx, |project, cx| {
                let terminal = project.add_local_terminal(builder, cx);
                connection.connect(&terminal, cx);
                terminal.update(cx, |terminal, _| terminal.continue_kept());
                KeptTab::Running(terminal)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_host::Hosted;
    use gpui::TestAppContext;
    use settings::SettingsStore;

    /// What a tab is given of a terminal, and what it says back to the host.
    fn attached_terminal(
        replay: Vec<Replayed>,
    ) -> (AttachedTerminal, smol::channel::Receiver<ToHost>) {
        let (commands, sent) = smol::channel::unbounded();
        let (_, output) = smol::channel::unbounded();
        let agent = Hosted {
            id: "kept".to_string(),
            label: "/bin/sh".to_string(),
            working_directory: None,
            pid: std::process::id(),
            attached: true,
            ending: false,
            note: String::new(),
            foreground: None,
        };
        let attached = Attached {
            agent,
            output,
            commands,
        };
        (AttachedTerminal { attached, replay }, sent)
    }

    fn built(
        terminal: AttachedTerminal,
        is_new: bool,
        cx: &mut TestAppContext,
    ) -> (TerminalBuilder, HostedConnection) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            let look = HostedLook {
                settings: TerminalSettings::get_global(cx).clone(),
                task: None,
                completion_tx: None,
                path_style: PathStyle::local(),
                window_id: 0,
                title: None,
                kept: None,
            };
            build_terminal(terminal, is_new, look, cx.background_executor()).expect("a terminal")
        })
    }

    #[gpui::test]
    fn a_new_terminal_that_no_tab_is_connected_to_is_ended(cx: &mut TestAppContext) {
        let (terminal, sent) = attached_terminal(Vec::new());
        drop(built(terminal, true, cx));
        assert!(matches!(sent.try_recv(), Ok(ToHost::Kill)));
    }

    #[gpui::test]
    fn a_terminal_that_was_there_before_is_left_running(cx: &mut TestAppContext) {
        let (terminal, sent) = attached_terminal(Vec::new());
        drop(built(terminal, false, cx));
        assert!(sent.try_recv().is_err());
    }

    /// Before the tab has it, so that a long history holds no window up.
    #[gpui::test]
    fn what_was_on_a_terminal_is_drawn_as_it_is_built(cx: &mut TestAppContext) {
        let size = Size {
            columns: 40,
            rows: 5,
        };
        let replay = vec![
            Replayed::Size(size),
            Replayed::Output(b"drawn before\r\n".to_vec()),
        ];
        let (terminal, _sent) = attached_terminal(replay);
        let (builder, _connection) = built(terminal, false, cx);
        let terminal = cx.new(|cx| builder.subscribe(cx));
        terminal.read_with(cx, |terminal, _| {
            let content = terminal.get_content();
            assert!(content.contains("drawn before"), "{content:?}");
        });
    }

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
