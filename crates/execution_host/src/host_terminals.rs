//! Terminals and tasks of a local project that run on another machine, in the
//! copy of the project there.
//!
//! Each such terminal keeps its session connected while it lives, and remembers
//! how paths translate, so that a file path the other machine prints opens the
//! file here.

use i18n::mark;
use std::{collections::HashMap, path::PathBuf};

use anyhow::{Context as _, Result};
use gpui::{App, AppContext as _, Entity, EntityId, Global, Task};
use project::Project;
use task::{Shell, SpawnInTerminal};
use terminal::{PathLikeTarget, Terminal};

use crate::{ExecutionHosts, ExecutionSession, PathMapping, SessionLease};

struct HostTerminal {
    mappings: Vec<PathMapping>,
    session: gpui::WeakEntity<ExecutionSession>,
    _lease: SessionLease,
}

#[derive(Default)]
struct HostTerminals(HashMap<EntityId, HostTerminal>);

impl Global for HostTerminals {}

/// Prepares a task's command for the shell that runs it, given whether that
/// shell is on Windows; the terminal panel owns how commands are quoted.
pub type PrepareTask = Box<dyn FnOnce(&SpawnInTerminal, &Shell, bool) -> SpawnInTerminal>;

/// Runs `task` on `host` in the copy of `local_project`, once every file saved
/// before the call is there.
pub fn spawn_task_on_host(
    local_project: &Entity<Project>,
    host: &str,
    task: SpawnInTerminal,
    prepare: PrepareTask,
    cx: &mut App,
) -> Task<Result<Entity<Terminal>>> {
    let session = connect(local_project, host, cx);
    cx.spawn(async move |cx| {
        let session = session.await?;
        cx.update(|cx| session.update(cx, |session, cx| session.ensure_synced(cx)))
            .await
            .context(mark("copying the project's files"))?;
        let (hidden_project, mappings, shell, is_windows) = cx.update(|cx| {
            let session = session.read(cx);
            let path_style = session.path_style(cx);
            let shell = match &task.shell {
                Shell::System => session
                    .client()
                    .read(cx)
                    .shell()
                    .map(Shell::Program)
                    .unwrap_or(Shell::System),
                other => other.clone(),
            };
            (
                session.project().clone(),
                mappings(session, cx),
                shell,
                path_style.is_windows(),
            )
        });
        let task = prepare(&translate_task(task, &mappings)?, &shell, is_windows);
        let terminal = hidden_project
            .update(cx, |project, cx| project.create_terminal_task(task, cx))
            .await?;
        cx.update(|cx| remember(&terminal, &session, mappings, cx));
        Ok(terminal)
    })
}

/// Opens a shell on `host`, in the copy of `local_directory` when it is inside
/// the project, or at the copy's root otherwise.
pub fn open_shell_on_host(
    local_project: &Entity<Project>,
    host: &str,
    local_directory: Option<PathBuf>,
    cx: &mut App,
) -> Task<Result<Entity<Terminal>>> {
    let session = connect(local_project, host, cx);
    cx.spawn(async move |cx| {
        let session = session.await?;
        cx.update(|cx| session.update(cx, |session, cx| session.ensure_synced(cx)))
            .await
            .context(mark("copying the project's files"))?;
        let (hidden_project, mappings) = cx.update(|cx| {
            let session = session.read(cx);
            (session.project().clone(), mappings(session, cx))
        });
        let directory = local_directory
            .and_then(|directory| {
                mappings
                    .iter()
                    .find_map(|mapping| mapping.to_remote(&directory))
            })
            .or_else(|| mappings.first().map(|mapping| mapping.remote_root.clone()))
            .map(PathBuf::from);
        let terminal = hidden_project
            .update(cx, |project, cx| {
                project.create_terminal_shell(directory, cx)
            })
            .await?;
        cx.update(|cx| remember(&terminal, &session, mappings, cx));
        Ok(terminal)
    })
}

