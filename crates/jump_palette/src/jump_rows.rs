//! What the jump palette lists, the order it lists it in, and how each entry is
//! gone to. Everything here is read from memory.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use agent_ui::AgentView;
use browser_ui::BrowserView;
use gpui::{
    AnyWindowHandle, App, Context, Entity, EntityId, Global, SharedString, WeakEntity, Window,
    WindowHandle,
};
use i18n::t;
use project::Project;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use util::paths::PathExt as _;
use workspace::{
    MultiWorkspace, Pane, PathList, SerializedWorkspaceLocation, Toast, Workspace,
    item::{ItemHandle, WeakItemHandle},
    notifications::NotificationId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Agent,
    Terminal,
    Browser,
    File,
    Tab,
    Worktree,
    RecentProject,
}

impl Kind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Agent => t("Agent"),
            Self::Terminal => t("Terminal"),
            Self::Browser => t("Browser"),
            Self::File => t("File"),
            Self::Tab => t("Tab"),
            Self::Worktree => t("Worktree"),
            Self::RecentProject => t("Recent project"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentState {
    WaitsForYou,
    Working,
    Done,
}

impl AgentState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::WaitsForYou => t("Waits for you"),
            Self::Working => t("Working"),
            Self::Done => t("Done"),
        }
    }
}

/// What an entry is, so that the selection can follow it as the list changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RowKey {
    Tab(EntityId),
    Worktree { host: Option<String>, path: PathBuf },
    Recent(workspace::WorkspaceId),
}

#[derive(Clone)]
pub(crate) enum Target {
    Tab {
        workspace: WeakEntity<Workspace>,
        item: Arc<dyn WeakItemHandle>,
    },
    Worktree {
        /// A workspace of the same repository, to open the worktree from.
        source: WeakEntity<Workspace>,
        host: Option<String>,
        path: PathBuf,
        name: String,
    },
    Recent(Recent),
}

#[derive(Clone)]
pub(crate) struct Recent {
    pub(crate) id: workspace::WorkspaceId,
    pub(crate) location: SerializedWorkspaceLocation,
    pub(crate) paths: PathList,
}

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) key: RowKey,
    pub(crate) kind: Kind,
    pub(crate) title: SharedString,
    pub(crate) project: SharedString,
    pub(crate) branch: SharedString,
    pub(crate) state: Option<AgentState>,
    pub(crate) target: Target,
}

impl Row {
    /// Whether the two would be drawn the same.
    pub(crate) fn looks_like(&self, other: &Self) -> bool {
        self.key == other.key
            && self.kind == other.kind
            && self.title == other.title
            && self.project == other.project
            && self.branch == other.branch
            && self.state == other.state
    }

    /// What typed words are matched against.
    pub(crate) fn search_text(&self) -> String {
        format!("{} {} {}", self.title, self.project, self.branch)
    }
}

/// When each tab was last in front, across every window.
#[derive(Default)]
pub(crate) struct JumpHistory {
    clock: u64,
    used: HashMap<EntityId, u64>,
}

impl Global for JumpHistory {}

/// Tabs remembered at most, closed ones included.
const HISTORY_CAP: u64 = 4096;

pub(crate) fn note_use(tab: EntityId, cx: &mut App) {
    let history = cx.default_global::<JumpHistory>();
    history.clock += 1;
    let now = history.clock;
    history.used.insert(tab, now);
    if history.used.len() as u64 > HISTORY_CAP {
        // Every entry has its own tick, so this leaves half of them.
        history.used.retain(|_, at| *at + HISTORY_CAP / 2 > now);
    }
}

fn used(key: &RowKey, cx: &App) -> u64 {
    match key {
        RowKey::Tab(id) => cx
            .try_global::<JumpHistory>()
            .and_then(|history| history.used.get(id).copied())
            .unwrap_or(0),
        _ => 0,
    }
}

/// Agents waiting for the user first, then the most recently used; what has
/// never been used keeps the order it was gathered in: tabs, worktrees, recent
/// projects.
fn order(rows: &mut [Row], cx: &App) {
    rows.sort_by_cached_key(|row| {
        let waiting = match row.state {
            Some(AgentState::WaitsForYou) => 0,
            Some(AgentState::Done) => 1,
            _ => 2,
        };
        (waiting, std::cmp::Reverse(used(&row.key, cx)))
    });
}

