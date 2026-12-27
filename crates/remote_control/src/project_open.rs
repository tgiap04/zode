//! Opening a terminal, or a new agent tab, in a folder open in a window, for a
//! paired device.
//!
//! The device names the folder by the id `files_list` gives it, and nothing
//! else: the window, the workspace and the directory all come from the folders
//! open here, so a device can only start something where the person at this
//! screen could. A folder in Restricted Mode is refused, and so is one that is
//! a single file.

use agent_sessions::AgentKind;
use agent_ui::{AgentView, SessionIntent, SessionOrigin};
use gpui::{AnyWindowHandle, App, AsyncApp, Entity, Task};
use project::{Project, trusted_worktrees::TrustedWorktrees};
use remote_relay_protocol::{Control, error_code};
use settings::WorktreeId;
use task::RevealStrategy;
use terminal_view::terminal_panel::TerminalPanel;
use util::ResultExt as _;
use workspace::Workspace;
use zode_actions::agent::PermissionPrompts;

use crate::{
    agent_mirror::{AgentMirror, agent_id_without_terminal, terminal_id},
    file_browse::BrowseError,
    open_notice::{Opened, open_toast, tell_the_screen},
    project_place::{project_label, root_named},
    session_history::{OpenRoot, every_open_root},
    session_router::UNSUPPORTED,
};

/// The longest folder id a device may name. Every id this host gives out is a
/// number, with a host's token in front for a folder on a remote host, and far
/// shorter.
pub(crate) const MAX_WORKTREE_ID_LEN: usize = 64;

/// What an open waits for before it starts, which only tests set.
pub(crate) type OpenGate = futures::future::Shared<futures::channel::oneshot::Receiver<()>>;

/// What a device asked to be opened, once the router has checked its shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenRequest {
    Terminal {
        worktree_id: String,
    },
    Agent {
        worktree_id: String,
        agent: AgentKind,
    },
}

fn not_found() -> BrowseError {
    BrowseError::new(error_code::NOT_FOUND, "there is no such folder open")
}

/// The open folder `worktree_id` names, if a device may open something in it:
/// one folder, not a single file, and trusted.
fn find_root(worktree_id: &str, cx: &mut App) -> Result<OpenRoot, BrowseError> {
    let mut roots = every_open_root(false, cx);
    let scopes: Vec<_> = roots.iter().map(|root| root.scope.clone()).collect();
    let index = root_named(&scopes, worktree_id).ok_or_else(not_found)?;
    let root = roots.swap_remove(index);
    let workspace = root.workspace.upgrade().ok_or_else(not_found)?;
    let project = workspace.read(cx).project().clone();
    let worktree = project
        .read(cx)
        .worktree_for_id(root.scope.worktree_id, cx)
        .ok_or_else(not_found)?;
    if worktree.read(cx).is_single_file() {
        return Err(not_found());
    }
    if !may_be_changed(&project, root.scope.worktree_id, cx) {
        return Err(BrowseError::new(
            UNSUPPORTED,
            "that folder is in Restricted Mode; trust it on the computer first",
        ));
    }
    Ok(root)
}

/// Whether a device may do more in the folder than look at it. Without the
/// trust store nothing is restricted, as for the rest of Zode. A folder nobody
/// has judged yet counts as not trusted.
pub(crate) fn may_be_changed(project: &Entity<Project>, worktree_id: WorktreeId, cx: &App) -> bool {
    // Read only: a device asking must not judge a folder on the computer.
    TrustedWorktrees::try_get_global(cx).is_none_or(|trust| {
        let worktree_store = project.read(cx).worktree_store();
        trust.read(cx).is_trusted(&worktree_store, worktree_id, cx)
    })
}