/// A path the terminal printed, as the file it names here, when the terminal
/// runs on another machine and the path is inside the copy. `None` otherwise,
/// so the target is used as it is.
pub fn local_path_like_target(
    terminal: EntityId,
    target: &PathLikeTarget,
    cx: &App,
) -> Option<PathLikeTarget> {
    let host_terminal = cx.try_global::<HostTerminals>()?.0.get(&terminal)?;
    let translate = |remote: &str| {
        host_terminal
            .mappings
            .iter()
            .find_map(|mapping| mapping.to_local(remote))
    };
    let terminal_dir = target
        .terminal_dir
        .as_ref()
        .and_then(|directory| translate(&directory.to_string_lossy()));
    let maybe_path = translate_with_position(&target.maybe_path, translate)
        .unwrap_or_else(|| target.maybe_path.clone());
    Some(PathLikeTarget {
        maybe_path,
        terminal_dir: terminal_dir.or_else(|| target.terminal_dir.clone()),
    })
}

/// Opens a link a terminal printed. A `localhost` link from a terminal on
/// another machine names that machine's server, so its port is forwarded here
/// first. `false` when the terminal is not on another machine or the link is
/// not to its loopback, for the caller to open the link as usual.
pub fn open_host_terminal_link(
    terminal: EntityId,
    url: &str,
    window: &mut gpui::Window,
    cx: &mut App,
) -> bool {
    let Some(session) = cx
        .try_global::<HostTerminals>()
        .and_then(|terminals| terminals.0.get(&terminal))
        .map(|terminal| terminal.session.clone())
    else {
        return false;
    };
    let Some(remote_port) = workspace::loopback_port(url) else {
        return false;
    };
    let Ok(forwarding) = session.update(cx, |session, cx| session.forward_port(remote_port, cx))
    else {
        return false;
    };
    let url = url.to_string();
    window
        .spawn(cx, async move |cx| {
            let opened = match forwarding.await {
                Ok(local_port) => workspace::rewrite_to_local_port(&url, local_port),
                Err(error) => {
                    log::warn!("forwarding port {remote_port}: {error:#}");
                    None
                }
            };
            cx.update(|window, cx| {
                workspace::open_link(
                    opened.as_deref().unwrap_or(&url),
                    workspace::OpenLinkTarget::Default,
                    window,
                    cx,
                )
            })
            .ok();
        })
        .detach();
    true
}

/// `path:line:column` with the path translated and the position kept. The
/// path is tried whole first, since `C:\x` has a colon of its own.
fn translate_with_position(
    maybe_path: &str,
    translate: impl Fn(&str) -> Option<PathBuf>,
) -> Option<String> {
    if let Some(local) = translate(maybe_path) {
        return Some(local.to_string_lossy().into_owned());
    }
    let mut end = maybe_path.len();
    for _ in 0..2 {
        end = maybe_path[..end].rfind(':')?;
        let (path, position) = maybe_path.split_at(end);
        if position[1..]
            .split(':')
            .all(|part| part.chars().all(|character| character.is_ascii_digit()))
            && let Some(local) = translate(path)
        {
            return Some(format!("{}{position}", local.to_string_lossy()));
        }
    }
    None
}

fn connect(
    local_project: &Entity<Project>,
    host: &str,
    cx: &mut App,
) -> Task<Result<Entity<ExecutionSession>>> {
    let Some(hosts) = ExecutionHosts::try_global(cx) else {
        return Task::ready(Err(anyhow::anyhow!(mark(
            "running on another machine is not available"
        ))));
    };
    if !local_project.read(cx).is_local() {
        return Task::ready(Err(anyhow::anyhow!(mark(
            "only a project on this machine can run things on another one"
        ))));
    }
    let session = hosts.update(cx, |hosts, cx| hosts.session(local_project, host, cx));
    cx.background_spawn(async move { session.await.map_err(anyhow::Error::from) })
}

fn mappings(session: &ExecutionSession, cx: &App) -> Vec<PathMapping> {
    let style = session.path_style(cx);
    session
        .mirrors()
        .iter()
        .map(|mirror| PathMapping::new(mirror.local_root.to_path_buf(), &mirror.remote_root, style))
        .collect()
}