/// Every workspace of every window.
fn workspaces(cx: &App) -> Vec<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .filter_map(|window| {
            let multi_workspace = window.read(cx).ok()?;
            Some(
                multi_workspace
                    .workspaces()
                    .map(|workspace| (window, workspace.clone()))
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect()
}

fn host_of(project: &Project, cx: &App) -> Option<String> {
    project
        .remote_connection_options(cx)
        .map(|options| options.display_name())
}

fn location_host(location: &SerializedWorkspaceLocation) -> Option<String> {
    match location {
        SerializedWorkspaceLocation::Local => None,
        SerializedWorkspaceLocation::Remote(options) => Some(options.display_name()),
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn project_name(workspace: &Workspace, cx: &App) -> SharedString {
    let names = workspace
        .root_paths(cx)
        .iter()
        .map(|path| file_name(path))
        .collect::<Vec<_>>()
        .join(", ");
    match host_of(workspace.project().read(cx), cx) {
        Some(host) => format!("{names} ({host})").into(),
        None => names.into(),
    }
}

fn branch_name(project: &Entity<Project>, cx: &App) -> SharedString {
    project
        .read(cx)
        .active_repository(cx)
        .and_then(|repository| {
            repository
                .read(cx)
                .branch
                .as_ref()
                .map(|branch| branch.name().to_string())
        })
        .unwrap_or_default()
        .into()
}

pub(crate) fn collect(recents: &[Recent], cx: &App) -> Vec<Row> {
    let workspaces = workspaces(cx);
    let mut rows = Vec::new();
    for (_, workspace) in &workspaces {
        tab_rows(workspace, &mut rows, cx);
    }
    let mut seen = HashSet::new();
    for (_, workspace) in &workspaces {
        worktree_rows(workspace, &mut seen, &mut rows, cx);
    }
    let open: Vec<(Option<String>, PathList)> = workspaces
        .iter()
        .map(|(_, workspace)| {
            let workspace = workspace.read(cx);
            (
                host_of(workspace.project().read(cx), cx),
                PathList::new(&workspace.root_paths(cx)),
            )
        })
        .collect();
    rows.extend(
        recents
            .iter()
            .filter(|recent| {
                let host = location_host(&recent.location);
                !open.iter().any(|(open_host, paths)| {
                    *open_host == host && paths.paths() == recent.paths.paths()
                })
            })
            .map(recent_row),
    );
    order(&mut rows, cx);
    rows
}

fn tab_rows(workspace: &Entity<Workspace>, rows: &mut Vec<Row>, cx: &App) {
    let weak = workspace.downgrade();
    let workspace = workspace.read(cx);
    let project = project_name(workspace, cx);
    let branch = branch_name(workspace.project(), cx);
    let docked = workspace
        .panel::<TerminalPanel>(cx)
        .map(|panel| {
            panel
                .read(cx)
                .panes()
                .into_iter()
                .cloned()
                .collect::<Vec<Entity<Pane>>>()
        })
        .unwrap_or_default();
    for pane in workspace.panes().iter().chain(&docked) {
        for item in pane.read(cx).items() {
            let (kind, title, state) = describe(item.as_ref(), cx);
            rows.push(Row {
                key: RowKey::Tab(item.item_id()),
                kind,
                title,
                project: project.clone(),
                branch: branch.clone(),
                state,
                target: Target::Tab {
                    workspace: weak.clone(),
                    item: Arc::from(item.downgrade_item()),
                },
            });
        }
    }
}

fn describe(item: &dyn ItemHandle, cx: &App) -> (Kind, SharedString, Option<AgentState>) {
    if let Some(agent) = item.downcast::<AgentView>() {
        let agent = agent.read(cx);
        let state = if agent.awaiting_approval() {
            Some(AgentState::WaitsForYou)
        } else if agent.is_answering() {
            Some(AgentState::Working)
        } else if agent.has_unread_turn() {
            Some(AgentState::Done)
        } else {
            None
        };
        return (Kind::Agent, agent.tab_label(), state);
    }
    let kind = if item.downcast::<TerminalView>().is_some() {
        Kind::Terminal
    } else if item.downcast::<BrowserView>().is_some() {
        Kind::Browser
    } else if let Some(path) = item.project_path(cx)
        && !path.path.is_empty()
    {
        // The path says which of two files of the same name this is.
        return (Kind::File, path.path.as_unix_str().to_string().into(), None);
    } else {
        Kind::Tab
    };
    (kind, item.tab_content_text(0, cx), None)
}

fn worktree_rows(
    workspace: &Entity<Workspace>,
    seen: &mut HashSet<(Option<String>, PathBuf)>,
    rows: &mut Vec<Row>,
    cx: &App,
) {
    let source = workspace.downgrade();
    let project = workspace.read(cx).project().read(cx);
    let host = host_of(project, cx);
    let mut repositories: Vec<_> = project.repositories(cx).values().collect();
    repositories.sort_by_key(|repository| repository.read(cx).work_directory_abs_path.clone());
    for repository in repositories {
        let repository = repository.read(cx);
        let main = repository.original_repo_abs_path.to_path_buf();
        let current = (
            repository.work_directory_abs_path.to_path_buf(),
            repository
                .branch
                .as_ref()
                .map(|branch| branch.name().to_string()),
        );
        let mut trees = vec![current];
        trees.extend(
            repository
                .linked_worktrees()
                .iter()
                .filter(|worktree| !worktree.is_bare && !worktree.is_prunable)
                .map(|worktree| {
                    (
                        worktree.path.clone(),
                        worktree.branch_name().map(str::to_string),
                    )
                }),
        );
        if !trees.iter().any(|(path, _)| *path == main) {
            trees.push((main.clone(), None));
        }
        let mut project_name = file_name(&main);
        if let Some(host) = &host {
            project_name = format!("{project_name} ({host})");
        }
        for (path, branch) in trees {
            if !seen.insert((host.clone(), path.clone())) {
                continue;
            }
            let name = file_name(&path);
            rows.push(Row {
                key: RowKey::Worktree {
                    host: host.clone(),
                    path: path.clone(),
                },
                kind: Kind::Worktree,
                title: name.clone().into(),
                project: project_name.clone().into(),
                branch: branch.unwrap_or_default().into(),
                state: None,
                target: Target::Worktree {
                    source: source.clone(),
                    host: host.clone(),
                    path,
                    name,
                },
            });
        }
    }
}

fn recent_row(recent: &Recent) -> Row {
    let names = recent
        .paths
        .ordered_paths()
        .map(|path| file_name(path))
        .collect::<Vec<_>>()
        .join(", ");
    let mut folders = recent
        .paths
        .ordered_paths()
        .map(|path| path.compact().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    if let Some(host) = location_host(&recent.location) {
        folders = format!("{folders} ({host})");
    }
    Row {
        key: RowKey::Recent(recent.id),
        kind: Kind::RecentProject,
        title: names.into(),
        project: folders.into(),
        branch: SharedString::default(),
        state: None,
        target: Target::Recent(recent.clone()),
    }
}

/// Goes to `target`. Called with no window being updated.
pub(crate) fn jump(target: Target, origin: AnyWindowHandle, cx: &mut App) {
    match target {
        Target::Tab { workspace, item } => {
            let (Some(workspace), Some(item)) = (workspace.upgrade(), item.upgrade()) else {
                say(origin, t("That tab was closed."), cx);
                return;
            };
            let still_open = go_to_workspace(&workspace, cx, |workspace, window, cx| {
                activate_tab(workspace, item.as_ref(), window, cx)
            });
            if still_open != Some(true) {
                say(origin, t("That tab was closed."), cx);
            }
        }
        Target::Worktree {
            source,
            host,
            path,
            name,
        } => open_worktree(source, host, path, name, origin, cx),
        Target::Recent(recent) => open_recent(recent, origin, cx),
    }
}

/// Brings the window holding `workspace` to the front, with `workspace` the one
/// it shows, and runs `then` there. `None` when no window holds it any more.
fn go_to_workspace<T>(
    workspace: &Entity<Workspace>,
    cx: &mut App,
    then: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> T,
) -> Option<T> {
    let (window, _) = workspaces(cx)
        .into_iter()
        .find(|(_, open)| open == workspace)?;
    let done = window.update(cx, |multi_workspace, window, cx| {
        window.activate_window();
        multi_workspace.activate(workspace.clone(), None, window, cx);
        workspace.update(cx, |workspace, cx| then(workspace, window, cx))
    });
    match done {
        Ok(done) => {
            cx.activate(true);
            Some(done)
        }
        Err(error) => {
            log::warn!("jumping to another window failed: {error:#}");
            None
        }
    }
}

fn activate_tab(
    workspace: &mut Workspace,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if workspace.activate_item(item, true, true, window, cx) {
        return true;
    }
    let Some(panel) = workspace.panel::<TerminalPanel>(cx) else {
        return false;
    };
    let holding = panel.read(cx).panes().into_iter().find_map(|pane| {
        let index = pane.read(cx).index_for_item(item)?;
        Some((pane.clone(), index))
    });
    let Some((pane, index)) = holding else {
        return false;
    };
    workspace.focus_panel::<TerminalPanel>(window, cx);
    pane.update(cx, |pane, cx| {
        pane.activate_item(index, true, true, window, cx)
    });
    true
}

fn open_worktree(
    source: WeakEntity<Workspace>,
    host: Option<String>,
    path: PathBuf,
    name: String,
    origin: AnyWindowHandle,
    cx: &mut App,
) {
    let open = workspaces(cx).into_iter().find(|(_, workspace)| {
        let workspace = workspace.read(cx);
        host_of(workspace.project().read(cx), cx) == host
            && workspace
                .root_paths(cx)
                .iter()
                .any(|root| root.as_ref() == path)
    });
    if let Some((_, workspace)) = open {
        go_to_workspace(&workspace, cx, |_, _, _| {});
        return;
    }
    let source = source.upgrade().filter(|source| {
        source
            .read(cx)
            .project()
            .read(cx)
            .repositories(cx)
            .values()
            .any(|repository| {
                let repository = repository.read(cx);
                repository.original_repo_abs_path.as_ref() == path
                    || repository
                        .linked_worktrees()
                        .iter()
                        .any(|worktree| worktree.path == path && !worktree.is_prunable)
            })
    });
    let Some(source) = source else {
        say(origin, t("That worktree was removed."), cx);
        return;
    };
    let action = zode_actions::SwitchWorktree {
        path,
        display_name: name,
        agent: None,
    };
    go_to_workspace(&source, cx, |workspace, window, cx| {
        git_ui::worktree_service::handle_switch_worktree(workspace, &action, window, None, cx)
    });
}

fn open_recent(recent: Recent, origin: AnyWindowHandle, cx: &mut App) {
    let host = location_host(&recent.location);
    let open = workspaces(cx).into_iter().find(|(_, workspace)| {
        let workspace = workspace.read(cx);
        host_of(workspace.project().read(cx), cx) == host
            && PathList::new(&workspace.root_paths(cx)).paths() == recent.paths.paths()
    });
    if let Some((_, workspace)) = open {
        go_to_workspace(&workspace, cx, |_, _, _| {});
        return;
    }
    let opened = origin.update(cx, |_, window, cx| {
        let Some(Some(multi_workspace)) = window.root::<MultiWorkspace>() else {
            return;
        };
        let workspace = multi_workspace.read(cx).workspace().clone();
        recent_projects::sidebar_recent_projects::open_recent_workspace(
            &workspace,
            &recent.location,
            &recent.paths,
            window,
            cx,
        );
    });
    if let Err(error) = opened {
        log::warn!("opening a recent project failed: {error:#}");
    }
}

struct JumpFailed;

/// Says, in the window the palette was opened from, why nothing happened.
fn say(origin: AnyWindowHandle, message: &'static str, cx: &mut App) {
    let Some(window) = origin.downcast::<MultiWorkspace>() else {
        return;
    };
    let shown = window.update(cx, |multi_workspace, _, cx| {
        multi_workspace.workspace().update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(NotificationId::unique::<JumpFailed>(), message).autohide(),
                cx,
            )
        })
    });
    if let Err(error) = shown {
        log::debug!("the window to report in is gone: {error:#}");
    }
}