/// Starts answering a `terminal_open` or an `agent_open`, and hands back the
/// answer to come.
///
/// The opening runs detached, in a task of its own and never inside an update
/// of the host: what it calls reaches workspaces, and what it opens is
/// announced to the host. A device that hangs up, or an answer that runs out
/// of time, only drops the answer: once started, the terminal or tab still
/// arrives, the terminal panel is not left counting one that never does, and
/// the person at the screen is still told. `running` is held until the
/// opening is done, so its device cannot start another before then.
pub(crate) fn open(
    request_id: u32,
    request: OpenRequest,
    device_name: String,
    agents: Entity<AgentMirror>,
    gate: Option<OpenGate>,
    running: Box<dyn std::any::Any>,
    cx: &mut App,
) -> impl Future<Output = Result<Vec<Control>, BrowseError>> + use<> {
    let (answer, answered) = futures::channel::oneshot::channel();
    cx.spawn(async move |cx| {
        if let Some(gate) = gate {
            gate.await.ok();
        }
        let opened = open_and_announce(request_id, request, device_name, agents, cx).await;
        // The device may start another once this one is done, and not before.
        drop(running);
        answer.send(opened).ok();
    })
    .detach();
    async move {
        answered
            .await
            .unwrap_or_else(|_| Err(BrowseError::internal("the open was given up")))
    }
}

/// Opens what was asked for, then announces it on screen and in the log. The
/// notice and the log line come only once something was opened.
async fn open_and_announce(
    request_id: u32,
    request: OpenRequest,
    device_name: String,
    agents: Entity<AgentMirror>,
    cx: &mut AsyncApp,
) -> Result<Vec<Control>, BrowseError> {
    let (OpenRequest::Terminal { worktree_id } | OpenRequest::Agent { worktree_id, .. }) = &request;
    let root = cx.update(|cx| find_root(worktree_id, cx))?;
    let project = project_label(&root.scope);
    let directory = root.scope.path.clone();
    match request {
        OpenRequest::Terminal { .. } => {
            let opening = in_window(&root, cx, |workspace, window, cx| {
                let panel = workspace.read(cx).panel::<TerminalPanel>(cx)?;
                Some(panel.update(cx, |panel, cx| {
                    panel.add_terminal_shell(Some(directory), RevealStrategy::NoFocus, window, cx)
                }))
            })?;
            let terminal = opening.await.map_err(|_| {
                log::warn!("a terminal could not be started for a device");
                BrowseError::internal("the terminal could not be started")
            })?;
            log::info!("opened a terminal for a device");
            tell_the_screen(
                &root,
                open_toast(&device_name, Opened::Terminal, &project),
                cx,
            );
            Ok(vec![Control::TerminalOpened {
                request_id,
                terminal_id: terminal_id(terminal.entity_id()),
            }])
        }
        OpenRequest::Agent { agent, .. } => {
            let opening = in_window(&root, cx, |workspace, window, cx| {
                let origin =
                    SessionOrigin::new(SessionIntent::Untracked, None).starting_in(directory);
                Some(workspace.update(cx, |workspace, cx| {
                    // Not focused: the person at the screen may be typing.
                    AgentView::open_tracked_view(
                        workspace,
                        agent.builtin_agent_id(),
                        origin,
                        PermissionPrompts::AsConfigured,
                        false,
                        window,
                        cx,
                    )
                }))
            })?;
            let view = opening.await.ok_or_else(not_found)?;
            log::info!("opened an agent for a device");
            tell_the_screen(&root, open_toast(&device_name, Opened::Agent, &project), cx);
            // Listed under this id until its CLI's terminal starts, and under
            // the terminal's from then on.
            let agent_id = cx.update(|cx| {
                agents
                    .read(cx)
                    .agent_id_of(view.entity_id(), cx)
                    .unwrap_or_else(|| agent_id_without_terminal(view.entity_id()))
            });
            Ok(vec![Control::AgentOpened {
                request_id,
                agent_id,
            }])
        }
    }
}

/// Runs `open` in the window and workspace `root` is open in. `not_found` if
/// the window or the workspace has gone, or `open` finds nothing to open with.
fn in_window<R>(
    root: &OpenRoot,
    cx: &mut AsyncApp,
    open: impl FnOnce(&Entity<Workspace>, &mut gpui::Window, &mut App) -> Option<Task<R>>,
) -> Result<Task<R>, BrowseError> {
    let workspace = root.workspace.clone();
    // Not `WindowHandle::update`: that holds the window's root view for the
    // whole call, and the workspace code reaches back for it.
    AnyWindowHandle::from(root.window)
        .update(cx, |_, window, cx| open(&workspace.upgrade()?, window, cx))
        .log_err()
        .flatten()
        .ok_or_else(not_found)
}