fn translate_task(task: SpawnInTerminal, mappings: &[PathMapping]) -> Result<SpawnInTerminal> {
    let rewrite = |text: &str| {
        mappings.iter().fold(text.to_string(), |text, mapping| {
            mapping.rewrite_text(&text)
        })
    };
    let cwd = match &task.cwd {
        Some(cwd) => mappings
            .iter()
            .find_map(|mapping| mapping.to_remote(cwd))
            .with_context(|| {
                format!(
                    "{} is not in a folder of the project, so it has no copy there",
                    cwd.display()
                )
            })?,
        None => mappings
            .first()
            .map(|mapping| mapping.remote_root.clone())
            .context(mark("the project has no folder to copy"))?,
    };
    Ok(SpawnInTerminal {
        cwd: Some(PathBuf::from(cwd)),
        command: task.command.as_deref().map(rewrite),
        args: task.args.iter().map(|arg| rewrite(arg)).collect(),
        command_label: rewrite(&task.command_label),
        env: task
            .env
            .iter()
            .map(|(name, value)| (name.clone(), rewrite(value)))
            .collect(),
        ..task
    })
}

fn remember(
    terminal: &Entity<Terminal>,
    session: &Entity<ExecutionSession>,
    mappings: Vec<PathMapping>,
    cx: &mut App,
) {
    let lease = session.update(cx, |session, _| session.lease());
    let terminal_id = terminal.entity_id();
    cx.default_global::<HostTerminals>().0.insert(
        terminal_id,
        HostTerminal {
            mappings,
            session: session.downgrade(),
            _lease: lease,
        },
    );
    cx.observe_release(terminal, move |_, cx| {
        cx.default_global::<HostTerminals>().0.remove(&terminal_id);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use util::paths::PathStyle;

    fn windows_mapping() -> PathMapping {
        PathMapping::new(
            PathBuf::from("/Users/a/app"),
            Path::new(r"C:\mirrors\abc"),
            PathStyle::Windows,
        )
    }

    #[test]
    fn a_position_after_a_windows_path_is_kept() {
        let mapping = windows_mapping();
        let translate = |path: &str| mapping.to_local(path);
        // Joined as this machine joins paths: with `\` when the tests run on Windows.
        let main = Path::new("/Users/a/app").join("src").join("main.rs");
        let main = main.display();
        assert_eq!(
            translate_with_position(r"C:\mirrors\abc\src\main.rs:10:5", translate),
            Some(format!("{main}:10:5"))
        );
        assert_eq!(
            translate_with_position(r"C:\mirrors\abc\src\main.rs:10", translate),
            Some(format!("{main}:10"))
        );
        assert_eq!(
            translate_with_position(r"C:\mirrors\abc\src\main.rs", translate),
            Some(main.to_string())
        );
        assert_eq!(translate_with_position(r"D:\other\x.rs:3", translate), None);
        assert_eq!(translate_with_position("src/main.rs:3", translate), None);
    }

    #[test]
    fn a_task_runs_in_the_copy_of_its_directory() {
        let mapping = windows_mapping();
        let task = SpawnInTerminal {
            cwd: Some(PathBuf::from("/Users/a/app/crates/core")),
            command: Some("cargo".to_string()),
            args: vec![
                "test".to_string(),
                "--manifest-path=/Users/a/app/Cargo.toml".to_string(),
            ],
            env: [("ZODE_WORKTREE_ROOT".to_string(), "/Users/a/app".to_string())]
                .into_iter()
                .collect(),
            executor: Some("win".to_string()),
            ..SpawnInTerminal::default()
        };
        let translated = translate_task(task, &[mapping]).unwrap();
        assert_eq!(
            translated.cwd,
            Some(PathBuf::from(r"C:\mirrors\abc\crates\core"))
        );
        assert_eq!(
            translated.args[1],
            r"--manifest-path=C:\mirrors\abc\Cargo.toml"
        );
        assert_eq!(translated.env["ZODE_WORKTREE_ROOT"], r"C:\mirrors\abc");
        assert_eq!(translated.executor.as_deref(), Some("win"));

        // A task with no directory of its own runs at the copy's root.
        let rootless = translate_task(SpawnInTerminal::default(), &[windows_mapping()]).unwrap();
        assert_eq!(rootless.cwd, Some(PathBuf::from(r"C:\mirrors\abc")));

        // A directory outside the project has no copy to run in.
        let elsewhere = SpawnInTerminal {
            cwd: Some(PathBuf::from("/Users/a/other")),
            ..SpawnInTerminal::default()
        };
        assert!(translate_task(elsewhere, &[windows_mapping()]).is_err());
    }
}
