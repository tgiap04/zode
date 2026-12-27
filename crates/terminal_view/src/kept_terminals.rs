//! Terminals that another process keeps running, so that they outlive the app:
//! which tab shows one, and how a tab comes back to it.

use std::{path::PathBuf, time::Duration};

use anyhow::{Result, bail, ensure};
use gpui::{App, AsyncApp, Context, Entity, Task, Window, WindowHandle};
use i18n::t;
use project::{Project, hosted_terminals::KeptTab};
use terminal::Terminal;
use workspace::{AppState, MultiWorkspace, OpenOptions, Workspace};

use crate::{TerminalView, terminal_panel::TerminalPanel};

/// How long the tabs of a project that was just opened may take to be there.
const RESTORED_WITHIN: Duration = Duration::from_secs(5);

const SHOWN_ELSEWHERE: &str = "another Zode is showing this terminal";

/// What a tab opens on in place of the kept terminal it showed.
pub(crate) enum Restored {
    Running(Entity<Terminal>),
    /// It has ended, and what ran in it may be started again.
    Ended(&'static str),
    /// It may still be running, and with it whatever ran in it.
    Elsewhere(&'static str),
}

pub(crate) async fn restore(id: String, project: &Entity<Project>, cx: &mut AsyncApp) -> Restored {
    let kept = project.update(cx, |project, cx| project.attach_kept_terminal(id, cx));
    match kept.await {
        Ok(KeptTab::Running(terminal)) => Restored::Running(terminal),
        Ok(KeptTab::Ended) => Restored::Ended(t(
            "The terminal that was here has ended. This is a new shell",
        )),
        Ok(KeptTab::InUse) => Restored::Elsewhere(t(
            "The terminal that was here is open in another window. This is a new shell",
        )),
        Err(error) => {
            log::error!("a terminal that was kept running cannot be shown: {error:#}");
            Restored::Elsewhere(t(
                "The terminal that was here could not be reached, and may still be running: see \
                 the Background page of Manage Agents. This is a new shell",
            ))
        }
    }
}

/// Ends the terminal of a tab the user closed. A window that closes, or an app
/// that quits, drops its tabs without closing them, and their terminals go on.
pub(crate) fn end_when_closed(cx: &mut Context<TerminalView>) {
    cx.on_release(|view, cx| {
        if view.closed_by_user.get() {
            view.terminal.read(cx).end_kept();
        }
    })
    .detach();
}

/// Brings up the terminal kept under `id`, which runs in a project of these
/// folders: its tab when it has one, else a tab in that project. `in_a_tab` is
/// whether some Zode shows it.
pub fn open(id: String, project: Vec<PathBuf>, in_a_tab: bool, cx: &mut App) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        if cx.update(|cx| show(&id, cx)) {
            return Ok(());
        }
        ensure!(!in_a_tab, SHOWN_ELSEWHERE);
        let (window, workspace, was_open) = project_window(&project, cx).await?;
        window.update(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
            window.activate_window();
        })?;
        if !was_open {
            // The project brings its tabs back by itself, and one of them may
            // be this terminal's.
            let poll = Duration::from_millis(100);
            let mut waited = Duration::ZERO;
            while waited < RESTORED_WITHIN {
                if cx.update(|cx| show(&id, cx)) {
                    return Ok(());
                }
                cx.background_executor().timer(poll).await;
                waited += poll;
            }
        }
        let added = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                TerminalPanel::add_center_terminal(workspace, window, cx, move |project, cx| {
                    let kept = project.attach_kept_terminal(id, cx);
                    cx.spawn(async move |_, _| match kept.await? {
                        KeptTab::Running(terminal) => Ok(terminal),
                        KeptTab::InUse => bail!(SHOWN_ELSEWHERE),
                        KeptTab::Ended => bail!("this terminal has ended"),
                    })
                })
            })
        })?;
        added.await?;
        Ok(())
    })
}

/// The window with that project, and whether it was open already.
async fn project_window(
    project: &[PathBuf],
    cx: &mut AsyncApp,
) -> Result<(WindowHandle<MultiWorkspace>, Entity<Workspace>, bool)> {
    let open = cx.update(|cx| {
        workspace::local_workspace_windows(cx)
            .into_iter()
            .find_map(|window| {
                let workspaces = window.read(cx).ok()?;
                let workspace = workspaces.workspaces().find(|workspace| {
                    let roots = workspace.read(cx).root_paths(cx);
                    roots.len() == project.len()
                        && roots
                            .iter()
                            .all(|root| project.iter().any(|folder| folder == root.as_ref()))
                })?;
                Some((window, workspace.clone()))
            })
    });
    if let Some((window, workspace)) = open {
        return Ok((window, workspace, true));
    }
    if project.is_empty() {
        let any = cx.update(|cx| {
            let window = workspace::local_workspace_windows(cx).into_iter().next()?;
            let workspace = window.read(cx).ok()?.workspace().clone();
            Some((window, workspace))
        });
        let Some((window, workspace)) = any else {
            bail!("open a project first: this terminal was not opened in one");
        };
        return Ok((window, workspace, true));
    }
    let opened = cx
        .update(|cx| {
            workspace::open_paths(project, AppState::global(cx), OpenOptions::default(), cx)
        })
        .await?;
    Ok((opened.window, opened.workspace, false))
}

/// Brings up the tab that shows the terminal kept under `id`, in whichever
/// window of this app it is.
fn show(id: &str, cx: &mut App) -> bool {
    for window in workspace::local_workspace_windows(cx) {
        let shown = window.update(cx, |multi_workspace, window, cx| {
            let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
            for workspace in workspaces {
                if show_in(&workspace, id, window, cx) {
                    multi_workspace.activate(workspace, None, window, cx);
                    window.activate_window();
                    return true;
                }
            }
            false
        });
        // A window that is closing has no tab to show.
        if shown.unwrap_or(false) {
            cx.activate(true);
            return true;
        }
    }
    false
}

fn show_in(workspace: &Entity<Workspace>, id: &str, window: &mut Window, cx: &mut App) -> bool {
    let in_center = workspace
        .read(cx)
        .items_of_type::<TerminalView>(cx)
        .find(|view| view.read(cx).terminal.read(cx).kept_id() == Some(id));
    if let Some(view) = in_center {
        return workspace.update(cx, |workspace, cx| {
            workspace.activate_item(&view, true, true, window, cx)
        });
    }
    let Some(panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
        return false;
    };
    let in_panel = panel.read(cx).panes().into_iter().find_map(|pane| {
        let index = pane.read(cx).items().position(|item| {
            item.downcast::<TerminalView>()
                .is_some_and(|view| view.read(cx).terminal.read(cx).kept_id() == Some(id))
        })?;
        Some((pane.clone(), index))
    });
    let Some((pane, index)) = in_panel else {
        return false;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.focus_panel::<TerminalPanel>(window, cx);
    });
    pane.update(cx, |pane, cx| {
        pane.activate_item(index, true, true, window, cx)
    });
    true
}
