use crate::askpass_modal::AskPassModal;
use crate::commit_modal::CommitModal;
use crate::commit_tooltip::CommitTooltip;
use crate::commit_view::CommitView;
use crate::git_panel_settings::GitPanelScrollbarAccessor;
use crate::image_diff_view::{ImageDiffView, is_only_a_picture};
use crate::project_diff::{self, BranchDiff, Diff, ProjectDiff};
use crate::pull_request_host::{pull_request_host, write_pull_request_description};
use crate::push_destination::{self, PushDestination};
use crate::remote_output::{self, RemoteAction};
use crate::{branch_picker, picker_prompt, render_remote_button};
use crate::{file_history_view::FileHistoryView, git_panel_settings::GitPanelSettings};
use alacritty_terminal::vte::ansi;
use anyhow::Context as _;
use askpass::AskPassDelegate;
use collections::{BTreeMap, HashMap, HashSet};
use db::kvp::KeyValueStore;
use editor::{
    Direction, Editor, EditorElement, EditorMode, MultiBuffer, MultiBufferOffset,
    actions::ExpandAllDiffHunks,
};
use editor::{EditorStyle, RewrapOptions};
use file_icons::FileIcons;
use git::commit::ParsedCommitMessage;
use git::repository::{
    Branch, CommitDetails, CommitOptions, CommitSummary, FetchOptions, FileVersion,
    GitCommitTemplate, LogOrder, LogSource, PushOptions, Remote, RemoteCommandOutput, ResetMode,
    Upstream, UpstreamTracking, UpstreamTrackingStatus,
};
use git::stash::GitStash;
use git::status::{DiffStat, StageStatus};
use git::{Amend, Signoff, ToggleStaged, repository::RepoPath, status::FileStatus};
use git::{
    DiscardAllChanges, ExpandCommitEditor, GitHostingProviderRegistry, RestoreTrackedFiles,
    StageAll, StashAll, StashApply, StashPop, TrashUntrackedFiles, UnstageAll,
};
use gpui::{
    Action, Anchor, AsyncWindowContext, Bounds, ClickEvent, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, KeyContext, MouseButton, MouseDownEvent, Point,
    PromptLevel, ScrollStrategy, Subscription, Task, TextStyle, UniformListScrollHandle,
    WeakEntity, actions, anchored, deferred, point, size, uniform_list,
};
use i18n::{mark, t, tr, tr_message};
use itertools::Itertools;
use language::{Buffer, File};
use menu;
use multi_buffer::ExcerptBoundaryInfo;
use notifications::status_toast::StatusToast;
use panel::{PanelHeader, panel_button, panel_filled_button, panel_icon_button};
use project::{
    Fs, Project, ProjectPath,
    git_store::{GitStoreEvent, Repository, RepositoryEvent, RepositoryId, pending_op},
    project_settings::{GitPathStyle, ProjectSettings},
};
use proto::RpcError;
use serde::{Deserialize, Serialize};
use settings::{Settings, SettingsStore, StatusStyle};
use smallvec::SmallVec;
use std::future::Future;
use std::ops::Range;
use std::path::Path;
use std::{sync::Arc, time::Duration, usize};
use strum::{IntoEnumIterator, VariantNames};
use theme_settings::ThemeSettings;
use time::OffsetDateTime;
use ui::{
    ButtonLike, Checkbox, ContextMenu, ElevationIndex, FieldColors, IndentGuideColors, PopoverMenu,
    RenderedIndentGuide, ScrollAxes, Scrollbars, Tooltip, WithScrollbar, button_lift_shadows,
    design_metrics::commit_box, prelude::*,
};
use util::paths::PathStyle;
use util::{ResultExt, TryFutureExt, maybe};
use workspace::SERIALIZATION_THROTTLE_TIME;
use workspace::{
    ToggleZoom, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::{
        DetachAndPromptErr, NotificationId, NotifyResultExt, show_app_notification,
        simple_message_notification::MessageNotification,
    },
};

mod agent_fixes;
mod commit_message_agent;
mod commits_section;
mod graph_section;
mod panel_section;
mod paused_operation;
mod render_commit_box;
mod render_entries;
mod render_header;
mod status_letter;

use graph_section::GraphSectionState;
use panel_section::{DrawnHeight, PanelSection, SECTION_HEADER_HEIGHT, section_resize_handle};
pub use paused_operation::report_operation;

actions!(
    git_panel,
    [
        /// Closes the git panel.
        Close,
        /// Toggles the git panel.
        Toggle,
        /// Toggles focus on the git panel.
        ToggleFocus,
        /// Opens the git panel menu.
        OpenMenu,
        /// Focuses on the commit message editor.
        FocusEditor,
        /// Focuses on the changes list.
        FocusChanges,
        /// Select next git panel menu item, and show it in the diff view
        NextEntry,
        /// Select previous git panel menu item, and show it in the diff view
        PreviousEntry,
        /// Select first git panel menu item, and show it in the diff view
        FirstEntry,
        /// Select last git panel menu item, and show it in the diff view
        LastEntry,
        /// Toggles automatic co-author suggestions.
        /// Toggles sorting entries by path vs status.
        ToggleSortByPath,
        /// Toggles showing entries in tree vs flat view.
        ToggleTreeView,
        /// Expands the selected entry to show its children.
        ExpandSelectedEntry,
        /// Collapses the selected entry to hide its children.
        CollapseSelectedEntry,
    ]
);

actions!(
    git_graph,
    [
        /// Opens the Git Graph Tab.
        Open,
    ]
);

/// Opens the Git Graph Tab at a specific commit.
#[derive(Clone, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = git_graph)]
pub struct OpenAtCommit {
    pub sha: String,
}

fn prompt<T>(
    msg: &str,
    detail: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Task<anyhow::Result<T>>
where
    T: IntoEnumIterator + VariantNames + 'static,
{
    let buttons = T::VARIANTS
        .iter()
        .map(|variant| match *variant {
            "Cancel" => gpui::PromptButton::cancel(t("Cancel")),
            "Trash" => gpui::PromptButton::new(t("Trash")),
            "Uncommit" => gpui::PromptButton::new(t("Uncommit")),
            "Restore Tracked Files" => gpui::PromptButton::new(t("Restore Tracked Files")),
            "Discard All Changes" => gpui::PromptButton::new(t("Discard All Changes")),
            other => gpui::PromptButton::new(other),
        })
        .collect::<Vec<_>>();
    let rx = window.prompt(PromptLevel::Info, msg, detail, &buttons, cx);
    cx.spawn(async move |_| Ok(T::iter().nth(rx.await?).unwrap()))
}

#[derive(strum::EnumIter, strum::VariantNames)]
#[strum(serialize_all = "title_case")]
enum TrashCancel {
    Trash,
    Cancel,
}

struct GitMenuState {
    has_tracked_changes: bool,
    has_staged_changes: bool,
    has_unstaged_changes: bool,
    has_new_changes: bool,
    has_discardable_changes: bool,
    sort_by_path: bool,
    has_stash_items: bool,
    tree_view: bool,
    /// The commit row that used to carry Uncommit, Branch Diff and Open Git Graph is gone;
    /// these re-home the affordances it held.
    can_uncommit: bool,
    show_branch_diff: bool,
}

fn git_panel_context_menu(
    focus_handle: FocusHandle,
    state: GitMenuState,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |context_menu, _, _| {
        context_menu
            .context(focus_handle)
            .action_disabled_when(
                !state.has_unstaged_changes,
                t("Stage All"),
                StageAll.boxed_clone(),
            )
            .action_disabled_when(
                !state.has_staged_changes,
                t("Unstage All"),
                UnstageAll.boxed_clone(),
            )
            .separator()
            .action_disabled_when(
                !(state.has_new_changes || state.has_tracked_changes),
                t("Stash All"),
                StashAll.boxed_clone(),
            )
            .action_disabled_when(
                !state.has_stash_items,
                t("Stash Pop"),
                StashPop.boxed_clone(),
            )
            .action(t("View Stash"), zode_actions::git::ViewStash.boxed_clone())
            .separator()
            .action(t("Open Diff"), project_diff::Diff.boxed_clone())
            .when(state.show_branch_diff, |this| {
                this.action(t("View Branch Diff"), BranchDiff.boxed_clone())
            })
            .action_disabled_when(
                !state.can_uncommit,
                t("Uncommit"),
                git::Uncommit.boxed_clone(),
            )
            .separator()
            .action_disabled_when(
                !state.has_tracked_changes,
                t("Discard Tracked Changes"),
                RestoreTrackedFiles.boxed_clone(),
            )
            .destructive_entry()
            .action_disabled_when(
                !state.has_new_changes,
                t("Trash Untracked Files"),
                TrashUntrackedFiles.boxed_clone(),
            )
            .destructive_entry()
            .action_disabled_when(
                !state.has_discardable_changes,
                t("Discard All Changes…"),
                DiscardAllChanges.boxed_clone(),
            )
            .destructive_entry()
            .separator()
            .entry(
                if state.tree_view {
                    t("Flat View")
                } else {
                    t("Tree View")
                },
                Some(Box::new(ToggleTreeView)),
                move |window, cx| window.dispatch_action(Box::new(ToggleTreeView), cx),
            )
            .when(!state.tree_view, |this| {
                this.entry(
                    if state.sort_by_path {
                        t("Sort by Status")
                    } else {
                        t("Sort by Path")
                    },
                    Some(Box::new(ToggleSortByPath)),
                    move |window, cx| window.dispatch_action(Box::new(ToggleSortByPath), cx),
                )
            })
    })
}

const GIT_PANEL_KEY: &str = "GitPanel";

const UPDATE_DEBOUNCE: Duration = Duration::from_millis(50);
// TODO: We should revise this part. It seems the indentation width is not aligned with the one in project panel
const TREE_INDENT: f32 = 16.0;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<GitPanel>(window, cx);
    });
    workspace.register_action(|workspace, _: &Toggle, window, cx| {
        if !workspace.toggle_panel_focus::<GitPanel>(window, cx) {
            workspace.close_panel::<GitPanel>(window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ExpandCommitEditor, window, cx| {
        CommitModal::toggle(workspace, None, window, cx)
    });
    workspace.register_action(|workspace, _: &git::Init, window, cx| {
        if let Some(panel) = workspace.panel::<GitPanel>(cx) {
            panel.update(cx, |panel, cx| panel.git_init(window, cx));
        }
    });
}

#[derive(Debug, Clone)]
pub enum Event {
    Focus,
}

#[derive(Serialize, Deserialize)]
struct SerializedGitPanel {
    #[serde(default)]
    amend_pending: bool,
    #[serde(default)]
    signoff_enabled: bool,
    /// `None` in blobs written before collapsible sections existed.
    #[serde(default)]
    section_collapse: Option<SectionCollapseState>,
    /// Height of the `Commits` section in pixels, `None` before it was ever resized.
    #[serde(default)]
    commits_section_height: Option<f32>,
    #[serde(default)]
    graph_section_height: Option<f32>,
    /// `None` until the `Repositories` section is first resized, and in older blobs.
    #[serde(default)]
    repositories_section_height: Option<f32>,
}

// The enum mirrors `SectionCollapseState`, which persists all four sections so that a fold
// state written by a later phase survives a downgrade. Only `Changes` has a section to toggle
// today; `Repositories`, `Graph`, and `Commits` gain theirs in phases 03, 05, and 04.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelSectionKind {
    Repositories,
    Changes,
    Graph,
    Commits,
}

/// Per-section fold state, where `true` means collapsed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default)]
struct SectionCollapseState {
    repositories: bool,
    changes: bool,
    graph: bool,
    commits: bool,
}

impl Default for SectionCollapseState {
    fn default() -> Self {
        Self {
            repositories: false,
            changes: false,
            // Both collapsed by default so opening the panel never pays for a log fetch. The graph
            // and the commit list share one cache, and `Repository`'s fetch for it runs `git log`
            // with no `--max-count` — it streams the branch's whole history. Until that can be
            // limited, having either section open by default would make every panel open pay for
            // the entire history of the branch.
            graph: true,
            commits: true,
        }
    }
}

impl SectionCollapseState {
    fn is_expanded(&self, kind: PanelSectionKind) -> bool {
        !match kind {
            PanelSectionKind::Repositories => self.repositories,
            PanelSectionKind::Changes => self.changes,
            PanelSectionKind::Graph => self.graph,
            PanelSectionKind::Commits => self.commits,
        }
    }

    fn toggle(&mut self, kind: PanelSectionKind) {
        let collapsed = match kind {
            PanelSectionKind::Repositories => &mut self.repositories,
            PanelSectionKind::Changes => &mut self.changes,
            PanelSectionKind::Graph => &mut self.graph,
            PanelSectionKind::Commits => &mut self.commits,
        };
        *collapsed = !*collapsed;
    }
}

/// The two lists the panel shows, as VS Code does: what the index holds against `HEAD`, and
/// what the working tree holds against the index. A file changed on both sides is listed in
/// both, and a conflict is listed with the working tree's changes.
#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub(crate) enum Section {
    Staged,
    Changes,
}

impl Section {
    /// The lists a file with `staging` is listed in.
    fn for_staging(staging: StageStatus) -> impl Iterator<Item = Section> {
        [
            staging.has_staged().then_some(Section::Staged),
            staging.has_unstaged().then_some(Section::Changes),
        ]
        .into_iter()
        .flatten()
    }

    /// The half of `status` this list shows: the index's change for a staged row, the working
    /// tree's for the other. An untracked or conflicted file has no halves.
    fn side_of(self, status: FileStatus) -> FileStatus {
        let FileStatus::Tracked(tracked) = status else {
            return status;
        };
        match self {
            Section::Staged => FileStatus::index(tracked.index_status),
            Section::Changes => FileStatus::worktree(tracked.worktree_status),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct GitHeaderEntry {
    header: Section,
}

impl GitHeaderEntry {
    pub fn title(&self) -> &'static str {
        match self.header {
            Section::Staged => t("Staged Changes"),
            Section::Changes => t("Changes"),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum GitListEntry {
    Status(GitStatusEntry),
    TreeStatus(GitTreeStatusEntry),
    Directory(GitTreeDirEntry),
    Header(GitHeaderEntry),
}

impl GitListEntry {
    fn status_entry(&self) -> Option<&GitStatusEntry> {
        match self {
            GitListEntry::Status(entry) => Some(entry),
            GitListEntry::TreeStatus(entry) => Some(&entry.entry),
            _ => None,
        }
    }

    fn directory_entry(&self) -> Option<&GitTreeDirEntry> {
        match self {
            GitListEntry::Directory(entry) => Some(entry),
            _ => None,
        }
    }

    /// Returns the tree indentation depth for this entry.
    fn depth(&self) -> usize {
        match self {
            GitListEntry::Directory(dir) => dir.depth,
            GitListEntry::TreeStatus(status) => status.depth,
            _ => 0,
        }
    }
}

enum GitPanelViewMode {
    Flat,
    Tree(TreeViewState),
}

impl GitPanelViewMode {
    fn from_settings(cx: &App) -> Self {
        if GitPanelSettings::get_global(cx).tree_view {
            GitPanelViewMode::Tree(TreeViewState::default())
        } else {
            GitPanelViewMode::Flat
        }
    }

    fn tree_state(&self) -> Option<&TreeViewState> {
        match self {
            GitPanelViewMode::Tree(state) => Some(state),
            GitPanelViewMode::Flat => None,
        }
    }

    fn tree_state_mut(&mut self) -> Option<&mut TreeViewState> {
        match self {
            GitPanelViewMode::Tree(state) => Some(state),
            GitPanelViewMode::Flat => None,
        }
    }
}

#[derive(Default)]
struct TreeViewState {
    // Maps visible index to actual entry index.
    // Length equals the number of visible entries.
    // This is needed because some entries (like collapsed directories) may be hidden.
    logical_indices: Vec<usize>,
    expanded_dirs: HashMap<TreeKey, bool>,
    directory_descendants: HashMap<TreeKey, Vec<GitStatusEntry>>,
}

impl TreeViewState {
    fn build_tree_entries(
        &mut self,
        section: Section,
        mut entries: Vec<GitStatusEntry>,
        seen_directories: &mut HashSet<TreeKey>,
    ) -> Vec<(GitListEntry, bool)> {
        if entries.is_empty() {
            return Vec::new();
        }

        entries.sort_by(|a, b| a.repo_path.cmp(&b.repo_path));

        let mut root = TreeNode::default();
        for entry in entries {
            let components: Vec<&str> = entry.repo_path.components().collect();
            if components.is_empty() {
                root.files.push(entry);
                continue;
            }

            let mut current = &mut root;
            let mut current_path = String::new();

            for (ix, component) in components.iter().enumerate() {
                if ix == components.len() - 1 {
                    current.files.push(entry.clone());
                } else {
                    if !current_path.is_empty() {
                        current_path.push('/');
                    }
                    current_path.push_str(component);
                    let dir_path = RepoPath::new(&current_path)
                        .expect("repo path from status entry component");

                    let component = SharedString::from(component.to_string());

                    current = current
                        .children
                        .entry(component.clone())
                        .or_insert_with(|| TreeNode {
                            name: component,
                            path: Some(dir_path),
                            ..Default::default()
                        });
                }
            }
        }

        let (flattened, _) = self.flatten_tree(&root, section, 0, seen_directories);
        flattened
    }

    fn flatten_tree(
        &mut self,
        node: &TreeNode,
        section: Section,
        depth: usize,
        seen_directories: &mut HashSet<TreeKey>,
    ) -> (Vec<(GitListEntry, bool)>, Vec<GitStatusEntry>) {
        let mut all_statuses = Vec::new();
        let mut flattened = Vec::new();

        for child in node.children.values() {
            let (terminal, name) = Self::compact_directory_chain(child);
            let Some(path) = terminal.path.clone().or_else(|| child.path.clone()) else {
                continue;
            };
            let (child_flattened, mut child_statuses) =
                self.flatten_tree(terminal, section, depth + 1, seen_directories);
            let key = TreeKey { section, path };
            let expanded = *self.expanded_dirs.get(&key).unwrap_or(&true);
            self.expanded_dirs.entry(key.clone()).or_insert(true);
            seen_directories.insert(key.clone());

            self.directory_descendants
                .insert(key.clone(), child_statuses.clone());

            flattened.push((
                GitListEntry::Directory(GitTreeDirEntry {
                    key,
                    name,
                    depth,
                    expanded,
                }),
                true,
            ));

            if expanded {
                flattened.extend(child_flattened);
            } else {
                flattened.extend(child_flattened.into_iter().map(|(child, _)| (child, false)));
            }

            all_statuses.append(&mut child_statuses);
        }

        for file in &node.files {
            all_statuses.push(file.clone());
            flattened.push((
                GitListEntry::TreeStatus(GitTreeStatusEntry {
                    entry: file.clone(),
                    depth,
                }),
                true,
            ));
        }

        (flattened, all_statuses)
    }

    fn compact_directory_chain(mut node: &TreeNode) -> (&TreeNode, SharedString) {
        let mut parts = vec![node.name.clone()];
        while node.files.is_empty() && node.children.len() == 1 {
            let Some(child) = node.children.values().next() else {
                continue;
            };
            if child.path.is_none() {
                break;
            }
            parts.push(child.name.clone());
            node = child;
        }
        let name = parts.join("/");
        (node, SharedString::from(name))
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct GitTreeStatusEntry {
    entry: GitStatusEntry,
    depth: usize,
}

#[derive(Debug, PartialEq, Eq, Clone, Hash)]
struct TreeKey {
    section: Section,
    path: RepoPath,
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct GitTreeDirEntry {
    key: TreeKey,
    name: SharedString,
    depth: usize,
    // staged_state: ToggleState,
    expanded: bool,
}

#[derive(Default)]
struct TreeNode {
    name: SharedString,
    path: Option<RepoPath>,
    children: BTreeMap<SharedString, TreeNode>,
    files: Vec<GitStatusEntry>,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct GitStatusEntry {
    pub(crate) repo_path: RepoPath,
    pub(crate) status: FileStatus,
    pub(crate) staging: StageStatus,
    pub(crate) diff_stat: Option<DiffStat>,
    /// The list this row is in. A file staged in part has a row in each.
    pub(crate) section: Section,
}

impl GitStatusEntry {
    fn display_name(&self, path_style: PathStyle) -> String {
        self.repo_path
            .file_name()
            .map(|name| name.to_owned())
            .unwrap_or_else(|| self.repo_path.display(path_style).to_string())
    }

    fn parent_dir(&self, path_style: PathStyle) -> Option<String> {
        self.repo_path
            .parent()
            .map(|parent| parent.display(path_style).to_string())
    }
}

struct TruncatedPatch {
    header: String,
    hunks: Vec<String>,
    hunks_to_keep: usize,
}

impl TruncatedPatch {
    fn from_unified_diff(patch_str: &str) -> Option<Self> {
        let lines: Vec<&str> = patch_str.lines().collect();
        if lines.len() < 2 {
            return None;
        }
        let header = format!("{}\n{}\n", lines[0], lines[1]);
        let mut hunks = Vec::new();
        let mut current_hunk = String::new();
        for line in &lines[2..] {
            if line.starts_with("@@") {
                if !current_hunk.is_empty() {
                    hunks.push(current_hunk);
                }
                current_hunk = format!("{}\n", line);
            } else if !current_hunk.is_empty() {
                current_hunk.push_str(line);
                current_hunk.push('\n');
            }
        }
        if !current_hunk.is_empty() {
            hunks.push(current_hunk);
        }
        if hunks.is_empty() {
            return None;
        }
        let hunks_to_keep = hunks.len();
        Some(TruncatedPatch {
            header,
            hunks,
            hunks_to_keep,
        })
    }
    fn calculate_size(&self) -> usize {
        let mut size = self.header.len();
        for (i, hunk) in self.hunks.iter().enumerate() {
            if i < self.hunks_to_keep {
                size += hunk.len();
            }
        }
        size
    }
    fn to_string(&self) -> String {
        let mut out = self.header.clone();
        for (i, hunk) in self.hunks.iter().enumerate() {
            if i < self.hunks_to_keep {
                out.push_str(hunk);
            }
        }
        let skipped_hunks = self.hunks.len() - self.hunks_to_keep;
        if skipped_hunks > 0 {
            out.push_str(&format!("[...skipped {} hunks...]\n", skipped_hunks));
        }
        out
    }
}

pub struct GitPanel {
    pub(crate) active_repository: Option<Entity<Repository>>,
    pub(crate) commit_editor: Entity<Editor>,
    conflicted_count: usize,
    conflicted_staged_count: usize,
    entries: Vec<GitListEntry>,
    view_mode: GitPanelViewMode,
    entries_indices: HashMap<RepoPath, usize>,
    single_staged_entry: Option<GitStatusEntry>,
    single_tracked_entry: Option<GitStatusEntry>,
    focus_handle: FocusHandle,
    fs: Arc<dyn Fs>,
    new_count: usize,
    entry_count: usize,
    changes_count: usize,
    new_staged_count: usize,
    pending_commit: Option<Task<()>>,
    failed_commit: Option<agent_fixes::FailedCommit>,
    /// A step of a paused operation being asked about or run.
    operation_step: Option<Task<()>>,
    /// An agent writing a commit message; dropping it stops the agent.
    generating_commit_message: Option<Task<()>>,
    generating_pull_request: Option<Task<()>>,
    /// Looking up which agent CLIs are installed, to offer them the first time.
    choosing_commit_message_agent: Option<Task<()>>,
    amend_pending: bool,
    original_commit_message: Option<String>,
    signoff_enabled: bool,
    pending_serialization: Task<()>,
    pub(crate) project: Entity<Project>,
    scroll_handle: UniformListScrollHandle,
    max_width_item_index: Option<usize>,
    selected_entry: Option<usize>,
    marked_entries: Vec<usize>,
    tracked_count: usize,
    tracked_staged_count: usize,
    update_visible_entries_task: Task<()>,
    pub(crate) workspace: WeakEntity<Workspace>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    modal_open: bool,
    show_placeholders: bool,
    commit_template: Option<GitCommitTemplate>,
    bulk_staging: Option<BulkStaging>,
    stash_entries: GitStash,
    section_collapse: SectionCollapseState,
    zoomed: bool,
    /// `GitStore::repositories()` is a `HashMap`, so iterating it directly would reshuffle the
    /// Repositories section on every render. This is rebuilt off the render path, on the events
    /// that change the repository set.
    sorted_repo_ids: Vec<RepositoryId>,
    /// Single-flight guard for the Repositories header's reload, and what keeps its spinner up.
    reloading_repositories: bool,
    _reload_repositories_task: Option<Task<()>>,
    /// `None` keeps the rows at their natural height, up to [`MAX_REPOSITORY_ROWS_HEIGHT`]. Set once
    /// the user drags the section's bottom edge, after which the height no longer follows the
    /// number of repositories.
    repositories_section_height: Option<Pixels>,
    repositories_drawn_height: DrawnHeight,
    repositories_resize_drag_start: Option<Pixels>,
    commits_section: Option<CommitsSectionState>,
    commits_section_height: Pixels,
    commits_drawn_height: DrawnHeight,
    /// Pointer position at the last resize step, so the drag can move by delta.
    commits_resize_drag_start: Option<Pixels>,
    graph_section: Option<GraphSectionState>,
    graph_section_height: Pixels,
    graph_drawn_height: DrawnHeight,
    graph_resize_drag_start: Option<Pixels>,
}

/// Where a shift-click range starts: a place in the Changes list rather than a file. A staged
/// file leaves that list and the row after it takes its place, so the next range still starts
/// where the last click was.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BulkStaging {
    repo_id: RepositoryId,
    offset: usize,
}

const MAX_PANEL_EDITOR_LINES: usize = 6;

const REPOSITORY_ROW_HEIGHT: Pixels = px(36.);
/// The repository card is the design's r10 on the editor fill, inset 10 from the panel's edges.
const REPOSITORY_CARD_RADIUS: f32 = 10.;
const REPOSITORY_CARD_PADDING_LEFT: f32 = 12.;
const REPOSITORY_LIST_INSET: f32 = 10.;
const REPOSITORY_LIST_GAP: f32 = 4.;
const PANEL_TITLE_PADDING_LEFT: f32 = 16.;
/// Five rows of `RepositoryRow`.
const MAX_REPOSITORY_ROWS_HEIGHT: Pixels = px(180.);
/// A rescan of a small folder finishes in a frame, and an icon that spins for one frame reads as
/// a click that did nothing.
const MIN_RELOAD_SPINNER: Duration = Duration::from_millis(500);

const COMMITS_SECTION_DEFAULT_HEIGHT: Pixels = px(200.);
const COMMITS_SECTION_MIN_HEIGHT: Pixels = px(80.);
const COMMITS_SECTION_MAX_HEIGHT: Pixels = px(600.);
/// The height of a `Graph` row: `rems(1.75)`, the same unit a section header takes.
///
/// In rems, so it tracks `ui_font_size`. The rows used to carry their own pixel constant, which
/// pinned them to one density while the list directly above them grew with the font. The `Commits`
/// rows are the design's own 30px (`commit_row::HEIGHT`), likewise in rems, so they follow the font
/// too.
fn panel_row_height(window: &Window) -> Pixels {
    rems(1.75).to_pixels(window.rem_size())
}
/// The window of the log asked for when the section opens.
///
/// This does NOT bound the fetch. `Repository::graph_data` uses the range only to slice what it
/// returns; the fetch it starts streams the branch's entire history into the repository's cache
/// (`git log` there carries no `--max-count`). Capping it for real means changing that fetch, which
/// lives outside this crate — recorded as follow-up work in the plan. Meanwhile the section defaults
/// to collapsed so nothing pays for it unasked.
const COMMITS_SECTION_PAGE_SIZE: usize = 50;

/// The height a section takes after its handle moves from `previous_y` to `position_y`.
///
/// The handle sits on the section's *top* edge, so dragging it up has to make the section taller:
/// the section keeps its bottom edge and `Changes`, the one section that flexes, gives up the space
/// above. Hence the delta is `previous - position`, not `position - previous`.
///
/// A delta rather than a distance from the handle's own position, because `on_drag_move` reports the
/// bounds of the element the listener is registered on — the panel root — not the handle being
/// dragged, so there is no reliable origin to measure from.
fn height_dragged_from_top_edge(height: Pixels, previous_y: Pixels, position_y: Pixels) -> Pixels {
    (height + (previous_y - position_y))
        .clamp(COMMITS_SECTION_MIN_HEIGHT, COMMITS_SECTION_MAX_HEIGHT)
}

/// The `Repositories` handle sits on the section's *bottom* edge, so unlike
/// [`height_dragged_from_top_edge`] dragging it down makes the section taller, and `Changes` below
/// gives up the space.
fn height_dragged_from_bottom_edge(
    height: Pixels,
    previous_y: Pixels,
    position_y: Pixels,
) -> Pixels {
    (height + (position_y - previous_y)).clamp(REPOSITORY_ROW_HEIGHT, COMMITS_SECTION_MAX_HEIGHT)
}

/// Marks the drag that resizes the `Repositories` section.
#[derive(Clone)]
struct DraggedRepositoriesSectionHandle;

/// Marks the drag that resizes the `Commits` section.
#[derive(Clone)]
struct DraggedCommitsSectionHandle;

/// Marks the drag that resizes the `Graph` section.
#[derive(Clone)]
pub(crate) struct DraggedGraphSectionHandle;

/// Lives only while the `Commits` section has been expanded at least once — that absence is the
/// laziness the panel relies on, since asking a repository for graph data is what starts the fetch
/// (`Repository::graph_data`).
///
/// The commits themselves are deliberately *not* stored here. Topology lives in the repository's
/// own `initial_graph_data` cache and per-commit subjects in its `commit_data` cache, both shared
/// with the git graph tab. Keeping a second copy here would double the memory and let the two
/// drift; instead every render reads a window of the repository's cache.
struct CommitsSectionState {
    scroll_handle: UniformListScrollHandle,
    /// The branch the current data was fetched for, so a checkout can invalidate it.
    loaded_for_branch: Option<SharedString>,
}

pub(crate) fn commit_message_editor(
    commit_message_buffer: Entity<Buffer>,
    placeholder: Option<SharedString>,
    project: Entity<Project>,
    in_panel: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> Editor {
    let buffer = cx.new(|cx| MultiBuffer::singleton(commit_message_buffer, cx));
    let max_lines = if in_panel { MAX_PANEL_EDITOR_LINES } else { 18 };
    // In the panel the editor now sits above the file list, so it starts at one line and grows
    // downward to `max_lines` before scrolling internally. The modal keeps its fixed height.
    let min_lines = if in_panel { 1 } else { max_lines };
    let mut commit_editor = Editor::new(
        EditorMode::AutoHeight {
            min_lines,
            max_lines: Some(max_lines),
        },
        buffer,
        None,
        window,
        cx,
    );
    commit_editor.set_collaboration_hub(Box::new(project));
    commit_editor.set_use_autoclose(false);
    commit_editor.set_show_gutter(false, cx);
    commit_editor.set_use_modal_editing(true);
    commit_editor.set_show_wrap_guides(false, cx);
    commit_editor.set_show_indent_guides(false, cx);
    let placeholder = placeholder.unwrap_or("Enter commit message".into());
    commit_editor.set_placeholder_text(&placeholder, window, cx);
    commit_editor
}

impl GitPanel {
    fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let app_state = workspace.app_state().clone();
        let fs = app_state.fs.clone();
        let git_store = project.read(cx).git_store().clone();
        let active_repository = project.read(cx).active_repository(cx);

        cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            cx.on_focus(&focus_handle, window, Self::focus_in).detach();

            let mut was_sort_by_path = GitPanelSettings::get_global(cx).sort_by_path;
            let mut was_tree_view = GitPanelSettings::get_global(cx).tree_view;
            let mut was_file_icons = GitPanelSettings::get_global(cx).file_icons;
            let mut was_folder_icons = GitPanelSettings::get_global(cx).folder_icons;
            let mut was_diff_stats = GitPanelSettings::get_global(cx).diff_stats;
            let mut was_fallback_branch_name = GitPanelSettings::get_global(cx)
                .fallback_branch_name
                .clone();
            cx.observe_global_in::<SettingsStore>(window, move |this, window, cx| {
                let settings = GitPanelSettings::get_global(cx);
                let sort_by_path = settings.sort_by_path;
                let tree_view = settings.tree_view;
                let file_icons = settings.file_icons;
                let folder_icons = settings.folder_icons;
                let diff_stats = settings.diff_stats;
                let fallback_branch_name = settings.fallback_branch_name.clone();
                if tree_view != was_tree_view {
                    this.view_mode = GitPanelViewMode::from_settings(cx);
                }

                let mut update_entries = false;
                if sort_by_path != was_sort_by_path || tree_view != was_tree_view {
                    this.bulk_staging.take();
                    update_entries = true;
                }
                // The commit placeholder names the fallback branch, and the placeholder is only
                // rewritten from `update_visible_entries`.
                if (diff_stats != was_diff_stats)
                    || fallback_branch_name != was_fallback_branch_name
                    || update_entries
                {
                    this.update_visible_entries(window, cx);
                }
                if file_icons != was_file_icons || folder_icons != was_folder_icons {
                    cx.notify();
                }
                was_sort_by_path = sort_by_path;
                was_tree_view = tree_view;
                was_file_icons = file_icons;
                was_folder_icons = folder_icons;
                was_diff_stats = diff_stats;
                was_fallback_branch_name = fallback_branch_name;
            })
            .detach();

            cx.observe_global::<FileIcons>(|_, cx| {
                cx.notify();
            })
            .detach();

            // just to let us render a placeholder editor.
            // Once the active git repo is set, this buffer will be replaced.
            let temporary_buffer = cx.new(|cx| Buffer::local("", cx));
            let commit_editor = cx.new(|cx| {
                commit_message_editor(temporary_buffer, None, project.clone(), true, window, cx)
            });

            commit_editor.update(cx, |editor, cx| {
                editor.clear(window, cx);
            });

            let scroll_handle = UniformListScrollHandle::new();

            cx.subscribe_in(
                &git_store,
                window,
                move |this, _git_store, event, window, cx| match event {
                    // These are the events on which `Repository` throws away its graph cache, and
                    // switching repositories changes whose log we want — either way the commits
                    // section needs reloading, not merely repainting.
                    GitStoreEvent::RepositoryUpdated(
                        _,
                        RepositoryEvent::HeadChanged | RepositoryEvent::BranchListChanged,
                        true,
                    )
                    | GitStoreEvent::ActiveRepositoryChanged(_) => {
                        this.update_sorted_repo_ids(cx);
                        this.invalidate_commits(cx);
                        this.invalidate_graph(cx);
                        this.schedule_update(window, cx);
                    }
                    GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::StatusesChanged, true)
                    | GitStoreEvent::RepositoryAdded
                    | GitStoreEvent::RepositoryRemoved(_) => {
                        this.update_sorted_repo_ids(cx);
                        this.schedule_update(window, cx);
                    }
                    // The graph fetch streams in and reports progress this way. Without a notify
                    // the rows that have landed would sit unpainted until something unrelated
                    // happened to redraw the panel.
                    GitStoreEvent::RepositoryUpdated(
                        _,
                        RepositoryEvent::GraphEvent(_, _),
                        true,
                    ) => {
                        this.sync_graph_section(cx);
                        cx.notify();
                    }
                    // A repository's work directory can move under it, which changes the name the
                    // row sorts by. That arrives as an ordinary update — of any kind, on any
                    // repository — so the sort cannot be narrowed to the arms above.
                    GitStoreEvent::RepositoryUpdated(_, _, _) => {
                        this.update_sorted_repo_ids(cx);
                    }
                    GitStoreEvent::IndexWriteError(error) => {
                        this.workspace
                            .update(cx, |workspace, cx| {
                                workspace.show_error(error, cx);
                            })
                            .ok();
                    }
                    GitStoreEvent::WorktreeFilesMissing(problem) => {
                        struct WorktreeFilesMissing;
                        let problem = problem.clone();
                        // In every window: the new worktree opens in place of
                        // the workspace this panel is in.
                        show_app_notification(
                            NotificationId::unique::<WorktreeFilesMissing>(),
                            cx,
                            move |cx| {
                                let problem = problem.clone();
                                cx.new(|cx| MessageNotification::new(problem, cx))
                            },
                        );
                    }
                    GitStoreEvent::JobsUpdated | GitStoreEvent::ConflictsUpdated => {}
                },
            )
            .detach();

            let mut this = Self {
                active_repository,
                commit_editor,
                conflicted_count: 0,
                conflicted_staged_count: 0,
                entries: Vec::new(),
                view_mode: GitPanelViewMode::from_settings(cx),
                entries_indices: HashMap::default(),
                focus_handle: cx.focus_handle(),
                fs,
                new_count: 0,
                new_staged_count: 0,
                changes_count: 0,
                pending_commit: None,
                failed_commit: None,
                operation_step: None,
                generating_commit_message: None,
                generating_pull_request: None,
                choosing_commit_message_agent: None,
                amend_pending: false,
                original_commit_message: None,
                signoff_enabled: false,
                pending_serialization: Task::ready(()),
                single_staged_entry: None,
                single_tracked_entry: None,
                project,
                scroll_handle,
                max_width_item_index: None,
                selected_entry: None,
                marked_entries: Vec::new(),
                tracked_count: 0,
                tracked_staged_count: 0,
                update_visible_entries_task: Task::ready(()),
                show_placeholders: false,
                commit_template: None,
                context_menu: None,
                workspace: workspace.weak_handle(),
                modal_open: false,
                entry_count: 0,
                bulk_staging: None,
                stash_entries: Default::default(),
                section_collapse: SectionCollapseState::default(),
                zoomed: false,
                sorted_repo_ids: Vec::new(),
                reloading_repositories: false,
                _reload_repositories_task: None,
                repositories_section_height: None,
                repositories_drawn_height: DrawnHeight::default(),
                repositories_resize_drag_start: None,
                commits_section: None,
                commits_section_height: COMMITS_SECTION_DEFAULT_HEIGHT,
                commits_drawn_height: DrawnHeight::default(),
                commits_resize_drag_start: None,
                graph_section: None,
                graph_section_height: COMMITS_SECTION_DEFAULT_HEIGHT,
                graph_drawn_height: DrawnHeight::default(),
                graph_resize_drag_start: None,
            };

            this.update_sorted_repo_ids(cx);
            this.schedule_update(window, cx);
            this
        })
    }

    pub fn entry_by_path(&self, path: &RepoPath) -> Option<usize> {
        self.entries_indices.get(path).copied()
    }

    pub fn select_entry_by_path(
        &mut self,
        path: ProjectPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(git_repo) = self.active_repository.as_ref() else {
            return;
        };

        let (repo_path, staging) = {
            let repo = git_repo.read(cx);
            let Some(repo_path) = repo.project_path_to_repo_path(&path, cx) else {
                return;
            };
            let staging = repo
                .status_for_path(&repo_path)
                .map(|status| status.status.staging());
            (repo_path, staging)
        };

        let mut needs_rebuild = false;
        if let (Some(staging), Some(tree_state)) = (staging, self.view_mode.tree_state_mut()) {
            for section in Section::for_staging(staging) {
                let mut current_dir = repo_path.parent();
                while let Some(dir) = current_dir {
                    let key = TreeKey {
                        section,
                        path: RepoPath::from_rel_path(dir),
                    };

                    if tree_state.expanded_dirs.get(&key) == Some(&false) {
                        tree_state.expanded_dirs.insert(key, true);
                        needs_rebuild = true;
                    }

                    current_dir = dir.parent();
                }
            }
        }

        if needs_rebuild {
            self.update_visible_entries(window, cx);
        }

        let Some(ix) = self.entry_by_path(&repo_path) else {
            return;
        };

        self.selected_entry = Some(ix);
        self.scroll_to_selected_entry(cx);
    }

    fn serialization_key(workspace: &Workspace) -> Option<String> {
        workspace
            .database_id()
            .map(|id| i64::from(id).to_string())
            .or(workspace.session_id())
            .map(|id| format!("{}-{:?}", GIT_PANEL_KEY, id))
    }

    fn serialized_state(&self) -> SerializedGitPanel {
        SerializedGitPanel {
            amend_pending: self.amend_pending,
            signoff_enabled: self.signoff_enabled,
            section_collapse: Some(self.section_collapse),
            commits_section_height: Some(f32::from(self.commits_section_height)),
            graph_section_height: Some(f32::from(self.graph_section_height)),
            repositories_section_height: self.repositories_section_height.map(f32::from),
        }
    }

    fn apply_serialized_state(&mut self, serialized: SerializedGitPanel, cx: &mut Context<Self>) {
        self.amend_pending = serialized.amend_pending;
        self.signoff_enabled = serialized.signoff_enabled;
        self.section_collapse = serialized.section_collapse.unwrap_or_default();
        self.commits_section_height = serialized
            .commits_section_height
            .map(px)
            // A stored height from a build with different bounds must still land inside them.
            .map(|height| height.clamp(COMMITS_SECTION_MIN_HEIGHT, COMMITS_SECTION_MAX_HEIGHT))
            .unwrap_or(COMMITS_SECTION_DEFAULT_HEIGHT);
        self.graph_section_height = serialized
            .graph_section_height
            .map(px)
            .map(|height| height.clamp(COMMITS_SECTION_MIN_HEIGHT, COMMITS_SECTION_MAX_HEIGHT))
            .unwrap_or(COMMITS_SECTION_DEFAULT_HEIGHT);
        self.repositories_section_height = serialized
            .repositories_section_height
            .map(px)
            .map(|height| height.clamp(REPOSITORY_ROW_HEIGHT, COMMITS_SECTION_MAX_HEIGHT));
        cx.notify();
    }

    fn serialize(&mut self, cx: &mut Context<Self>) {
        let state = self.serialized_state();
        let kvp = KeyValueStore::global(cx);

        self.pending_serialization = cx.spawn(async move |git_panel, cx| {
            cx.background_executor()
                .timer(SERIALIZATION_THROTTLE_TIME)
                .await;
            let Some(serialization_key) = git_panel
                .update(cx, |git_panel, cx| {
                    git_panel
                        .workspace
                        .read_with(cx, |workspace, _| Self::serialization_key(workspace))
                        .ok()
                        .flatten()
                })
                .ok()
                .flatten()
            else {
                return;
            };
            cx.background_spawn(
                async move {
                    kvp.write_kvp(serialization_key, serde_json::to_string(&state)?)
                        .await?;
                    anyhow::Ok(())
                }
                .log_err(),
            )
            .await;
        });
    }

    /// Sorted by the name the row actually shows, with the work directory breaking ties between
    /// repositories that share a directory basename, so the order is total and does not depend on
    /// hash iteration.
    fn update_sorted_repo_ids(&mut self, cx: &mut Context<Self>) {
        let git_store = self.project.read(cx).git_store().read(cx);
        let mut repos = git_store
            .repositories()
            .iter()
            .map(|(id, repo)| {
                let repo = repo.read(cx);
                (
                    repo.display_name(),
                    repo.work_directory_abs_path.clone(),
                    *id,
                )
            })
            .collect::<Vec<_>>();
        repos.sort_unstable();

        self.sorted_repo_ids.clear();
        self.sorted_repo_ids
            .extend(repos.into_iter().map(|(_, _, id)| id));
    }

    fn section_expanded(&self, kind: PanelSectionKind) -> bool {
        self.section_collapse.is_expanded(kind)
    }

    fn toggle_section(&mut self, kind: PanelSectionKind, cx: &mut Context<Self>) {
        self.section_collapse.toggle(kind);
        // Expanding is the only thing that may start a fetch — never `render`, or opening the
        // panel would pay for a commit log nobody asked to see.
        if self.section_expanded(kind) {
            match kind {
                PanelSectionKind::Commits => self.ensure_commits_loaded(cx),
                PanelSectionKind::Graph => self.ensure_graph_loaded(cx),
                PanelSectionKind::Repositories | PanelSectionKind::Changes => {}
            }
        }
        cx.notify();
        self.serialize(cx);
    }

    fn current_branch_ref(&self, cx: &App) -> Option<SharedString> {
        self.active_repository
            .as_ref()?
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.ref_name.clone())
    }

    /// Asking a repository for graph data is what *starts* the fetch, so this is only ever called
    /// from the expand path and from the branch-change invalidation — never from `render`.
    fn ensure_commits_loaded(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let Some(branch) = self.current_branch_ref(cx) else {
            return;
        };

        let already_loaded = self
            .commits_section
            .as_ref()
            .is_some_and(|state| state.loaded_for_branch.as_ref() == Some(&branch));
        if already_loaded {
            return;
        }

        let state = self
            .commits_section
            .get_or_insert_with(|| CommitsSectionState {
                scroll_handle: UniformListScrollHandle::new(),
                loaded_for_branch: None,
            });
        state.loaded_for_branch = Some(branch.clone());

        // The response is a window onto the repository's own cache; the call is made for its
        // effect of kicking off the fetch, which streams in and notifies as it lands.
        repository.update(cx, |repository, cx| {
            repository.graph_data(
                LogSource::Branch(branch),
                LogOrder::default(),
                0..COMMITS_SECTION_PAGE_SIZE,
                cx,
            );
        });
        cx.notify();
    }

    /// `Repository` drops its entire graph cache on `HeadChanged` and `BranchListChanged`
    /// (`git_store.rs`, `subscribe_self`) whether or not the branch *name* changed — committing on
    /// the current branch does exactly that. So this must not compare branch names to decide:
    /// whatever was loaded is already gone, and a marker claiming otherwise would make
    /// `ensure_commits_loaded` short-circuit forever, leaving the section stuck on "Loading…".
    fn invalidate_commits(&mut self, cx: &mut Context<Self>) {
        if self.commits_section.is_none() {
            return;
        }

        if self.section_expanded(PanelSectionKind::Commits) {
            if let Some(state) = self.commits_section.as_mut() {
                state.loaded_for_branch = None;
            }
            self.ensure_commits_loaded(cx);
        } else {
            self.commits_section = None;
        }
    }

    fn toggle_zoom(&mut self, _: &ToggleZoom, window: &mut Window, cx: &mut Context<Self>) {
        if self.zoomed {
            cx.emit(PanelEvent::ZoomOut);
        } else {
            if !self.focus_handle(cx).contains_focused(window, cx) {
                cx.focus_self(window);
            }
            cx.emit(PanelEvent::ZoomIn);
        }
    }

    pub(crate) fn set_modal_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.modal_open = open;
        cx.notify();
    }

    fn dispatch_context(&self, window: &mut Window, cx: &Context<Self>) -> KeyContext {
        let mut dispatch_context = KeyContext::new_with_defaults();
        dispatch_context.add("GitPanel");

        if self.commit_editor.read(cx).is_focused(window) {
            dispatch_context.add("CommitEditor");
        } else if self.focus_handle.contains_focused(window, cx) {
            dispatch_context.add("menu");
            dispatch_context.add("ChangesList");
        }

        dispatch_context
    }

    fn close_panel(&mut self, _: &Close, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(PanelEvent::Close);
    }

    fn focus_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            cx.emit(Event::Focus);
        }
    }

    fn scroll_to_selected_entry(&mut self, cx: &mut Context<Self>) {
        let Some(selected_entry) = self.selected_entry else {
            cx.notify();
            return;
        };

        let visible_index = match &self.view_mode {
            GitPanelViewMode::Flat => Some(selected_entry),
            GitPanelViewMode::Tree(state) => state
                .logical_indices
                .iter()
                .position(|&ix| ix == selected_entry),
        };

        if let Some(visible_index) = visible_index {
            self.scroll_handle
                .scroll_to_item(visible_index, ScrollStrategy::Center);
        }

        cx.notify();
    }

    fn expand_selected_entry(
        &mut self,
        _: &ExpandSelectedEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.get_selected_entry().cloned() else {
            return;
        };

        if let GitListEntry::Directory(dir_entry) = entry {
            if dir_entry.expanded {
                self.select_next(&menu::SelectNext, window, cx);
            } else {
                self.toggle_directory(&dir_entry.key, window, cx);
            }
        } else {
            self.select_next(&menu::SelectNext, window, cx);
        }
    }

    fn collapse_selected_entry(
        &mut self,
        _: &CollapseSelectedEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.get_selected_entry().cloned() else {
            return;
        };

        if let GitListEntry::Directory(dir_entry) = entry {
            if dir_entry.expanded {
                self.toggle_directory(&dir_entry.key, window, cx);
            } else {
                self.select_previous(&menu::SelectPrevious, window, cx);
            }
        } else {
            self.select_previous(&menu::SelectPrevious, window, cx);
        }
    }

    fn select_first(
        &mut self,
        _: &menu::SelectFirst,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first_entry = match &self.view_mode {
            GitPanelViewMode::Flat => self
                .entries
                .iter()
                .position(|entry| entry.status_entry().is_some()),
            GitPanelViewMode::Tree(state) => {
                let index = self.entries.iter().position(|entry| {
                    entry.status_entry().is_some() || entry.directory_entry().is_some()
                });

                index.map(|index| state.logical_indices[index])
            }
        };

        if let Some(first_entry) = first_entry {
            self.selected_entry = Some(first_entry);
            self.scroll_to_selected_entry(cx);
        }
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item_count = self.entries.len();
        if item_count == 0 {
            return;
        }

        let Some(selected_entry) = self.selected_entry else {
            return;
        };

        let new_index = match &self.view_mode {
            GitPanelViewMode::Flat => selected_entry.saturating_sub(1),
            GitPanelViewMode::Tree(state) => {
                let Some(current_logical_index) = state
                    .logical_indices
                    .iter()
                    .position(|&i| i == selected_entry)
                else {
                    return;
                };

                state.logical_indices[current_logical_index.saturating_sub(1)]
            }
        };

        if selected_entry == 0 && new_index == 0 {
            return;
        }

        if matches!(
            self.entries.get(new_index.saturating_sub(1)),
            Some(GitListEntry::Header(..))
        ) && new_index == 0
        {
            return;
        }

        if matches!(self.entries.get(new_index), Some(GitListEntry::Header(..))) {
            self.selected_entry = match &self.view_mode {
                GitPanelViewMode::Flat => Some(new_index.saturating_sub(1)),
                GitPanelViewMode::Tree(tree_view_state) => {
                    maybe!({
                        let current_logical_index = tree_view_state
                            .logical_indices
                            .iter()
                            .position(|&i| i == new_index)?;

                        tree_view_state
                            .logical_indices
                            .get(current_logical_index.saturating_sub(1))
                            .copied()
                    })
                }
            };
        } else {
            self.selected_entry = Some(new_index);
        }

        self.scroll_to_selected_entry(cx);
    }

    fn select_next(&mut self, _: &menu::SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        let item_count = self.entries.len();
        if item_count == 0 {
            return;
        }

        let Some(selected_entry) = self.selected_entry else {
            return;
        };

        let new_index = match &self.view_mode {
            GitPanelViewMode::Flat => {
                if selected_entry >= item_count.saturating_sub(1) {
                    return;
                }

                selected_entry.saturating_add(1)
            }
            GitPanelViewMode::Tree(state) => {
                let Some(current_logical_index) = state
                    .logical_indices
                    .iter()
                    .position(|&i| i == selected_entry)
                else {
                    return;
                };

                let Some(new_index) = state
                    .logical_indices
                    .get(current_logical_index.saturating_add(1))
                    .copied()
                else {
                    return;
                };

                new_index
            }
        };

        if matches!(self.entries.get(new_index), Some(GitListEntry::Header(..))) {
            self.selected_entry = Some(new_index.saturating_add(1));
        } else {
            self.selected_entry = Some(new_index);
        }

        self.scroll_to_selected_entry(cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.last().is_some() {
            self.selected_entry = Some(self.entries.len() - 1);
            self.scroll_to_selected_entry(cx);
        }
    }

    /// Show diff view at selected entry, only if the diff view is open
    fn move_diff_to_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        maybe!({
            let workspace = self.workspace.upgrade()?;

            if let Some(project_diff) = workspace.read(cx).item_of_type::<ProjectDiff>(cx) {
                let entry = self.entries.get(self.selected_entry?)?.status_entry()?;

                project_diff.update(cx, |project_diff, cx| {
                    project_diff.move_to_entry(entry.clone(), window, cx);
                });
            }

            Some(())
        });
    }

    fn first_entry(&mut self, _: &FirstEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.select_first(&menu::SelectFirst, window, cx);
        self.move_diff_to_entry(window, cx);
    }

    fn last_entry(&mut self, _: &LastEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.select_last(&menu::SelectLast, window, cx);
        self.move_diff_to_entry(window, cx);
    }

    fn next_entry(&mut self, _: &NextEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.select_next(&menu::SelectNext, window, cx);
        self.move_diff_to_entry(window, cx);
    }

    fn previous_entry(&mut self, _: &PreviousEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.select_previous(&menu::SelectPrevious, window, cx);
        self.move_diff_to_entry(window, cx);
    }

    fn focus_editor(&mut self, _: &FocusEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editor.update(cx, |editor, cx| {
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.notify();
    }

    fn select_first_entry_if_none(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let have_entries = self
            .active_repository
            .as_ref()
            .is_some_and(|active_repository| active_repository.read(cx).status_summary().count > 0);
        if have_entries && self.selected_entry.is_none() {
            self.select_first(&menu::SelectFirst, window, cx);
        }
    }

    fn focus_changes_list(
        &mut self,
        _: &FocusChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        self.select_first_entry_if_none(window, cx);
    }

    fn get_selected_entry(&self) -> Option<&GitListEntry> {
        self.selected_entry.and_then(|i| self.entries.get(i))
    }

    fn open_diff(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(GitListEntry::Directory(dir_entry)) = self
            .selected_entry
            .and_then(|i| self.entries.get(i))
            .cloned()
        {
            self.toggle_directory(&dir_entry.key, window, cx);
            return;
        }
        maybe!({
            let entry = self.entries.get(self.selected_entry?)?.status_entry()?;
            let workspace = self.workspace.upgrade()?;
            let git_repo = self.active_repository.as_ref()?;

            if is_only_a_picture(&entry.repo_path) {
                let repository = git_repo.clone();
                let path = entry.repo_path.clone();
                self.workspace
                    .update(cx, |workspace, cx| {
                        ImageDiffView::open(
                            repository,
                            path,
                            Some(FileVersion::Revision("HEAD".to_string())),
                            FileVersion::Worktree,
                            workspace,
                            window,
                            cx,
                        );
                    })
                    .ok();
                self.focus_handle.focus(window, cx);
                return Some(());
            }

            if let Some(project_diff) = workspace.read(cx).active_item_as::<ProjectDiff>(cx)
                && let Some(project_path) = project_diff.read(cx).active_path(cx)
                && Some(&entry.repo_path)
                    == git_repo
                        .read(cx)
                        .project_path_to_repo_path(&project_path, cx)
                        .as_ref()
            {
                project_diff.focus_handle(cx).focus(window, cx);
                project_diff.update(cx, |project_diff, cx| project_diff.autoscroll(cx));
                return None;
            };

            self.workspace
                .update(cx, |workspace, cx| {
                    ProjectDiff::deploy_at(workspace, Some(entry.clone()), window, cx);
                })
                .ok();
            self.focus_handle.focus(window, cx);

            Some(())
        });
    }

    fn file_history(&mut self, _: &git::FileHistory, window: &mut Window, cx: &mut Context<Self>) {
        maybe!({
            let entry = self.entries.get(self.selected_entry?)?.status_entry()?;
            let active_repo = self.active_repository.as_ref()?;
            let repo_path = entry.repo_path.clone();
            let git_store = self.project.read(cx).git_store();

            FileHistoryView::open(
                repo_path,
                git_store.downgrade(),
                active_repo.downgrade(),
                self.workspace.clone(),
                window,
                cx,
            );

            Some(())
        });
    }

    fn open_file(
        &mut self,
        _: &menu::SecondaryConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let entry = self.entries.get(self.selected_entry?)?.status_entry()?;
            let active_repo = self.active_repository.as_ref()?;
            let path = active_repo
                .read(cx)
                .repo_path_to_project_path(&entry.repo_path, cx)?;
            if entry.status.is_deleted() {
                return None;
            }

            let open_task = self
                .workspace
                .update(cx, |workspace, cx| {
                    workspace.open_path_preview(path, None, false, false, true, window, cx)
                })
                .ok()?;

            let workspace = self.workspace.clone();
            cx.spawn_in(window, async move |_, mut cx| {
                let item = open_task
                    .await
                    .notify_workspace_async_err(workspace, &mut cx)
                    .ok_or_else(|| anyhow::anyhow!(mark("Failed to open file")))?;
                if let Some(active_editor) = item.downcast::<Editor>() {
                    if let Some(diff_task) =
                        active_editor.update(cx, |editor, _cx| editor.wait_for_diff_to_load())
                    {
                        diff_task.await;
                    }

                    cx.update(|window, cx| {
                        active_editor.update(cx, |editor, cx| {
                            editor.expand_all_diff_hunks(&ExpandAllDiffHunks, window, cx);

                            let snapshot = editor.snapshot(window, cx);
                            editor.go_to_hunk_before_or_after_position(
                                &snapshot,
                                language::Point::new(0, 0),
                                Direction::Next,
                                true,
                                window,
                                cx,
                            );
                        })
                    })
                    .log_err();
                }

                anyhow::Ok(())
            })
            .detach();

            Some(())
        });
    }

    fn revert_selected(
        &mut self,
        action: &git::RestoreFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_style = self.project.read(cx).path_style(cx);
        maybe!({
            let list_entry = self.entries.get(self.selected_entry?)?.clone();
            let entry = list_entry.status_entry()?.to_owned();
            let skip_prompt = action.skip_prompt || entry.status.is_created();

            let prompt = if skip_prompt {
                Task::ready(Ok(0))
            } else {
                let prompt = window.prompt(
                    PromptLevel::Warning,
                    &tr!(
                        "Are you sure you want to discard changes to {name}?",
                        name = entry
                            .repo_path
                            .file_name()
                            .unwrap_or(entry.repo_path.display(path_style).as_ref())
                    ),
                    None,
                    &[
                        gpui::PromptButton::new(t("Discard Changes")),
                        gpui::PromptButton::cancel(t("Cancel")),
                    ],
                    cx,
                );
                cx.background_spawn(prompt)
            };

            let this = cx.weak_entity();
            window
                .spawn(cx, async move |cx| {
                    if prompt.await? != 0 {
                        return anyhow::Ok(());
                    }

                    this.update_in(cx, |this, window, cx| {
                        this.revert_entry(&entry, window, cx);
                    })?;

                    Ok(())
                })
                .detach();
            Some(())
        });
    }

    fn add_to_gitignore(
        &mut self,
        _: &git::AddToGitignore,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let list_entry = self.entries.get(self.selected_entry?)?.clone();
            let entry = list_entry.status_entry()?.to_owned();

            if !entry.status.is_created() {
                return Some(());
            }

            let project = self.project.downgrade();
            let repo_path = entry.repo_path;
            let active_repository = self.active_repository.as_ref()?.downgrade();

            cx.spawn(async move |_, cx| {
                let file_path_str = repo_path.as_ref().display(PathStyle::Posix);

                let repo_root = active_repository.read_with(cx, |repository, _| {
                    repository.snapshot().work_directory_abs_path
                })?;

                let gitignore_abs_path = repo_root.join(".gitignore");

                let buffer: Entity<Buffer> = project
                    .update(cx, |project, cx| {
                        project.open_local_buffer(gitignore_abs_path, cx)
                    })?
                    .await?;

                let mut should_save = false;
                buffer.update(cx, |buffer, cx| {
                    let existing_content = buffer.text();

                    if existing_content
                        .lines()
                        .any(|line: &str| line.trim() == file_path_str)
                    {
                        return;
                    }

                    let insert_position = existing_content.len();
                    let new_entry = if existing_content.is_empty() {
                        format!("{}\n", file_path_str)
                    } else if existing_content.ends_with('\n') {
                        format!("{}\n", file_path_str)
                    } else {
                        format!("\n{}\n", file_path_str)
                    };

                    buffer.edit([(insert_position..insert_position, new_entry)], None, cx);
                    should_save = true;
                });

                if should_save {
                    project
                        .update(cx, |project, cx| project.save_buffer(buffer, cx))?
                        .await?;
                }

                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            Some(())
        });
    }

    fn revert_entry(
        &mut self,
        entry: &GitStatusEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let active_repo = self.active_repository.clone()?;
            let path = active_repo
                .read(cx)
                .repo_path_to_project_path(&entry.repo_path, cx)?;
            let workspace = self.workspace.clone();

            if entry.status.staging().has_staged() {
                self.change_file_stage(false, vec![entry.clone()], cx);
            }
            let filename = path.path.file_name()?.to_string();

            if !entry.status.is_created() {
                self.perform_checkout(vec![entry.clone()], window, cx);
            } else {
                let prompt = prompt(&tr!("Trash {name}?", name = filename), None, window, cx);
                cx.spawn_in(window, async move |_, cx| {
                    match prompt.await? {
                        TrashCancel::Trash => {}
                        TrashCancel::Cancel => return Ok(()),
                    }
                    let task = workspace.update(cx, |workspace, cx| {
                        workspace
                            .project()
                            .update(cx, |project, cx| project.delete_file(path, true, cx))
                    })?;
                    if let Some(task) = task {
                        task.await?;
                    }
                    Ok(())
                })
                .detach_and_prompt_err(
                    t("Failed to trash file"),
                    window,
                    cx,
                    |e, _, _| Some(format!("{e}")),
                );
            }
            Some(())
        });
    }

    fn perform_checkout(
        &mut self,
        entries: Vec<GitStatusEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        let task = cx.spawn_in(window, async move |this, cx| {
            let tasks: Vec<_> = workspace.update(cx, |workspace, cx| {
                workspace.project().update(cx, |project, cx| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let path = active_repository
                                .read(cx)
                                .repo_path_to_project_path(&entry.repo_path, cx)?;
                            Some(project.open_buffer(path, cx))
                        })
                        .collect()
                })
            })?;

            let buffers = futures::future::join_all(tasks).await;

            this.update_in(cx, |this, window, cx| {
                let task = active_repository.update(cx, |repo, cx| {
                    repo.checkout_files(
                        "HEAD",
                        entries
                            .into_iter()
                            .map(|entries| entries.repo_path)
                            .collect(),
                        cx,
                    )
                });
                this.update_visible_entries(window, cx);
                cx.notify();
                task
            })?
            .await?;

            let tasks: Vec<_> = cx.update(|_, cx| {
                buffers
                    .iter()
                    .filter_map(|buffer| {
                        buffer.as_ref().ok()?.update(cx, |buffer, cx| {
                            buffer.is_dirty().then(|| buffer.reload(cx))
                        })
                    })
                    .collect()
            })?;

            futures::future::join_all(tasks).await;

            Ok(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;

            this.update_in(cx, |this, window, cx| {
                if let Err(err) = result {
                    this.update_visible_entries(window, cx);
                    this.show_error_toast("checkout", err, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn restore_tracked_files(
        &mut self,
        _: &RestoreTrackedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self
            .entries
            .iter()
            .filter_map(|entry| entry.status_entry().cloned())
            .filter(|status_entry| !status_entry.status.is_created())
            .collect::<Vec<_>>();

        match entries.len() {
            0 => return,
            1 => return self.revert_entry(&entries[0], window, cx),
            _ => {}
        }
        let mut details = entries
            .iter()
            .filter_map(|entry| entry.repo_path.as_ref().file_name())
            .map(|filename| filename.to_string())
            .take(5)
            .join("\n");
        if entries.len() > 5 {
            details.push_str(&tr!("\nand {count} more…", count = entries.len() - 5))
        }

        #[derive(strum::EnumIter, strum::VariantNames)]
        #[strum(serialize_all = "title_case")]
        enum RestoreCancel {
            RestoreTrackedFiles,
            Cancel,
        }
        let prompt = prompt(
            t("Discard changes to these files?"),
            Some(&details),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(RestoreCancel::RestoreTrackedFiles) = prompt.await {
                this.update_in(cx, |this, window, cx| {
                    this.perform_checkout(entries, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn clean_all(&mut self, _: &TrashUntrackedFiles, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_repository.is_none() {
            return;
        }
        let to_delete = self
            .entries
            .iter()
            .filter_map(|entry| entry.status_entry())
            .filter(|status_entry| status_entry.status.is_created())
            .cloned()
            .collect::<Vec<_>>();

        match to_delete.len() {
            0 => return,
            1 => return self.revert_entry(&to_delete[0], window, cx),
            _ => {}
        };

        let mut details = to_delete
            .iter()
            .map(|entry| {
                entry
                    .repo_path
                    .as_ref()
                    .file_name()
                    .map(|f| f.to_string())
                    .unwrap_or_default()
            })
            .take(5)
            .join("\n");

        if to_delete.len() > 5 {
            details.push_str(&tr!("\nand {count} more…", count = to_delete.len() - 5))
        }

        let prompt = prompt(t("Trash these files?"), Some(&details), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            match prompt.await? {
                TrashCancel::Trash => {}
                TrashCancel::Cancel => return Ok(()),
            }
            this.update(cx, |this, cx| this.trash_entries(to_delete, cx))?
                .await
        })
        .detach_and_prompt_err(t("Failed to trash files"), window, cx, |e, _, _| {
            Some(format!("{e}"))
        });
    }

    fn trash_entries(
        &mut self,
        entries: Vec<GitStatusEntry>,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        let workspace = self.workspace.clone();
        let Some(active_repo) = self.active_repository.clone() else {
            return Task::ready(Ok(()));
        };
        cx.spawn(async move |this, cx| {
            let tasks = workspace.update(cx, |workspace, cx| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        workspace.project().update(cx, |project, cx| {
                            let project_path = active_repo
                                .read(cx)
                                .repo_path_to_project_path(&entry.repo_path, cx)?;
                            project.delete_file(project_path, true, cx)
                        })
                    })
                    .collect::<Vec<_>>()
            })?;
            let to_unstage = entries
                .into_iter()
                .filter(|entry| !entry.status.staging().is_fully_unstaged())
                .collect();
            this.update(cx, |this, cx| this.change_file_stage(false, to_unstage, cx))?;
            for task in tasks {
                task.await?;
            }
            Ok(())
        })
    }

    fn discard_all_changes(
        &mut self,
        _: &DiscardAllChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (to_trash, to_restore): (Vec<_>, Vec<_>) = self
            .entries
            .iter()
            .filter_map(|entry| entry.status_entry().cloned())
            .partition(|status_entry| status_entry.status.is_created());
        let total = to_restore.len() + to_trash.len();
        if total == 0 {
            return;
        }

        let mut details = tr!(
            "{restored} will be restored and {trashed} moved to the trash.\n\n",
            restored = to_restore.len(),
            trashed = to_trash.len()
        );
        details.push_str(
            &to_restore
                .iter()
                .chain(to_trash.iter())
                .filter_map(|entry| entry.repo_path.as_ref().file_name())
                .map(|filename| filename.to_string())
                .take(5)
                .join("\n"),
        );
        if total > 5 {
            details.push_str(&tr!("\nand {count} more…", count = total - 5))
        }

        #[derive(strum::EnumIter, strum::VariantNames)]
        #[strum(serialize_all = "title_case")]
        enum DiscardCancel {
            DiscardAllChanges,
            Cancel,
        }
        let prompt = prompt(t("Discard all changes?"), Some(&details), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            match prompt.await? {
                DiscardCancel::DiscardAllChanges => {}
                DiscardCancel::Cancel => return Ok(()),
            }
            let trash = this.update_in(cx, |this, window, cx| {
                if !to_restore.is_empty() {
                    this.perform_checkout(to_restore, window, cx);
                }
                this.trash_entries(to_trash, cx)
            })?;
            trash.await
        })
        .detach_and_prompt_err(t("Failed to discard changes"), window, cx, |e, _, _| {
            Some(format!("{e}"))
        });
    }

    fn change_all_files_stage(&mut self, stage: bool, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        cx.spawn({
            async move |this, cx| {
                let result = this
                    .update(cx, |this, cx| {
                        let task = active_repository.update(cx, |repo, cx| {
                            if stage {
                                repo.stage_all(cx)
                            } else {
                                repo.unstage_all(cx)
                            }
                        });
                        this.update_counts(active_repository.read(cx));
                        cx.notify();
                        task
                    })?
                    .await;

                this.update(cx, |this, cx| {
                    if let Err(err) = result {
                        this.show_error_toast(if stage { "add" } else { "reset" }, err, cx);
                    }
                    cx.notify()
                })
            }
        })
        .detach();
    }

    fn stage_status_for_entry(entry: &GitStatusEntry, repo: &Repository) -> StageStatus {
        // Checking for current staged/unstaged file status is a chained operation:
        // 1. first, we check for any pending operation recorded in repository
        // 2. if there are no pending ops either running or finished, we then ask the repository
        //    for the most up-to-date file status read from disk - we do this since `entry` arg to this function `render_entry`
        //    is likely to be staled, and may lead to weird artifacts in the form of subsecond auto-uncheck/check on
        //    the checkbox's state (or flickering) which is undesirable.
        // 3. finally, if there is no info about this `entry` in the repo, we fall back to whatever status is encoded
        //    in `entry` arg.
        repo.pending_ops_for_path(&entry.repo_path)
            .map(|ops| {
                if ops.staging() || ops.staged() {
                    StageStatus::Staged
                } else {
                    StageStatus::Unstaged
                }
            })
            .or_else(|| {
                repo.status_for_path(&entry.repo_path)
                    .map(|status| status.status.staging())
            })
            .unwrap_or(entry.staging)
    }

    /// What a row's checkbox shows, which is its own list's side of the file: a staged row is
    /// checked until an unstage is on its way, a row in Changes only once a stage is. A file
    /// staged in part is therefore checked in one list and clear in the other, never half.
    fn row_stage_status(entry: &GitStatusEntry, repo: &Repository) -> StageStatus {
        match (entry.section, Self::stage_status_for_entry(entry, repo)) {
            (Section::Staged, StageStatus::Unstaged) => StageStatus::Unstaged,
            (Section::Staged, _) => StageStatus::Staged,
            (Section::Changes, StageStatus::Staged) => StageStatus::Staged,
            (Section::Changes, _) => StageStatus::Unstaged,
        }
    }

    fn stage_status_for_directory(
        &self,
        entry: &GitTreeDirEntry,
        repo: &Repository,
    ) -> StageStatus {
        let GitPanelViewMode::Tree(tree_state) = &self.view_mode else {
            util::debug_panic!("We should never render a directory entry while in flat view mode");
            return StageStatus::Unstaged;
        };

        let Some(descendants) = tree_state.directory_descendants.get(&entry.key) else {
            return StageStatus::Unstaged;
        };

        let show_placeholders = self.show_placeholders && !self.has_staged_changes();
        let mut fully_staged_count = 0usize;
        let mut any_staged_or_partially_staged = false;

        for descendant in descendants {
            if show_placeholders && !descendant.status.is_created() {
                fully_staged_count += 1;
                any_staged_or_partially_staged = true;
            } else {
                match GitPanel::row_stage_status(descendant, repo) {
                    StageStatus::Staged => {
                        fully_staged_count += 1;
                        any_staged_or_partially_staged = true;
                    }
                    StageStatus::PartiallyStaged => {
                        any_staged_or_partially_staged = true;
                    }
                    StageStatus::Unstaged => {}
                }
            }
        }

        if descendants.is_empty() {
            StageStatus::Unstaged
        } else if fully_staged_count == descendants.len() {
            StageStatus::Staged
        } else if any_staged_or_partially_staged {
            StageStatus::PartiallyStaged
        } else {
            StageStatus::Unstaged
        }
    }

    pub fn stage_all(&mut self, _: &StageAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.change_all_files_stage(true, cx);
    }

    pub fn unstage_all(&mut self, _: &UnstageAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.change_all_files_stage(false, cx);
    }

    fn toggle_staged_for_entry(
        &mut self,
        entry: &GitListEntry,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        let (stage, entries) = {
            let repo = active_repository.read(cx);
            match entry {
                GitListEntry::Status(_) | GitListEntry::TreeStatus(_) => {
                    let Some(status_entry) = entry.status_entry() else {
                        return;
                    };
                    let stage =
                        GitPanel::row_stage_status(status_entry, &repo) == StageStatus::Unstaged;
                    (stage, vec![status_entry.clone()])
                }
                GitListEntry::Header(header) => {
                    // A header stages its whole list or unstages its whole list; which one is
                    // the list's, not the state of its rows.
                    let goal = match header.header {
                        Section::Changes => StageStatus::Staged,
                        Section::Staged => StageStatus::Unstaged,
                    };
                    let entries = self
                        .entries
                        .iter()
                        .filter_map(|entry| entry.status_entry())
                        .filter(|status_entry| {
                            status_entry.section == header.header
                                && GitPanel::row_stage_status(status_entry, &repo) != goal
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    (goal == StageStatus::Staged, entries)
                }
                GitListEntry::Directory(entry) => {
                    let goal_staged_state = match self.stage_status_for_directory(entry, repo) {
                        StageStatus::Staged => StageStatus::Unstaged,
                        StageStatus::Unstaged | StageStatus::PartiallyStaged => StageStatus::Staged,
                    };
                    let entries = self
                        .view_mode
                        .tree_state()
                        .and_then(|state| state.directory_descendants.get(&entry.key))
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|status_entry| {
                            GitPanel::row_stage_status(status_entry, &repo) != goal_staged_state
                        })
                        .collect::<Vec<_>>();
                    (goal_staged_state == StageStatus::Staged, entries)
                }
            }
        };

        // A range starts where the last row was staged from. Unstaging puts a row back into
        // Changes, which moves every place in it, so the range is forgotten instead.
        self.bulk_staging = None;
        if stage
            && let Some(status_entry) = entry.status_entry()
            && let Some(index) = self.entry_by_path(&status_entry.repo_path)
        {
            self.set_bulk_staging_anchor(index, cx);
        }

        self.change_file_stage(stage, entries, cx);
    }

    fn change_file_stage(
        &mut self,
        stage: bool,
        entries: Vec<GitStatusEntry>,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        cx.spawn({
            async move |this, cx| {
                let result = this
                    .update(cx, |this, cx| {
                        let task = active_repository.update(cx, |repo, cx| {
                            let repo_paths = entries
                                .iter()
                                .map(|entry| entry.repo_path.clone())
                                .collect();
                            if stage {
                                repo.stage_entries(repo_paths, cx)
                            } else {
                                repo.unstage_entries(repo_paths, cx)
                            }
                        });
                        this.update_counts(active_repository.read(cx));
                        cx.notify();
                        task
                    })?
                    .await;

                this.update(cx, |this, cx| {
                    if let Err(err) = result {
                        this.show_error_toast(if stage { "add" } else { "reset" }, err, cx);
                    }
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn total_staged_count(&self) -> usize {
        self.tracked_staged_count + self.new_staged_count + self.conflicted_staged_count
    }

    pub fn stash_pop(&mut self, _: &StashPop, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        cx.spawn({
            async move |this, cx| {
                let stash_task = active_repository
                    .update(cx, |repo, cx| repo.stash_pop(None, cx))
                    .await;
                this.update(cx, |this, cx| {
                    stash_task
                        .map_err(|e| {
                            this.show_error_toast("stash pop", e, cx);
                        })
                        .ok();
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn stash_apply(&mut self, _: &StashApply, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        cx.spawn({
            async move |this, cx| {
                let stash_task = active_repository
                    .update(cx, |repo, cx| repo.stash_apply(None, cx))
                    .await;
                this.update(cx, |this, cx| {
                    stash_task
                        .map_err(|e| {
                            this.show_error_toast("stash apply", e, cx);
                        })
                        .ok();
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn stash_all(&mut self, _: &StashAll, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        cx.spawn({
            async move |this, cx| {
                let stash_task = active_repository
                    .update(cx, |repo, cx| repo.stash_all(cx))
                    .await;
                this.update(cx, |this, cx| {
                    stash_task
                        .map_err(|e| {
                            this.show_error_toast("stash", e, cx);
                        })
                        .ok();
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn commit_message_buffer(&self, cx: &App) -> Entity<Buffer> {
        self.commit_editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .unwrap()
    }

    fn toggle_staged_for_selected(
        &mut self,
        _: &git::ToggleStaged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(selected_entry) = self.get_selected_entry().cloned() {
            self.toggle_staged_for_entry(&selected_entry, window, cx);
        }
    }

    fn stage_range(&mut self, _: &git::StageRange, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected_entry else {
            return;
        };
        self.stage_bulk(index, cx);
    }

    fn stage_selected(&mut self, _: &git::StageFile, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected_entry) = self.get_selected_entry() else {
            return;
        };
        let Some(status_entry) = selected_entry.status_entry() else {
            return;
        };
        if status_entry.staging != StageStatus::Staged {
            self.change_file_stage(true, vec![status_entry.clone()], cx);
        }
    }

    fn unstage_selected(
        &mut self,
        _: &git::UnstageFile,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selected_entry) = self.get_selected_entry() else {
            return;
        };
        let Some(status_entry) = selected_entry.status_entry() else {
            return;
        };
        if status_entry.staging != StageStatus::Unstaged {
            self.change_file_stage(false, vec![status_entry.clone()], cx);
        }
    }

    fn on_commit(&mut self, _: &git::Commit, window: &mut Window, cx: &mut Context<Self>) {
        if self.commit(&self.commit_editor.focus_handle(cx), window, cx) {
            telemetry::event!("Git Committed", source = "Git Panel");
        }
    }

    /// Commits staged changes with the current commit message.
    ///
    /// Returns `true` if the commit was executed, `false` otherwise.
    pub(crate) fn commit(
        &mut self,
        commit_editor_focus_handle: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.amend_pending {
            return false;
        }

        if commit_editor_focus_handle.contains_focused(window, cx) {
            self.commit_changes(
                CommitOptions {
                    amend: false,
                    signoff: self.signoff_enabled,
                    allow_empty: false,
                },
                window,
                cx,
            );
            true
        } else {
            cx.propagate();
            false
        }
    }

    fn on_amend(&mut self, _: &git::Amend, window: &mut Window, cx: &mut Context<Self>) {
        if self.amend(&self.commit_editor.focus_handle(cx), window, cx) {
            telemetry::event!("Git Amended", source = "Git Panel");
        }
    }

    /// Amends the most recent commit with staged changes and/or an updated commit message.
    ///
    /// Uses a two-stage workflow where the first invocation loads the commit
    /// message for editing, second invocation performs the amend. Returns
    /// `true` if the amend was executed, `false` otherwise.
    pub(crate) fn amend(
        &mut self,
        commit_editor_focus_handle: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if commit_editor_focus_handle.contains_focused(window, cx) {
            if self.head_commit(cx).is_some() {
                if !self.amend_pending {
                    self.set_amend_pending(true, cx);
                    self.load_last_commit_message(cx);

                    return false;
                } else {
                    self.commit_changes(
                        CommitOptions {
                            amend: true,
                            signoff: self.signoff_enabled,
                            allow_empty: false,
                        },
                        window,
                        cx,
                    );

                    return true;
                }
            }
            return false;
        } else {
            cx.propagate();
            return false;
        }
    }
    pub fn head_commit(&self, cx: &App) -> Option<CommitDetails> {
        self.active_repository
            .as_ref()
            .and_then(|repo| repo.read(cx).head_commit.as_ref())
            .cloned()
    }

    pub fn load_last_commit_message(&mut self, cx: &mut Context<Self>) {
        let Some(head_commit) = self.head_commit(cx) else {
            return;
        };

        let recent_sha = head_commit.sha.to_string();
        let detail_task = self.load_commit_details(recent_sha, cx);
        cx.spawn(async move |this, cx| {
            if let Ok(message) = detail_task.await.map(|detail| detail.message) {
                this.update(cx, |this, cx| {
                    this.commit_message_buffer(cx).update(cx, |buffer, cx| {
                        let start = buffer.anchor_before(0);
                        let end = buffer.anchor_after(buffer.len());
                        buffer.edit([(start..end, message)], None, cx);
                    });
                })
                .log_err();
            }
        })
        .detach();
    }

    fn custom_or_suggested_commit_message(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let git_commit_language = self
            .commit_editor
            .read(cx)
            .language_at(MultiBufferOffset(0), cx);
        let message = self.commit_editor.read(cx).text(cx);
        if message.is_empty() {
            return self
                .suggest_commit_message(cx)
                .filter(|message| !message.trim().is_empty());
        } else if message.trim().is_empty() {
            return None;
        }
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(message, cx);
            buffer.set_language(git_commit_language, cx);
            buffer
        });
        let editor = cx.new(|cx| Editor::for_buffer(buffer, None, window, cx));
        let wrapped_message = editor.update(cx, |editor, cx| {
            editor.select_all(&Default::default(), window, cx);
            editor.rewrap_impl(
                RewrapOptions {
                    override_language_settings: false,
                    preserve_existing_whitespace: true,
                    line_length: None,
                },
                cx,
            );
            editor.text(cx)
        });
        if wrapped_message.trim().is_empty() {
            return None;
        }
        Some(wrapped_message)
    }

    fn has_commit_message(&self, cx: &mut Context<Self>) -> bool {
        let text = self.commit_editor.read(cx).text(cx);
        if !text.trim().is_empty() {
            true
        } else if text.is_empty() {
            self.suggest_commit_message(cx)
                .is_some_and(|text| !text.trim().is_empty())
        } else {
            false
        }
    }

    pub(crate) fn commit_changes(
        &mut self,
        options: CommitOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        let error_spawn = |message, window: &mut Window, cx: &mut App| {
            let prompt = window.prompt(
                PromptLevel::Warning,
                message,
                None,
                &[gpui::PromptButton::ok(t("Ok"))],
                cx,
            );
            cx.spawn(async move |_| {
                prompt.await.ok();
            })
            .detach();
        };

        if self.has_unstaged_conflicts() {
            error_spawn(
                t("There are still conflicts. You must stage these before committing"),
                window,
                cx,
            );
            return;
        }

        let askpass = self.askpass_delegate("git commit", window, cx);
        let commit_message = self.custom_or_suggested_commit_message(window, cx);

        let Some(message) = commit_message else {
            self.commit_editor
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
            return;
        };

        let committed_in = active_repository.clone();
        let task = if self.has_staged_changes() {
            // Repository serializes all git operations, so we can just send a commit immediately
            let commit_task = active_repository.update(cx, |repo, cx| {
                repo.commit(message.into(), None, options, askpass, cx)
            });
            cx.background_spawn(async move { commit_task.await? })
        } else {
            let changed_files = self
                .entries
                .iter()
                .filter_map(|entry| entry.status_entry())
                .filter(|status_entry| !status_entry.status.is_created())
                .map(|status_entry| status_entry.repo_path.clone())
                .collect::<Vec<_>>();

            if changed_files.is_empty() && !options.amend {
                error_spawn(t("No changes to commit"), window, cx);
                return;
            }

            let stage_task =
                active_repository.update(cx, |repo, cx| repo.stage_entries(changed_files, cx));
            cx.spawn(async move |_, cx| {
                stage_task.await?;
                let commit_task = active_repository.update(cx, |repo, cx| {
                    repo.commit(message.into(), None, options, askpass, cx)
                });
                commit_task.await?
            })
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.pending_commit.take();

                match result {
                    Ok(()) => {
                        if options.amend {
                            this.set_amend_pending(false, cx);
                        } else {
                            this.commit_editor
                                .update(cx, |editor, cx| editor.clear(window, cx));
                            this.original_commit_message = None;
                        }
                    }
                    Err(e) => {
                        this.note_failed_commit(&committed_in, &e, cx);
                        this.show_error_toast("commit", e, cx)
                    }
                }
            })
            .ok();
        });

        self.failed_commit = None;
        self.pending_commit = Some(task);
    }

    pub(crate) fn uncommit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        telemetry::event!("Git Uncommitted");

        let confirmation = self.check_for_pushed_commits(window, cx);
        let prior_head = self.load_commit_details("HEAD".to_string(), cx);

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = maybe!(async {
                if let Ok(true) = confirmation.await {
                    let prior_head = prior_head.await?;

                    repo.update(cx, |repo, cx| {
                        repo.reset("HEAD^".to_string(), ResetMode::Soft, cx)
                    })
                    .await??;

                    Ok(Some(prior_head))
                } else {
                    Ok(None)
                }
            })
            .await;

            this.update_in(cx, |this, window, cx| {
                this.pending_commit.take();
                match result {
                    Ok(None) => {}
                    Ok(Some(prior_commit)) => {
                        this.commit_editor.update(cx, |editor, cx| {
                            editor.set_text(prior_commit.message, window, cx)
                        });
                    }
                    Err(e) => this.show_error_toast("reset", e, cx),
                }
            })
            .ok();
        });

        self.pending_commit = Some(task);
    }

    fn check_for_pushed_commits(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = anyhow::Result<bool>> + use<> {
        let repo = self.active_repository.clone();
        let mut cx = window.to_async(cx);

        async move {
            let repo = repo.context(mark("No active repository"))?;

            let pushed_to: Vec<SharedString> = repo
                .update(&mut cx, |repo, _| repo.check_for_pushed_commits())
                .await??;

            if pushed_to.is_empty() {
                Ok(true)
            } else {
                #[derive(strum::EnumIter, strum::VariantNames)]
                #[strum(serialize_all = "title_case")]
                enum CancelUncommit {
                    Uncommit,
                    Cancel,
                }
                let detail = tr!(
                    "This commit was already pushed to {remotes}.",
                    remotes = pushed_to.into_iter().join(", ")
                );
                let result = cx
                    .update(|window, cx| prompt(t("Are you sure?"), Some(&detail), window, cx))?
                    .await?;

                match result {
                    CancelUncommit::Cancel => Ok(false),
                    CancelUncommit::Uncommit => Ok(true),
                }
            }
        }
    }

    /// Suggests a commit message based on the changed files and their statuses
    pub fn suggest_commit_message(&self, cx: &App) -> Option<String> {
        if let Some(merge_message) = self
            .active_repository
            .as_ref()
            .and_then(|repo| repo.read(cx).merge.message.as_ref())
        {
            return Some(merge_message.to_string());
        }

        let git_status_entry = if let Some(staged_entry) = &self.single_staged_entry {
            Some(staged_entry)
        } else if self.total_staged_count() == 0
            && let Some(single_tracked_entry) = &self.single_tracked_entry
        {
            Some(single_tracked_entry)
        } else {
            None
        }?;

        let action_text = if git_status_entry.status.is_deleted() {
            Some("Delete")
        } else if git_status_entry.status.is_created() {
            Some("Create")
        } else if git_status_entry.status.is_modified() {
            Some("Update")
        } else {
            None
        }?;

        let file_name = git_status_entry
            .repo_path
            .file_name()
            .unwrap_or_default()
            .to_string();

        Some(format!("{} {}", action_text, file_name))
    }

    fn split_patch(patch: &str) -> Vec<String> {
        let mut result = Vec::new();
        let mut current_patch = String::new();

        for line in patch.lines() {
            if line.starts_with("---") && !current_patch.is_empty() {
                result.push(current_patch.trim_end_matches('\n').into());
                current_patch = String::new();
            }
            current_patch.push_str(line);
            current_patch.push('\n');
        }

        if !current_patch.is_empty() {
            result.push(current_patch.trim_end_matches('\n').into());
        }

        result
    }
    fn truncate_iteratively(patch: &str, max_bytes: usize) -> String {
        let mut current_size = patch.len();
        if current_size <= max_bytes {
            return patch.to_string();
        }
        let file_patches = Self::split_patch(patch);
        let mut file_infos: Vec<TruncatedPatch> = file_patches
            .iter()
            .filter_map(|patch| TruncatedPatch::from_unified_diff(patch))
            .collect();

        if file_infos.is_empty() {
            return patch.to_string();
        }

        current_size = file_infos.iter().map(|f| f.calculate_size()).sum::<usize>();
        while current_size > max_bytes {
            let file_idx = file_infos
                .iter()
                .enumerate()
                .filter(|(_, f)| f.hunks_to_keep > 1)
                .max_by_key(|(_, f)| f.hunks_to_keep)
                .map(|(idx, _)| idx);
            match file_idx {
                Some(idx) => {
                    let file = &mut file_infos[idx];
                    let size_before = file.calculate_size();
                    file.hunks_to_keep -= 1;
                    let size_after = file.calculate_size();
                    let saved = size_before.saturating_sub(size_after);
                    current_size = current_size.saturating_sub(saved);
                }
                None => {
                    break;
                }
            }
        }

        file_infos
            .iter()
            .map(|info| info.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn compress_commit_diff(diff_text: &str, max_bytes: usize) -> String {
        if diff_text.len() <= max_bytes {
            return diff_text.to_string();
        }

        let mut compressed = diff_text
            .lines()
            .map(|line| {
                if line.len() > 256 {
                    format!("{}...[truncated]\n", &line[..line.floor_char_boundary(256)])
                } else {
                    format!("{}\n", line)
                }
            })
            .collect::<Vec<_>>()
            .join("");

        if compressed.len() <= max_bytes {
            return compressed;
        }

        compressed = Self::truncate_iteratively(&compressed, max_bytes);

        compressed
    }

    /// Generates a commit message using an LLM.
    fn get_fetch_options(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<FetchOptions>> {
        let repo = self.active_repository.clone();
        let workspace = self.workspace.clone();

        cx.spawn_in(window, async move |_, cx| {
            let repo = repo?;
            let remotes = repo
                .update(cx, |repo, _| repo.get_remotes(None, false))
                .await
                .ok()?
                .log_err()?;

            let mut remotes: Vec<_> = remotes.into_iter().map(FetchOptions::Remote).collect();
            if remotes.len() > 1 {
                remotes.push(FetchOptions::All);
            }
            let selection = cx
                .update(|window, cx| {
                    picker_prompt::prompt(
                        t("Pick which remote to fetch"),
                        remotes.iter().map(|r| r.name()).collect(),
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok()?
                .await?;
            remotes.get(selection).cloned()
        })
    }

    pub(crate) fn fetch(
        &mut self,
        is_fetch_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_push_and_pull(cx) {
            return;
        }

        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        telemetry::event!("Git Fetched");
        let askpass = self.askpass_delegate("git fetch", window, cx);
        let this = cx.weak_entity();

        let fetch_options = if is_fetch_all {
            Task::ready(Some(FetchOptions::All))
        } else {
            self.get_fetch_options(window, cx)
        };

        window
            .spawn(cx, async move |cx| {
                let Some(fetch_options) = fetch_options.await else {
                    return Ok(());
                };
                let fetch = repo.update(cx, |repo, cx| {
                    repo.fetch(fetch_options.clone(), askpass, cx)
                });

                let remote_message = fetch.await?;
                this.update(cx, |this, cx| {
                    let action = match fetch_options {
                        FetchOptions::All => RemoteAction::Fetch(None),
                        FetchOptions::Remote(remote) | FetchOptions::Refspec { remote, .. } => {
                            RemoteAction::Fetch(Some(remote))
                        }
                    };
                    match remote_message {
                        Ok(remote_message) => {
                            this.show_remote_output(action, remote_message, &repo, cx)
                        }
                        Err(e) => {
                            log::error!("Error while fetching {:?}", e);
                            this.show_error_toast(action.name(), e, cx)
                        }
                    }

                    anyhow::Ok(())
                })
                .ok();
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
    }

    pub(crate) fn git_clone(&mut self, repo: String, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();

        crate::clone::clone_and_open(
            repo.into(),
            workspace,
            window,
            cx,
            Arc::new(|_workspace: &mut workspace::Workspace, _window, _cx| {}),
        );
    }

    pub(crate) fn git_init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let worktrees = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .collect::<Vec<_>>();

        let worktree = if worktrees.len() == 1 {
            Task::ready(Some(worktrees.first().unwrap().clone()))
        } else if worktrees.is_empty() {
            let result = window.prompt(
                PromptLevel::Warning,
                t("Unable to initialize a git repository"),
                Some(t("Open a directory first")),
                &[gpui::PromptButton::ok(t("Ok"))],
                cx,
            );
            cx.background_executor()
                .spawn(async move {
                    result.await.ok();
                })
                .detach();
            return;
        } else {
            let worktree_directories = worktrees
                .iter()
                .map(|worktree| worktree.read(cx).abs_path())
                .map(|worktree_abs_path| {
                    if let Ok(path) = worktree_abs_path.strip_prefix(util::paths::home_dir()) {
                        Path::new("~")
                            .join(path)
                            .to_string_lossy()
                            .to_string()
                            .into()
                    } else {
                        worktree_abs_path.to_string_lossy().into_owned().into()
                    }
                })
                .collect_vec();
            let prompt = picker_prompt::prompt(
                t("Where would you like to initialize this git repository?"),
                worktree_directories,
                self.workspace.clone(),
                window,
                cx,
            );

            cx.spawn(async move |_, _| prompt.await.map(|ix| worktrees[ix].clone()))
        };

        cx.spawn_in(window, async move |this, cx| {
            let worktree = match worktree.await {
                Some(worktree) => worktree,
                None => {
                    return;
                }
            };

            let Ok(result) = this.update(cx, |this, cx| {
                let fallback_branch_name = GitPanelSettings::get_global(cx)
                    .fallback_branch_name
                    .clone();
                this.project.read(cx).git_init(
                    worktree.read(cx).abs_path(),
                    fallback_branch_name,
                    cx,
                )
            }) else {
                return;
            };

            let result = result.await;

            this.update_in(cx, |this, _, cx| match result {
                Ok(()) => {}
                Err(e) => this.show_error_toast("init", e, cx),
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn pull(&mut self, rebase: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_push_and_pull(cx) {
            return;
        }
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let Some(branch) = repo.read(cx).branch.as_ref() else {
            return;
        };
        telemetry::event!("Git Pulled");
        let branch = branch.clone();
        let remote = self.get_remote(false, false, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let remote = match remote.await {
                Ok(Some(remote)) => remote,
                Ok(None) => {
                    return Ok(());
                }
                Err(e) => {
                    log::error!("Failed to get current remote: {}", e);
                    this.update(cx, |this, cx| this.show_error_toast("pull", e, cx))
                        .ok();
                    return Ok(());
                }
            };

            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(format!("git pull {}", remote.name), window, cx)
            })?;

            let branch_name = branch
                .upstream
                .is_none()
                .then(|| branch.name().to_owned().into());

            let pull = repo.update(cx, |repo, cx| {
                repo.pull(branch_name, remote.name.clone(), rebase, askpass, cx)
            });

            let remote_message = pull.await?;

            let action = RemoteAction::Pull(remote);
            this.update(cx, |this, cx| match remote_message {
                Ok(remote_message) => this.show_remote_output(action, remote_message, &repo, cx),
                Err(e) => {
                    log::error!("Error while pulling {:?}", e);
                    this.show_error_toast(action.name(), e, cx)
                }
            })
            .ok();

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn push(
        &mut self,
        force_push: bool,
        select_remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_push_and_pull(cx) {
            return;
        }
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let Some(branch) = repo.read(cx).branch.as_ref() else {
            return;
        };
        telemetry::event!("Git Pushed");
        let branch = branch.clone();

        let options = if force_push {
            Some(PushOptions::Force)
        } else {
            match branch.upstream {
                Some(Upstream {
                    tracking: UpstreamTracking::Gone,
                    ..
                })
                | None => Some(PushOptions::SetUpstream),
                _ => None,
            }
        };
        let remote = self.get_remote(select_remote, true, window, cx);

        cx.spawn_in(window, async move |this, cx| {
            let remote = match remote.await {
                Ok(Some(remote)) => remote,
                Ok(None) => {
                    return Ok(());
                }
                Err(e) => {
                    log::error!("Failed to get current remote: {}", e);
                    this.update(cx, |this, cx| this.show_error_toast("push", e, cx))
                        .ok();
                    return Ok(());
                }
            };

            let planned = PushDestination {
                remote: remote.name.to_string(),
                branch: branch
                    .upstream
                    .as_ref()
                    .filter(|u| matches!(u.tracking, UpstreamTracking::Tracked(_)))
                    .and_then(|u| u.branch_name())
                    .unwrap_or_else(|| branch.name())
                    .to_owned(),
                options,
            };
            let Some(destination) =
                push_destination::confirm(&repo, branch.name(), planned, cx).await?
            else {
                return Ok(());
            };

            let askpass_delegate = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(format!("git push {}", remote.name), window, cx)
            })?;

            let push = repo.update(cx, |repo, cx| {
                repo.push(
                    branch.name().to_owned().into(),
                    destination.branch.into(),
                    remote.name.clone(),
                    destination.options,
                    askpass_delegate,
                    cx,
                )
            });

            let remote_output = push.await?;

            let action = RemoteAction::Push(branch.name().to_owned().into(), remote);
            this.update(cx, |this, cx| match remote_output {
                Ok(remote_message) => this.show_remote_output(action, remote_message, &repo, cx),
                Err(e) => {
                    log::error!("Error while pushing {:?}", e);
                    this.show_error_toast(action.name(), e, cx)
                }
            })?;

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Shows the form when the branch's host has one here and someone is
    /// signed in to it, and the host's own page otherwise.
    pub fn create_pull_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open_pull_request_form(false, window, cx) {
            self.open_pull_request_page(window, cx);
        }
    }

    fn open_pull_request_form(
        &mut self,
        write_with_agent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.project.read(cx).is_via_collab() {
            return false;
        }
        let Some((workspace, repository)) =
            self.workspace.upgrade().zip(self.active_repository.clone())
        else {
            return false;
        };
        let Some(host) = pull_request_host(repository.read(cx), cx) else {
            return false;
        };
        let issue = crate::branch_panel::linked_issue(&self.project, &repository, cx);
        cx.spawn_in(window, async move |this, cx| {
            let form = cx.update(|window, cx| {
                host.open_form(workspace, repository, issue, write_with_agent, window, cx)
            })?;
            if !form.await {
                this.update_in(cx, |this, window, cx| {
                    if write_with_agent {
                        this.fill_pull_request_page(window, cx);
                    } else {
                        this.open_pull_request_page(window, cx);
                    }
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        true
    }

    fn open_pull_request_page(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pull_request_url(cx) {
            Ok((url, _)) => cx.open_url(url.as_str()),
            Err(err) => self.report_pull_request_error(err, window, cx),
        }
    }

    fn report_pull_request_error(
        &self,
        err: anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        log::error!("Error while creating pull request {:?}", err);
        cx.defer_in(window, |panel, _window, cx| {
            panel.show_error_toast("create pull request", err, cx);
        });
    }

    /// The host's page for opening a pull request from the current branch, and
    /// whether that host is GitHub, the one whose page takes a title and body.
    fn pull_request_url(&self, cx: &App) -> anyhow::Result<(url::Url, bool)> {
        let repo = self
            .active_repository
            .clone()
            .ok_or_else(|| anyhow::anyhow!(mark("No active repository")))?;

        let (branch, remote_origin, remote_upstream) = {
            let repository = repo.read(cx);
            (
                repository.branch.clone(),
                repository.remote_origin_url.clone(),
                repository.remote_upstream_url.clone(),
            )
        };

        let branch = branch.ok_or_else(|| anyhow::anyhow!(mark("No active branch")))?;
        let source_branch = branch
            .upstream
            .as_ref()
            .filter(|upstream| matches!(upstream.tracking, UpstreamTracking::Tracked(_)))
            .and_then(|upstream| upstream.branch_name())
            .ok_or_else(|| anyhow::anyhow!(mark("No remote configured for repository")))?;
        let source_branch = source_branch.to_string();

        let remote_url = branch
            .upstream
            .as_ref()
            .and_then(|upstream| match upstream.remote_name() {
                Some("upstream") => remote_upstream.as_deref(),
                Some(_) => remote_origin.as_deref(),
                None => None,
            })
            .or(remote_origin.as_deref())
            .or(remote_upstream.as_deref())
            .ok_or_else(|| anyhow::anyhow!(mark("No remote configured for repository")))?;
        let remote_url = remote_url.to_string();

        let provider_registry = GitHostingProviderRegistry::global(cx);
        let Some((provider, parsed_remote)) =
            git::parse_git_remote_url(provider_registry, &remote_url)
        else {
            return Err(anyhow::anyhow!(tr_message!(
                "Unsupported remote URL: {remote_url}",
                remote_url
            )));
        };

        let Some(url) = provider.build_create_pull_request_url(&parsed_remote, &source_branch)
        else {
            return Err(anyhow::anyhow!(mark(
                "Unable to construct pull request URL"
            )));
        };
        Ok((url, provider.name() == "GitHub"))
    }

    /// The same, with a title and description the commit box's agent writes
    /// from the branch's changes. Run again while it writes for the host's
    /// page to stop it.
    pub fn create_pull_request_with_description(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.generating_pull_request.take().is_some() {
            return;
        }
        if !self.open_pull_request_form(true, window, cx) {
            self.fill_pull_request_page(window, cx);
        }
    }

    fn fill_pull_request_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (url, is_github) = match self.pull_request_url(cx) {
            Ok(found) => found,
            Err(err) => return self.report_pull_request_error(err, window, cx),
        };
        if !is_github {
            return self.report_pull_request_error(
                anyhow::anyhow!(mark("Only GitHub's pull request page can be filled in")),
                window,
                cx,
            );
        }
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let Some(writing) =
            write_pull_request_description(&self.project.downgrade(), repository, cx)
        else {
            return self.report_pull_request_error(
                anyhow::anyhow!(mark(
                    "Choose an agent with the commit box's Generate Commit Message button first"
                )),
                window,
                cx,
            );
        };
        struct WritingPullRequest;
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(
                    workspace::Toast::new(
                        workspace::notifications::NotificationId::unique::<WritingPullRequest>(),
                        t("Writing the pull request description…"),
                    )
                    .autohide(),
                    cx,
                )
            });
        }
        self.generating_pull_request = Some(cx.spawn_in(window, async move |this, cx| {
            let draft = writing.await;
            this.update_in(cx, |this, window, cx| {
                this.generating_pull_request = None;
                match draft {
                    Ok(draft) => cx.open_url(filled_pull_request_url(url, &draft).as_str()),
                    Err(err) => this.report_pull_request_error(err, window, cx),
                }
            })
            .ok();
        }));
    }

    fn askpass_delegate(
        &self,
        operation: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AskPassDelegate {
        let workspace = self.workspace.clone();
        let operation = operation.into();
        let window = window.window_handle();
        AskPassDelegate::new(&mut cx.to_async(), move |prompt, tx, cx| {
            window
                .update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            AskPassModal::new(operation.clone(), prompt.into(), tx, window, cx)
                        });
                    })
                })
                .ok();
        })
    }

    fn can_push_and_pull(&self, cx: &App) -> bool {
        !self.project.read(cx).is_via_collab()
    }

    fn get_remote(
        &mut self,
        always_select: bool,
        is_push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = anyhow::Result<Option<Remote>>> + use<> {
        let repo = self.active_repository.clone();
        let workspace = self.workspace.clone();
        let mut cx = window.to_async(cx);

        async move {
            let repo = repo.context(mark("No active repository"))?;
            let current_remotes: Vec<Remote> = repo
                .update(&mut cx, |repo, _| {
                    let current_branch = if always_select {
                        None
                    } else {
                        let current_branch =
                            repo.branch.as_ref().context(mark("No active branch"))?;
                        Some(current_branch.name().to_string())
                    };
                    anyhow::Ok(repo.get_remotes(current_branch, is_push))
                })?
                .await??;

            let current_remotes: Vec<_> = current_remotes
                .into_iter()
                .map(|remotes| remotes.name)
                .collect();
            let selection = cx
                .update(|window, cx| {
                    picker_prompt::prompt(
                        t("Pick which remote to push to"),
                        current_remotes.clone(),
                        workspace,
                        window,
                        cx,
                    )
                })?
                .await;

            Ok(selection.map(|selection| Remote {
                name: current_remotes[selection].clone(),
            }))
        }
    }

    fn toggle_sort_by_path(
        &mut self,
        _: &ToggleSortByPath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_setting = GitPanelSettings::get_global(cx).sort_by_path;
        if let Some(workspace) = self.workspace.upgrade() {
            let workspace = workspace.read(cx);
            let fs = workspace.app_state().fs.clone();
            cx.update_global::<SettingsStore, _>(|store, _cx| {
                store.update_settings_file(fs, move |settings, _cx| {
                    settings.git_panel.get_or_insert_default().sort_by_path =
                        Some(!current_setting);
                });
            });
        }
    }

    fn toggle_tree_view(&mut self, _: &ToggleTreeView, _: &mut Window, cx: &mut Context<Self>) {
        let current_setting = GitPanelSettings::get_global(cx).tree_view;
        if let Some(workspace) = self.workspace.upgrade() {
            let workspace = workspace.read(cx);
            let fs = workspace.app_state().fs.clone();
            cx.update_global::<SettingsStore, _>(|store, _cx| {
                store.update_settings_file(fs, move |settings, _cx| {
                    settings.git_panel.get_or_insert_default().tree_view = Some(!current_setting);
                });
            })
        }
    }

    fn toggle_directory(&mut self, key: &TreeKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.view_mode.tree_state_mut() {
            let expanded = state.expanded_dirs.entry(key.clone()).or_insert(true);
            *expanded = !*expanded;
            self.update_visible_entries(window, cx);
        } else {
            util::debug_panic!("Attempted to toggle directory in flat Git Panel state");
        }
    }

    fn schedule_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = cx.entity().downgrade();
        self.reopen_commit_buffer(window, cx);
        self.update_visible_entries_task = cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(UPDATE_DEBOUNCE).await;
            if let Some(git_panel) = handle.upgrade() {
                git_panel
                    .update_in(cx, |git_panel, window, cx| {
                        git_panel.update_visible_entries(window, cx);
                    })
                    .ok();
            }
        });
    }

    fn reopen_commit_buffer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_repo) = self.active_repository.as_ref() else {
            return;
        };
        let load_buffer = active_repo.update(cx, |active_repo, cx| {
            let project = self.project.read(cx);
            active_repo.open_commit_buffer(
                Some(project.languages().clone()),
                project.buffer_store().clone(),
                cx,
            )
        });
        let load_template = self.load_commit_template(cx);

        cx.spawn_in(window, async move |git_panel, cx| {
            let buffer = load_buffer.await?;
            let template = load_template.await?;

            git_panel.update_in(cx, |git_panel, window, cx| {
                git_panel.commit_template = template;
                if buffer.read(cx).text().trim().is_empty() {
                    let template_text = git_panel
                        .commit_template
                        .as_ref()
                        .map(|t| t.template.clone())
                        .unwrap_or_default();
                    if !template_text.is_empty() {
                        buffer.update(cx, |buffer, cx| {
                            let start = buffer.anchor_before(0);
                            let end = buffer.anchor_after(buffer.len());
                            buffer.edit([(start..end, template_text)], None, cx);
                        });
                    }
                }

                if git_panel
                    .commit_editor
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .as_singleton()
                    .as_ref()
                    != Some(&buffer)
                {
                    git_panel.commit_editor = cx.new(|cx| {
                        commit_message_editor(
                            buffer,
                            git_panel.suggest_commit_message(cx).map(SharedString::from),
                            git_panel.project.clone(),
                            true,
                            window,
                            cx,
                        )
                    });
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn update_visible_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path_style = self.project.read(cx).path_style(cx);
        let bulk_staging = self.bulk_staging.take();

        self.active_repository = self.project.read(cx).active_repository(cx);
        self.entries.clear();
        self.entries_indices.clear();
        self.single_staged_entry.take();
        self.single_tracked_entry.take();
        self.conflicted_count = 0;
        self.conflicted_staged_count = 0;
        self.changes_count = 0;
        self.new_count = 0;
        self.tracked_count = 0;
        self.new_staged_count = 0;
        self.tracked_staged_count = 0;
        self.entry_count = 0;
        self.max_width_item_index = None;

        let sort_by_path = GitPanelSettings::get_global(cx).sort_by_path;
        let is_tree_view = matches!(self.view_mode, GitPanelViewMode::Tree(_));

        let mut staged_entries = Vec::new();
        let mut changed_entries = Vec::new();
        let mut has_conflicts = false;
        let mut tracked_entries = Vec::new();
        let mut single_staged_entry = None;
        let mut staged_count = 0;
        let mut seen_directories = HashSet::default();
        let mut max_width_estimate = 0usize;
        let mut max_width_item_index = None;

        let Some(repo) = self.active_repository.as_ref() else {
            // Just clear entries if no repository is active.
            cx.notify();
            return;
        };

        let repo = repo.read(cx);

        self.stash_entries = repo.cached_stash();

        for entry in repo.cached_status() {
            self.changes_count += 1;
            let is_conflict = repo.had_conflict_on_last_merge_head_change(&entry.repo_path);
            let staging = entry.status.staging();

            if let Some(pending) = repo.pending_ops_for_path(&entry.repo_path)
                && pending
                    .ops
                    .iter()
                    .any(|op| op.git_status == pending_op::GitStatus::Reverted && op.finished())
            {
                continue;
            }

            let entry = GitStatusEntry {
                repo_path: entry.repo_path.clone(),
                status: entry.status,
                staging,
                diff_stat: entry.diff_stat,
                section: Section::Changes,
            };

            if staging.has_staged() {
                staged_count += 1;
                single_staged_entry = Some(GitStatusEntry {
                    section: Section::Staged,
                    ..entry.clone()
                });
            }

            has_conflicts |= is_conflict;
            if !is_conflict && !entry.status.is_created() {
                tracked_entries.push(entry.clone());
            }

            for section in Section::for_staging(staging) {
                let row = GitStatusEntry {
                    section,
                    ..entry.clone()
                };
                match section {
                    Section::Staged => staged_entries.push(row),
                    Section::Changes => changed_entries.push(row),
                }
            }
        }

        // The status arrives in path order, which a tree keeps by building itself from paths.
        // A flat list sorted by status puts conflicts first and new files last within each list.
        if !is_tree_view && !sort_by_path {
            for entries in [&mut staged_entries, &mut changed_entries] {
                entries.sort_by_key(|entry| {
                    if repo.had_conflict_on_last_merge_head_change(&entry.repo_path) {
                        0
                    } else if entry.status.is_created() {
                        2
                    } else {
                        1
                    }
                });
            }
        }

        if !has_conflicts {
            if staged_count == 1
                && let Some(entry) = single_staged_entry.as_ref()
            {
                if let Some(ops) = repo.pending_ops_for_path(&entry.repo_path) {
                    if ops.staged() {
                        self.single_staged_entry = single_staged_entry;
                    }
                } else {
                    self.single_staged_entry = single_staged_entry;
                }
            } else if repo.pending_ops_summary().item_summary.staging_count == 1
                && let Some(ops) = repo.pending_ops().find(|ops| ops.staging())
            {
                self.single_staged_entry =
                    repo.status_for_path(&ops.repo_path)
                        .map(|status| GitStatusEntry {
                            repo_path: ops.repo_path.clone(),
                            status: status.status,
                            staging: StageStatus::Staged,
                            diff_stat: status.diff_stat,
                            section: Section::Staged,
                        });
            }
        }

        if !has_conflicts && tracked_entries.len() == 1 {
            self.single_tracked_entry = tracked_entries.pop();
        }

        let mut push_entry =
            |this: &mut Self,
             entry: GitListEntry,
             is_visible: bool,
             logical_indices: Option<&mut Vec<usize>>| {
                if let Some(estimate) =
                    this.width_estimate_for_list_entry(is_tree_view, &entry, path_style)
                {
                    if estimate > max_width_estimate {
                        max_width_estimate = estimate;
                        max_width_item_index = Some(this.entries.len());
                    }
                }

                // A file in both lists is found at its row in Changes, the later one: that is the
                // row with something left to stage.
                if let Some(repo_path) = entry.status_entry().map(|status| status.repo_path.clone())
                {
                    this.entries_indices.insert(repo_path, this.entries.len());
                }

                if let (Some(indices), true) = (logical_indices, is_visible) {
                    indices.push(this.entries.len());
                }

                this.entries.push(entry);
            };

        macro_rules! take_section_entries {
            () => {
                [
                    (Section::Staged, std::mem::take(&mut staged_entries)),
                    (Section::Changes, std::mem::take(&mut changed_entries)),
                ]
            };
        }

        match &mut self.view_mode {
            GitPanelViewMode::Tree(tree_state) => {
                tree_state.logical_indices.clear();
                tree_state.directory_descendants.clear();

                // This is just to get around the borrow checker
                // because push_entry mutably borrows self
                let mut tree_state = std::mem::take(tree_state);

                for (section, entries) in take_section_entries!() {
                    if entries.is_empty() {
                        continue;
                    }

                    push_entry(
                        self,
                        GitListEntry::Header(GitHeaderEntry { header: section }),
                        true,
                        Some(&mut tree_state.logical_indices),
                    );

                    for (entry, is_visible) in
                        tree_state.build_tree_entries(section, entries, &mut seen_directories)
                    {
                        push_entry(
                            self,
                            entry,
                            is_visible,
                            Some(&mut tree_state.logical_indices),
                        );
                    }
                }

                tree_state
                    .expanded_dirs
                    .retain(|key, _| seen_directories.contains(key));
                self.view_mode = GitPanelViewMode::Tree(tree_state);
            }
            GitPanelViewMode::Flat => {
                for (section, entries) in take_section_entries!() {
                    if entries.is_empty() {
                        continue;
                    }

                    push_entry(
                        self,
                        GitListEntry::Header(GitHeaderEntry { header: section }),
                        true,
                        None,
                    );

                    for entry in entries {
                        push_entry(self, GitListEntry::Status(entry), true, None);
                    }
                }
            }
        }

        self.max_width_item_index = max_width_item_index;

        self.update_counts(repo);

        self.bulk_staging = bulk_staging.filter(|op| op.repo_id == repo.id);

        self.select_first_entry_if_none(window, cx);

        // Off the render path, so an expanded section gets its data even when the panel opens
        // already expanded — while a collapsed one still never asks. Idempotent per branch.
        if self.section_expanded(PanelSectionKind::Commits) {
            self.ensure_commits_loaded(cx);
        }
        if self.section_expanded(PanelSectionKind::Graph) {
            self.ensure_graph_loaded(cx);
        }

        let suggested_commit_message = self.suggest_commit_message(cx);
        let placeholder_text = suggested_commit_message
            .unwrap_or_else(|| self.commit_placeholder_text(window, cx).to_string());

        self.commit_editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder_text, window, cx)
        });

        cx.notify();
    }

    fn update_counts(&mut self, repo: &Repository) {
        self.show_placeholders = false;
        self.conflicted_count = 0;
        self.conflicted_staged_count = 0;
        self.new_count = 0;
        self.tracked_count = 0;
        self.new_staged_count = 0;
        self.tracked_staged_count = 0;
        self.entry_count = 0;

        // Counted by file: a file in both lists is counted at the row its path resolves to.
        for (index, status_entry) in self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| Some((index, entry.status_entry()?)))
        {
            if self.entries_indices.get(&status_entry.repo_path) != Some(&index) {
                continue;
            }
            self.entry_count += 1;
            let is_staging_or_staged = GitPanel::stage_status_for_entry(status_entry, repo)
                .as_bool()
                .unwrap_or(true);

            if repo.had_conflict_on_last_merge_head_change(&status_entry.repo_path) {
                self.conflicted_count += 1;
                if is_staging_or_staged {
                    self.conflicted_staged_count += 1;
                }
            } else if status_entry.status.is_created() {
                self.new_count += 1;
                if is_staging_or_staged {
                    self.new_staged_count += 1;
                }
            } else {
                self.tracked_count += 1;
                if is_staging_or_staged {
                    self.tracked_staged_count += 1;
                }
            }
        }
    }

    pub(crate) fn has_staged_changes(&self) -> bool {
        self.tracked_staged_count > 0
            || self.new_staged_count > 0
            || self.conflicted_staged_count > 0
    }

    pub(crate) fn has_unstaged_changes(&self) -> bool {
        self.tracked_count > self.tracked_staged_count
            || self.new_count > self.new_staged_count
            || self.conflicted_count > self.conflicted_staged_count
    }

    /// Conflicted entries count: `discard_all_changes` restores them like `restore_tracked_files` does.
    fn has_discardable_changes(&self) -> bool {
        self.tracked_count + self.new_count + self.conflicted_count > 0
    }

    fn has_tracked_changes(&self) -> bool {
        self.tracked_count > 0
    }

    pub fn has_unstaged_conflicts(&self) -> bool {
        self.conflicted_count > 0 && self.conflicted_count != self.conflicted_staged_count
    }

    fn show_error_toast(&self, action: impl Into<SharedString>, e: anyhow::Error, cx: &mut App) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        show_error_toast(workspace, action, e, cx)
    }

    fn show_remote_output(
        &mut self,
        action: RemoteAction,
        info: RemoteCommandOutput,
        repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let repository_name = repository.read(cx).display_name();
        remote_output::show_remote_output(workspace, action, info, Some(repository_name), cx);
    }

    pub fn can_commit(&self) -> bool {
        (self.has_staged_changes() || self.has_tracked_changes()) && !self.has_unstaged_conflicts()
    }

    pub fn can_stage_all(&self) -> bool {
        self.has_unstaged_changes()
    }

    pub fn can_unstage_all(&self) -> bool {
        self.has_staged_changes()
    }

    /// Computes tree indentation depths for visible entries in the given range.
    /// Used by indent guides to render vertical connector lines in tree view.
    fn compute_visible_depths(&self, range: Range<usize>) -> SmallVec<[usize; 64]> {
        let GitPanelViewMode::Tree(state) = &self.view_mode else {
            return SmallVec::new();
        };

        range
            .map(|ix| {
                state
                    .logical_indices
                    .get(ix)
                    .and_then(|&entry_ix| self.entries.get(entry_ix))
                    .map_or(0, |entry| entry.depth())
            })
            .collect()
    }

    fn status_width_estimate(
        tree_view: bool,
        entry: &GitStatusEntry,
        path_style: PathStyle,
        depth: usize,
    ) -> usize {
        if tree_view {
            Self::item_width_estimate(0, entry.display_name(path_style).len(), depth)
        } else {
            Self::item_width_estimate(
                entry.parent_dir(path_style).map(|s| s.len()).unwrap_or(0),
                entry.display_name(path_style).len(),
                0,
            )
        }
    }

    fn width_estimate_for_list_entry(
        &self,
        tree_view: bool,
        entry: &GitListEntry,
        path_style: PathStyle,
    ) -> Option<usize> {
        match entry {
            GitListEntry::Status(status) => Some(Self::status_width_estimate(
                tree_view, status, path_style, 0,
            )),
            GitListEntry::TreeStatus(status) => Some(Self::status_width_estimate(
                tree_view,
                &status.entry,
                path_style,
                status.depth,
            )),
            GitListEntry::Directory(dir) => {
                Some(Self::item_width_estimate(0, dir.name.len(), dir.depth))
            }
            GitListEntry::Header(_) => None,
        }
    }

    fn item_width_estimate(path: usize, file_name: usize, depth: usize) -> usize {
        path + file_name + depth * 2
    }

    fn expand_commit_editor(
        &mut self,
        _: &git::ExpandCommitEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    CommitModal::toggle(workspace, None, window, cx)
                })
                .ok();
        })
    }

    fn is_on_main_branch(&self, cx: &Context<Self>) -> bool {
        let Some(repo) = self.active_repository.as_ref() else {
            return false;
        };

        let Some(branch) = repo.read(cx).branch.as_ref() else {
            return false;
        };

        let branch_name = branch.name();
        matches!(branch_name, "main" | "master")
    }

    /// `git reset HEAD^` needs a parent to reset onto — a repository whose only commit is the
    /// root cannot be uncommitted.
    fn can_uncommit(&self, cx: &Context<Self>) -> bool {
        self.active_repository
            .as_ref()
            .and_then(|repo| repo.read(cx).branch.as_ref())
            .and_then(|branch| branch.most_recent_commit.as_ref())
            .is_some_and(|commit| commit.has_parent)
    }

    fn show_branch_diff(&self, cx: &Context<Self>) -> bool {
        self.active_repository.is_some() && !self.is_on_main_branch(cx)
    }

    /// Names the branch the commit will land on, so the commit box says where it is aiming.
    /// With no branch resolved yet (an unborn HEAD in a fresh repository) this falls back to the
    /// settings value. That is exact for repositories Zode itself initialized, and a guess for
    /// one initialized elsewhere with a different `init.defaultBranch` — cosmetic either way,
    /// since it never decides where the commit actually goes.
    fn commit_placeholder_text(&self, window: &Window, cx: &Context<Self>) -> SharedString {
        let branch = self
            .active_repository
            .as_ref()
            .and_then(|repo| repo.read(cx).branch.as_ref())
            .map(|branch| branch.name().to_owned())
            .unwrap_or_else(|| {
                GitPanelSettings::get_global(cx)
                    .fallback_branch_name
                    .clone()
            });

        match ui::text_for_action(&git::Commit, window, cx) {
            Some(keystroke) => tr!(
                "Message ({keystroke} to commit on \"{branch}\")",
                keystroke,
                branch
            )
            .into(),
            None => tr!("Message (commit on \"{branch}\")", branch).into(),
        }
    }

    fn render_buffer_header_controls(
        &self,
        entity: &Entity<Self>,
        file: &Arc<dyn File>,
        _: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let repo = self.active_repository.as_ref()?.read(cx);
        let project_path = (file.worktree_id(cx), file.path().clone()).into();
        let repo_path = repo.project_path_to_repo_path(&project_path, cx)?;
        let ix = self.entry_by_path(&repo_path)?;
        let entry = self.entries.get(ix)?;

        let is_staging_or_staged = repo
            .pending_ops_for_path(&repo_path)
            .map(|ops| ops.staging() || ops.staged())
            .or_else(|| {
                repo.status_for_path(&repo_path)
                    .and_then(|status| status.status.staging().as_bool())
            })
            .or_else(|| {
                entry
                    .status_entry()
                    .and_then(|entry| entry.staging.as_bool())
            });

        let checkbox = Checkbox::new("stage-file", is_staging_or_staged.into())
            .disabled(!self.has_write_access(cx))
            .fill()
            .elevation(ElevationIndex::Surface)
            .on_click({
                let entry = entry.clone();
                let git_panel = entity.downgrade();
                move |_, window, cx| {
                    git_panel
                        .update(cx, |this, cx| {
                            this.toggle_staged_for_entry(&entry, window, cx);
                            cx.stop_propagation();
                        })
                        .ok();
                }
            });
        Some(
            h_flex()
                .id("start-slot")
                .text_lg()
                .child(checkbox)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    // prevent the list item active state triggering when toggling checkbox
                    cx.stop_propagation();
                })
                .into_any_element(),
        )
    }

    pub fn load_commit_details(
        &self,
        sha: String,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<CommitDetails>> {
        let Some(repo) = self.active_repository.clone() else {
            return Task::ready(Err(anyhow::anyhow!(mark("no active repo"))));
        };
        repo.update(cx, |repo, cx| {
            let show = repo.show(sha);
            cx.spawn(async move |_, _| show.await?)
        })
    }

    fn deploy_entry_context_menu(
        &mut self,
        position: Point<Pixels>,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entries.get(ix).and_then(|e| e.status_entry()) else {
            return;
        };
        let stage_title = match entry.section {
            Section::Staged => t("Unstage File"),
            Section::Changes => t("Stage File"),
        };
        let restore_title = if entry.status.is_created() {
            t("Trash File")
        } else {
            t("Discard Changes")
        };
        let context_menu = ContextMenu::build(window, cx, |context_menu, _, _| {
            let is_created = entry.status.is_created();
            context_menu
                .context(self.focus_handle.clone())
                .action(stage_title, ToggleStaged.boxed_clone())
                .action(restore_title, git::RestoreFile::default().boxed_clone())
                .destructive_entry()
                .action(t("Discard All Changes…"), DiscardAllChanges.boxed_clone())
                .destructive_entry()
                .action_disabled_when(
                    !is_created,
                    t("Add to .gitignore"),
                    git::AddToGitignore.boxed_clone(),
                )
                .separator()
                .action(t("Open Diff"), menu::Confirm.boxed_clone())
                .action(t("Open File"), menu::SecondaryConfirm.boxed_clone())
                .separator()
                .action_disabled_when(
                    is_created,
                    t("View File History"),
                    Box::new(git::FileHistory),
                )
        });
        self.selected_entry = Some(ix);
        self.set_context_menu(context_menu, position, window, cx);
    }

    fn deploy_panel_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let context_menu = git_panel_context_menu(
            self.focus_handle.clone(),
            GitMenuState {
                has_tracked_changes: self.has_tracked_changes(),
                has_staged_changes: self.has_staged_changes(),
                has_unstaged_changes: self.has_unstaged_changes(),
                has_new_changes: self.new_count > 0,
                has_discardable_changes: self.has_discardable_changes(),
                sort_by_path: GitPanelSettings::get_global(cx).sort_by_path,
                has_stash_items: self.stash_entries.entries.len() > 0,
                tree_view: GitPanelSettings::get_global(cx).tree_view,
                can_uncommit: self.can_uncommit(cx),
                show_branch_diff: self.show_branch_diff(cx),
            },
            window,
            cx,
        );
        self.set_context_menu(context_menu, position, window, cx);
    }

    fn set_context_menu(
        &mut self,
        context_menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(
            &context_menu,
            window,
            |this, _, _: &DismissEvent, window, cx| {
                if this.context_menu.as_ref().is_some_and(|context_menu| {
                    context_menu.0.focus_handle(cx).contains_focused(window, cx)
                }) {
                    cx.focus_self(window);
                }
                this.context_menu.take();
                cx.notify();
            },
        );
        self.context_menu = Some((context_menu, position, subscription));
        cx.notify();
    }

    fn has_write_access(&self, cx: &App) -> bool {
        !self.project.read(cx).is_read_only(cx)
    }

    pub fn load_commit_template(
        &self,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<Option<GitCommitTemplate>>> {
        let Some(repo) = self.active_repository.clone() else {
            return Task::ready(Err(anyhow::anyhow!(mark("no active repo"))));
        };
        repo.update(cx, |repo, cx| {
            let rx = repo.load_commit_template_text();
            cx.spawn(async move |_, _| rx.await?)
        })
    }

    pub fn amend_pending(&self) -> bool {
        self.amend_pending
    }

    /// Sets the pending amend state, ensuring that the original commit message
    /// is either saved, when `value` is `true` and there's no pending amend, or
    /// restored, when `value` is `false` and there's a pending amend.
    pub fn set_amend_pending(&mut self, value: bool, cx: &mut Context<Self>) {
        if value && !self.amend_pending {
            let current_message = self.commit_message_buffer(cx).read(cx).text();
            self.original_commit_message = if current_message.trim().is_empty() {
                None
            } else {
                Some(current_message)
            };
        } else if !value && self.amend_pending {
            let message = self.original_commit_message.take().unwrap_or_default();
            self.commit_message_buffer(cx).update(cx, |buffer, cx| {
                let start = buffer.anchor_before(0);
                let end = buffer.anchor_after(buffer.len());
                buffer.edit([(start..end, message)], None, cx);
            });
        }

        self.amend_pending = value;
        self.serialize(cx);
        cx.notify();
    }

    pub fn signoff_enabled(&self) -> bool {
        self.signoff_enabled
    }

    pub fn set_signoff_enabled(&mut self, value: bool, cx: &mut Context<Self>) {
        self.signoff_enabled = value;
        self.serialize(cx);
        cx.notify();
    }

    pub fn toggle_signoff_enabled(
        &mut self,
        _: &Signoff,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_signoff_enabled(!self.signoff_enabled, cx);
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        let serialized_panel = match workspace
            .read_with(&cx, |workspace, cx| {
                Self::serialization_key(workspace).map(|key| (key, KeyValueStore::global(cx)))
            })
            .ok()
            .flatten()
        {
            Some((serialization_key, kvp)) => cx
                .background_spawn(async move { kvp.read_kvp(&serialization_key) })
                .await
                .context("loading git panel")
                .log_err()
                .flatten()
                .map(|panel| serde_json::from_str::<SerializedGitPanel>(&panel))
                .transpose()
                .log_err()
                .flatten(),
            None => None,
        };

        workspace.update_in(&mut cx, |workspace, window, cx| {
            let panel = GitPanel::new(workspace, window, cx);

            if let Some(serialized_panel) = serialized_panel {
                panel.update(cx, |panel, cx| {
                    panel.apply_serialized_state(serialized_panel, cx);
                })
            }

            panel
        })
    }

    /// Stages every row in Changes from the anchor to `index`, the row a shift-click landed on.
    fn stage_bulk(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(op) = self.bulk_staging.as_ref() else {
            return;
        };
        let Some(start) = self.changes_list_start() else {
            return;
        };
        let Some(last) = self.entries.len().checked_sub(1) else {
            return;
        };
        if index < start {
            return;
        }
        let anchor = (start + op.offset).min(last);
        let (from, to) = if index < anchor {
            (index, anchor)
        } else {
            (anchor, index)
        };
        let entries = self
            .entries
            .get(from..=to)
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| entry.status_entry())
            .filter(|entry| entry.section == Section::Changes)
            .cloned()
            .collect::<Vec<_>>();
        self.set_bulk_staging_anchor(from, cx);
        self.change_file_stage(true, entries, cx);
    }

    /// The index of the first row under the Changes header, which is the last list.
    fn changes_list_start(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    GitListEntry::Header(GitHeaderEntry {
                        header: Section::Changes
                    })
                )
            })
            .map(|header| header + 1)
    }

    /// Anchors the next range at row `index`, if it is in Changes.
    fn set_bulk_staging_anchor(&mut self, index: usize, cx: &mut Context<'_, GitPanel>) {
        let Some(repo) = self.active_repository.as_ref() else {
            return;
        };
        let Some(start) = self.changes_list_start().filter(|start| index >= *start) else {
            return;
        };
        self.bulk_staging = Some(BulkStaging {
            repo_id: repo.read(cx).id,
            offset: index - start,
        });
    }

    pub(crate) fn toggle_amend_pending(&mut self, cx: &mut Context<Self>) {
        self.set_amend_pending(!self.amend_pending, cx);
        if self.amend_pending {
            self.load_last_commit_message(cx);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl GitPanel {
    pub fn new_test(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        Self::new(workspace, window, cx)
    }

    pub fn active_repository(&self) -> Option<&Entity<Repository>> {
        self.active_repository.as_ref()
    }
}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project.read(cx);
        let has_entries = !self.entries.is_empty();
        let has_write_access = self.has_write_access(cx);
        let changes_expanded = self.section_expanded(PanelSectionKind::Changes);
        let has_top_edge_handle = self.section_expanded(PanelSectionKind::Graph)
            || self.section_expanded(PanelSectionKind::Commits);

        v_flex()
            .id("git_panel")
            .key_context(self.dispatch_context(window, cx))
            .track_focus(&self.focus_handle)
            .when(has_write_access && !project.is_read_only(cx), |this| {
                this.on_action(cx.listener(Self::toggle_staged_for_selected))
                    .on_action(cx.listener(Self::stage_range))
                    .on_action(cx.listener(GitPanel::on_commit))
                    .on_action(cx.listener(GitPanel::on_amend))
                    .on_action(cx.listener(GitPanel::generate_commit_message))
                    .on_action(cx.listener(GitPanel::toggle_signoff_enabled))
                    .on_action(cx.listener(Self::stage_all))
                    .on_action(cx.listener(Self::unstage_all))
                    .on_action(cx.listener(Self::stage_selected))
                    .on_action(cx.listener(Self::unstage_selected))
                    .on_action(cx.listener(Self::restore_tracked_files))
                    .on_action(cx.listener(Self::revert_selected))
                    .on_action(cx.listener(Self::add_to_gitignore))
                    .on_action(cx.listener(Self::clean_all))
                    .on_action(cx.listener(Self::discard_all_changes))
                    .on_action(cx.listener(Self::stash_all))
                    .on_action(cx.listener(Self::stash_pop))
            })
            .on_action(cx.listener(Self::collapse_selected_entry))
            .on_action(cx.listener(Self::expand_selected_entry))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::first_entry))
            .on_action(cx.listener(Self::next_entry))
            .on_action(cx.listener(Self::previous_entry))
            .on_action(cx.listener(Self::last_entry))
            .on_action(cx.listener(Self::close_panel))
            .on_action(cx.listener(Self::open_diff))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::file_history))
            .on_action(cx.listener(Self::focus_changes_list))
            .on_action(cx.listener(Self::focus_editor))
            .on_action(cx.listener(Self::expand_commit_editor))
            .on_action(cx.listener(Self::toggle_sort_by_path))
            .on_action(cx.listener(Self::toggle_tree_view))
            .on_action(cx.listener(Self::toggle_zoom))
            .on_drag_move::<DraggedRepositoriesSectionHandle>(
                cx.listener(Self::resize_repositories_section),
            )
            .on_drop::<DraggedRepositoriesSectionHandle>(cx.listener(|this, _, _, cx| {
                this.end_repositories_section_resize(cx);
            }))
            .on_drag_move::<DraggedCommitsSectionHandle>(cx.listener(Self::resize_commits_section))
            .on_drop::<DraggedCommitsSectionHandle>(cx.listener(|this, _, _, cx| {
                this.end_commits_section_resize(cx);
            }))
            .on_drag_move::<DraggedGraphSectionHandle>(cx.listener(Self::resize_graph_section))
            .on_drop::<DraggedGraphSectionHandle>(cx.listener(|this, _, _, cx| {
                this.end_graph_section_resize(cx);
            }))
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().colors().panel_background)
            .child(
                v_flex()
                    .size_full()
                    .child(self.render_title_row(window, cx))
                    .child(self.render_repositories_section(cx))
                    // Outside the Changes section: folding that must not hide
                    // the way out of a stopped rebase.
                    .children(self.render_paused_operation(cx))
                    .child(
                        PanelSection::new(
                            "git-panel-changes-section",
                            t("Changes"),
                            changes_expanded,
                        )
                        .fills_height()
                        .badge(self.changes_count)
                        .on_badge_click(
                            {
                                let focus_handle = self.focus_handle.clone();
                                move |_, cx| {
                                    Tooltip::for_action_in(t("Open Diff"), &Diff, &focus_handle, cx)
                                }
                            },
                            |_, _, cx| {
                                cx.defer(|cx| cx.dispatch_action(&Diff));
                            },
                        )
                        .on_toggle(cx.listener(|this, _, _, cx| {
                            this.toggle_section(PanelSectionKind::Changes, cx);
                        }))
                        .actions(self.render_changes_section_actions(cx))
                        // Building this while the section is folded would only feed the
                        // section elements it then throws away.
                        .when(changes_expanded, |section| {
                            section
                                .children(self.render_agent_fixes(cx))
                                .children(self.render_commit_box(window, cx))
                                .map(|section| match self.active_repository.clone() {
                                    Some(repo) if has_entries => section.child(
                                        self.render_entries(has_write_access, repo, window, cx)
                                            .into_any_element(),
                                    ),
                                    Some(_) => section
                                        .child(self.render_empty_state(cx).into_any_element()),
                                    // With no repository at all, the Repositories section
                                    // already says so; adding "No changes to commit" below it
                                    // would only contradict that.
                                    None => section,
                                })
                        }),
                    )
                    // The Graph and Commits handles sit on those sections' top edges and assume
                    // whatever is above them takes up the spare height. With Changes folded
                    // nothing does, so the edge would stay put while the section shrank under a
                    // pointer moving the other way; the spacer stands in for Changes.
                    .when(!changes_expanded && has_top_edge_handle, |this| {
                        this.child(div().flex_1().min_h_0())
                    })
                    .child(self.render_graph_section(window, cx))
                    .child(self.render_commits_section(cx))
                    .into_any_element(),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl Focusable for GitPanel {
    fn focus_handle(&self, _cx: &App) -> gpui::FocusHandle {
        // This used to hand the commit editor the focus whenever the entry list was empty, which
        // made sense while the empty state filled the panel and the commit box sat at the very
        // bottom. The commit box is now always on screen at the top, so an empty list says
        // nothing about where the user wants to be.
        //
        // Always taking the panel's own handle keeps the `GitPanel` key context active, so every
        // panel action — commit, stage, navigate — is reachable by keybinding the moment the
        // panel opens, and `FocusEditor` is one keystroke away. Returning the editor's handle
        // would narrow the context to `CommitEditor` and disable the list actions until the user
        // focused back out.
        self.focus_handle.clone()
    }
}

impl EventEmitter<Event> for GitPanel {}

impl EventEmitter<PanelEvent> for GitPanel {}

pub(crate) struct GitPanelAddon {
    pub(crate) workspace: WeakEntity<Workspace>,
}

impl editor::Addon for GitPanelAddon {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }

    fn render_buffer_header_controls(
        &self,
        _excerpt_info: &ExcerptBoundaryInfo,
        buffer: &language::BufferSnapshot,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let file = buffer.file()?;
        let git_panel = self.workspace.upgrade()?.read(cx).panel::<GitPanel>(cx)?;

        git_panel
            .read(cx)
            .render_buffer_header_controls(&git_panel, file, window, cx)
    }
}

impl Panel for GitPanel {
    fn persistent_name() -> &'static str {
        "GitPanel"
    }

    fn panel_key() -> &'static str {
        GIT_PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        GitPanelSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.git_panel.get_or_insert_default().dock = Some(position.into())
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        GitPanelSettings::get_global(cx).default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<ui::IconName> {
        Some(ui::IconName::GitBranch).filter(|_| GitPanelSettings::get_global(cx).button)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some(t("Git Panel"))
    }

    fn icon_label(&self, _: &Window, cx: &App) -> Option<String> {
        if !GitPanelSettings::get_global(cx).show_count_badge {
            return None;
        }
        let total = self.changes_count;
        (total > 0).then(|| total.to_string())
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, cx: &App) -> bool {
        GitPanelSettings::get_global(cx).starts_open
    }

    fn activation_priority(&self) -> u32 {
        4
    }

    fn is_zoomed(&self, _: &Window, _: &App) -> bool {
        self.zoomed
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.zoomed = zoomed;
        cx.notify();
    }
}

impl PanelHeader for GitPanel {}

pub(crate) fn panel_editor_style(monospace: bool, window: &Window, cx: &App) -> EditorStyle {
    let settings = ThemeSettings::get_global(cx);

    let font_size = TextSize::Small.rems(cx).to_pixels(window.rem_size());

    let (font_family, font_fallbacks, font_features, font_weight, line_height) = if monospace {
        (
            settings.buffer_font.family.clone(),
            settings.buffer_font.fallbacks.clone(),
            settings.buffer_font.features.clone(),
            settings.buffer_font.weight,
            font_size * settings.buffer_line_height.value(),
        )
    } else {
        (
            settings.ui_font.family.clone(),
            settings.ui_font.fallbacks.clone(),
            settings.ui_font.features.clone(),
            settings.ui_font.weight,
            window.line_height(),
        )
    };

    EditorStyle {
        background: cx.theme().colors().editor_background,
        local_player: cx.theme().players().local(),
        text: TextStyle {
            color: cx.theme().colors().text,
            font_family,
            font_fallbacks,
            font_features,
            font_size: TextSize::Small.rems(cx).into(),
            font_weight,
            line_height: line_height.into(),
            ..Default::default()
        },
        syntax: cx.theme().syntax().clone(),
        ..Default::default()
    }
}

struct GitPanelMessageTooltip {
    commit_tooltip: Option<Entity<CommitTooltip>>,
}

impl GitPanelMessageTooltip {
    fn new(
        git_panel: Entity<GitPanel>,
        sha: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let remote_url = repository.read(cx).default_remote_url();
        cx.new(|cx| {
            cx.spawn_in(window, async move |this, cx| {
                let (details, workspace) = git_panel.update(cx, |git_panel, cx| {
                    (
                        git_panel.load_commit_details(sha.to_string(), cx),
                        git_panel.workspace.clone(),
                    )
                });
                let details = details.await?;
                let provider_registry = cx
                    .update(|_, app| GitHostingProviderRegistry::default_global(app))
                    .ok();

                let commit_details = crate::commit_tooltip::CommitDetails {
                    sha: details.sha.clone(),
                    author_name: details.author_name.clone(),
                    author_email: details.author_email.clone(),
                    commit_time: OffsetDateTime::from_unix_timestamp(details.commit_timestamp)?,
                    message: Some(ParsedCommitMessage::parse(
                        details.sha.to_string(),
                        details.message.to_string(),
                        remote_url.as_deref(),
                        provider_registry,
                    )),
                };

                this.update(cx, |this: &mut GitPanelMessageTooltip, cx| {
                    this.commit_tooltip = Some(cx.new(move |cx| {
                        CommitTooltip::new(commit_details, repository, workspace, cx)
                    }));
                    cx.notify();
                })
            })
            .detach();

            Self {
                commit_tooltip: None,
            }
        })
    }
}

impl Render for GitPanelMessageTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(commit_tooltip) = &self.commit_tooltip {
            commit_tooltip.clone().into_any_element()
        } else {
            gpui::Empty.into_any_element()
        }
    }
}

/// One row of the `Repositories` section: the repository's name, its branch selector, and — on the
/// active row only — the remote button.
///
/// The branch selector is per-row because `branch_picker::popover` takes the repository it should
/// act on. The remote button is not: `git::Fetch`, `git::Push` and `git::Pull` are dispatched
/// globally and resolve against the *active* repository, so putting one on an inactive row would
/// fetch the wrong repository. Clicking the row activates it, which is what makes it appear.
#[derive(IntoElement, RegisterComponent)]
pub struct RepositoryRow {
    active_repository: SharedString,
    branch: Option<Branch>,
    head_commit: Option<CommitDetails>,
    repo: Option<Entity<Repository>>,
    is_active: bool,

    // Getting a GitPanel in previews will be difficult.
    //
    // For now just take an option here, and we won't bind handlers to buttons in previews.
    git_panel: Option<Entity<GitPanel>>,
}

impl RepositoryRow {
    pub fn new(
        active_repository: SharedString,
        branch: Option<Branch>,
        head_commit: Option<CommitDetails>,
        repo: Entity<Repository>,
        is_active: bool,
        git_panel: Option<Entity<GitPanel>>,
    ) -> Self {
        Self {
            active_repository,
            branch,
            head_commit,
            repo: Some(repo),
            is_active,
            git_panel,
        }
    }

    /// Previews have no repository to switch to, so they render as the active row.
    pub fn new_preview(active_repository: SharedString, branch: Option<Branch>) -> Self {
        Self {
            active_repository,
            branch,
            head_commit: None,
            repo: None,
            is_active: true,
            git_panel: None,
        }
    }
}

impl RenderOnce for RepositoryRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let workspace = self
            .git_panel
            .as_ref()
            .map(|panel| panel.read(cx).workspace.clone());

        let is_active = self.is_active;
        let repo_id = self.repo.as_ref().map(|repo| repo.read(cx).id);
        let activate = self.repo.clone().filter(|_| !is_active);

        const MAX_BRANCH_LEN: usize = 16;
        const MAX_REPO_LEN: usize = 16;
        const LABEL_CHARACTER_BUDGET: usize = MAX_BRANCH_LEN + MAX_REPO_LEN;
        const MAX_SHORT_SHA_LEN: usize = 8;
        let branch_name = self
            .branch
            .as_ref()
            .map(|branch| branch.name().to_owned())
            .or_else(|| {
                self.head_commit.as_ref().map(|commit| {
                    commit
                        .sha
                        .chars()
                        .take(MAX_SHORT_SHA_LEN)
                        .collect::<String>()
                })
            })
            .unwrap_or_else(|| t(" (no branch)").to_owned());
        let show_separator = self.branch.is_some() || self.head_commit.is_some();

        let active_repo_name = self.active_repository.clone();

        let branch_actual_len = branch_name.len();
        let repo_actual_len = active_repo_name.len();

        // ideally, show the whole branch and repo names but
        // when we can't, use a budget to allocate space between the two
        let (repo_display_len, branch_display_len) =
            if branch_actual_len + repo_actual_len <= LABEL_CHARACTER_BUDGET {
                (repo_actual_len, branch_actual_len)
            } else if branch_actual_len <= MAX_BRANCH_LEN {
                let repo_space = (LABEL_CHARACTER_BUDGET - branch_actual_len).min(MAX_REPO_LEN);
                (repo_space, branch_actual_len)
            } else if repo_actual_len <= MAX_REPO_LEN {
                let branch_space = (LABEL_CHARACTER_BUDGET - repo_actual_len).min(MAX_BRANCH_LEN);
                (repo_actual_len, branch_space)
            } else {
                (MAX_REPO_LEN, MAX_BRANCH_LEN)
            };

        let truncated_repo_name = if repo_actual_len <= repo_display_len {
            active_repo_name.to_string()
        } else {
            util::truncate_and_trailoff(active_repo_name.trim_ascii(), repo_display_len)
        };

        let truncated_branch_name = if branch_actual_len <= branch_display_len {
            branch_name
        } else {
            util::truncate_and_trailoff(branch_name.trim_ascii(), branch_display_len)
        };

        // The row itself switches repositories now, so the name is a plain label rather than the
        // popover trigger it was when a single row stood for "the active repository".
        let repo_label = Label::new(truncated_repo_name)
            .size(LabelSize::Small)
            .color(if is_active {
                Color::Default
            } else {
                Color::Muted
            })
            .single_line();

        let branch_selector_button = Button::new("branch-selector", truncated_branch_name)
            .size(ButtonSize::None)
            .label_size(LabelSize::Small)
            .truncate(true)
            .on_click(|_, window, cx| {
                window.dispatch_action(zode_actions::git::Switch.boxed_clone(), cx);
            });

        let branch_selector = PopoverMenu::new("popover-button")
            .menu({
                // Scoped to this row's repository, not the active one.
                let repo = self.repo.clone();
                move |window, cx| {
                    let workspace = workspace.clone()?;
                    Some(branch_picker::popover(
                        workspace,
                        false,
                        repo.clone(),
                        window,
                        cx,
                    ))
                }
            })
            .trigger_with_tooltip(
                branch_selector_button,
                Tooltip::for_action_title(t("Switch Branch"), &zode_actions::git::Switch),
            )
            .anchor(Anchor::BottomLeft)
            .offset(gpui::Point {
                x: px(0.0),
                y: px(-2.0),
            });

        h_flex()
            .id(("repository-row", repo_id.map_or(0, |id| id.0)))
            .h(REPOSITORY_ROW_HEIGHT)
            .w_full()
            .pl(px(REPOSITORY_CARD_PADDING_LEFT))
            .pr_2()
            .justify_between()
            .gap_1()
            .rounded(px(REPOSITORY_CARD_RADIUS))
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            .when_some(activate, |this, repo| {
                this.cursor_pointer()
                    .hover(|this| this.bg(cx.theme().colors().ghost_element_hover))
                    .tooltip(Tooltip::text(t("Switch Active Repository")))
                    .on_click(move |_, _, cx| {
                        // The same path the repository picker takes.
                        repo.update(cx, |repo, cx| repo.set_as_active_repository(cx));
                    })
            })
            .child(
                h_flex()
                    .flex_1()
                    .overflow_hidden()
                    .gap_px()
                    .child(Icon::new(IconName::GitBranch).size(IconSize::Small).color(
                        if is_active {
                            Color::Default
                        } else {
                            Color::Muted
                        },
                    ))
                    .child(repo_label)
                    .when(show_separator, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().colors().icon_muted.opacity(0.5))
                                .child("/"),
                        )
                    })
                    .child(branch_selector),
            )
            .children(self.git_panel.filter(|_| is_active).and_then(|git_panel| {
                git_panel.update(cx, |git_panel, cx| git_panel.render_remote_button(cx))
            }))
    }
}

impl Component for RepositoryRow {
    fn scope() -> ComponentScope {
        ComponentScope::VersionControl
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> Option<AnyElement> {
        let unknown_upstream = None;
        let no_remote_upstream = Some(UpstreamTracking::Gone);
        let ahead_of_upstream = Some(
            UpstreamTrackingStatus {
                ahead: 2,
                behind: 0,
            }
            .into(),
        );
        let behind_upstream = Some(
            UpstreamTrackingStatus {
                ahead: 0,
                behind: 2,
            }
            .into(),
        );
        let ahead_and_behind_upstream = Some(
            UpstreamTrackingStatus {
                ahead: 3,
                behind: 1,
            }
            .into(),
        );

        let not_ahead_or_behind_upstream = Some(
            UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            }
            .into(),
        );

        fn branch(upstream: Option<UpstreamTracking>) -> Branch {
            Branch {
                is_head: true,
                ref_name: "some-branch".into(),
                upstream: upstream.map(|tracking| Upstream {
                    ref_name: "origin/some-branch".into(),
                    tracking,
                }),
                most_recent_commit: Some(CommitSummary {
                    sha: "abc123".into(),
                    subject: "Modify stuff".into(),
                    commit_timestamp: 1710932954,
                    author_name: "John Doe".into(),
                    has_parent: true,
                }),
            }
        }

        fn custom(branch_name: &str, upstream: Option<UpstreamTracking>) -> Branch {
            Branch {
                is_head: true,
                ref_name: branch_name.to_string().into(),
                upstream: upstream.map(|tracking| Upstream {
                    ref_name: format!("zed/{}", branch_name).into(),
                    tracking,
                }),
                most_recent_commit: Some(CommitSummary {
                    sha: "abc123".into(),
                    subject: "Modify stuff".into(),
                    commit_timestamp: 1710932954,
                    author_name: "John Doe".into(),
                    has_parent: true,
                }),
            }
        }

        fn active_repository(id: usize) -> SharedString {
            format!("repo-{}", id).into()
        }

        let example_width = px(340.);
        Some(
            v_flex()
                .gap_6()
                .w_full()
                .flex_none()
                .children(vec![
                    example_group_with_title(
                        "Action Button States",
                        vec![
                            single_example(
                                "No Branch",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(active_repository(1), None))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Remote status unknown",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        active_repository(2),
                                        Some(branch(unknown_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "No Remote Upstream",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        active_repository(3),
                                        Some(branch(no_remote_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Not Ahead or Behind",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        active_repository(4),
                                        Some(branch(not_ahead_or_behind_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Behind remote",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        active_repository(5),
                                        Some(branch(behind_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Ahead of remote",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        active_repository(6),
                                        Some(branch(ahead_of_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Ahead and behind remote",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        active_repository(7),
                                        Some(branch(ahead_and_behind_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                        ],
                    )
                    .grow()
                    .vertical(),
                ])
                .children(vec![
                    example_group_with_title(
                        "Labels",
                        vec![
                            single_example(
                                "Short Branch & Repo",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        SharedString::from("zed"),
                                        Some(custom("main", behind_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Long Branch",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        SharedString::from("zed"),
                                        Some(custom(
                                            "redesign-and-update-git-ui-list-entry-style",
                                            behind_upstream,
                                        )),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Long Repo",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        SharedString::from("zed-industries-community-examples"),
                                        Some(custom("gpui", ahead_of_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Long Repo & Branch",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        SharedString::from("zed-industries-community-examples"),
                                        Some(custom(
                                            "redesign-and-update-git-ui-list-entry-style",
                                            behind_upstream,
                                        )),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Uppercase Repo",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        SharedString::from("LICENSES"),
                                        Some(custom("main", ahead_of_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Uppercase Branch",
                                div()
                                    .w(example_width)
                                    .overflow_hidden()
                                    .child(RepositoryRow::new_preview(
                                        SharedString::from("zed"),
                                        Some(custom("update-README", behind_upstream)),
                                    ))
                                    .into_any_element(),
                            ),
                        ],
                    )
                    .grow()
                    .vertical(),
                ])
                .into_any_element(),
        )
    }
}

pub(crate) fn open_output(
    operation: impl Into<SharedString>,
    header: String,
    workspace: &mut Workspace,
    output: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let operation = operation.into();

    let mut handler = GitOutputHandler::default();
    let mut processor = ansi::Processor::<ansi::StdSyncHandler>::default();
    processor.advance(&mut handler, output.as_bytes());
    let text = format!("{header}\n\n{}", handler.output);
    let highlights = remote_output::output_highlights(&text);

    let buffer = cx.new(|cx| Buffer::local(text.as_str(), cx));
    buffer.update(cx, |buffer, cx| {
        buffer.set_capability(language::Capability::ReadOnly, cx);
    });
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_buffer(buffer, None, window, cx);
        editor.buffer().update(cx, |buffer, cx| {
            buffer.set_title(tr!("Output from git {operation}", operation), cx);
        });
        editor.set_read_only(true);

        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        for (index, tone) in [
            remote_output::OutputTone::Command,
            remote_output::OutputTone::Muted,
            remote_output::OutputTone::Success,
            remote_output::OutputTone::Failure,
            remote_output::OutputTone::Link,
            remote_output::OutputTone::Hash,
            remote_output::OutputTone::Ref,
        ]
        .into_iter()
        .enumerate()
        {
            let color = match tone {
                remote_output::OutputTone::Command => colors.text,
                remote_output::OutputTone::Muted => colors.text_muted,
                remote_output::OutputTone::Success | remote_output::OutputTone::Ref => {
                    status.success
                }
                remote_output::OutputTone::Failure => status.error,
                remote_output::OutputTone::Link => colors.text_accent,
                remote_output::OutputTone::Hash => status.warning,
            };
            let ranges = highlights
                .iter()
                .filter(|(_, highlight_tone)| *highlight_tone == tone)
                .map(|(range, _)| {
                    snapshot.anchor_after(multi_buffer::MultiBufferOffset(range.start))
                        ..snapshot.anchor_before(multi_buffer::MultiBufferOffset(range.end))
                })
                .collect::<Vec<_>>();
            editor.highlight_text(
                editor::HighlightKey::ConsoleAnsiHighlight(index),
                ranges,
                gpui::HighlightStyle {
                    color: Some(color),
                    ..Default::default()
                },
                cx,
            );
        }
        editor
    });

    workspace.add_item_to_center(Box::new(editor), window, cx);
}

#[derive(Default)]
struct GitOutputHandler {
    output: String,
    line_start: usize,
}

impl ansi::Handler for GitOutputHandler {
    fn input(&mut self, c: char) {
        self.output.push(c);
    }

    fn linefeed(&mut self) {
        self.output.push('\n');
        self.line_start = self.output.len();
    }

    fn carriage_return(&mut self) {
        self.output.truncate(self.line_start);
    }

    fn put_tab(&mut self, count: u16) {
        self.output
            .extend(std::iter::repeat_n('\t', count as usize));
    }
}

pub(crate) fn show_error_toast(
    workspace: Entity<Workspace>,
    action: impl Into<SharedString>,
    e: anyhow::Error,
    cx: &mut App,
) {
    let action = action.into();
    let message = git_error_shown(&e);
    if format_git_error_toast_message(&e)
        .matches(git::repository::REMOTE_CANCELLED_BY_USER)
        .next()
        .is_some()
    { // Hide the cancelled by user message
    } else {
        workspace.update(cx, |workspace, cx| {
            let workspace_weak = cx.weak_entity();
            let toast = StatusToast::new(tr!("git {action} failed", action), cx, |this, _cx| {
                this.icon(
                    Icon::new(IconName::XCircle)
                        .size(IconSize::Small)
                        .color(Color::Error),
                )
                .action(t("View Log"), move |window, cx| {
                    let message = message.clone();
                    let action = action.clone();
                    let header = remote_output::output_header(
                        &action,
                        None,
                        &RemoteCommandOutput::default(),
                    );
                    workspace_weak
                        .update(cx, move |workspace, cx| {
                            open_output(action, header, workspace, &message, window, cx)
                        })
                        .ok();
                })
            });
            workspace.toggle_status_toast(toast, cx)
        });
    }
}

fn rpc_error_raw_message_from_chain(error: &anyhow::Error) -> Option<&str> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RpcError>().map(RpcError::raw_message))
}

pub fn format_git_error_toast_message(error: &anyhow::Error) -> String {
    if let Some(message) = rpc_error_raw_message_from_chain(error) {
        message.trim().to_string()
    } else {
        error.to_string().trim().to_string()
    }
}

/// [`format_git_error_toast_message`] in the language of the interface.
pub fn git_error_shown(error: &anyhow::Error) -> String {
    if rpc_error_raw_message_from_chain(error).is_some() {
        format_git_error_toast_message(error)
    } else {
        i18n::Message::top_of(error).shown().trim().to_string()
    }
}

#[cfg(test)]
mod tests;

/// The most of a description put in the page's address, before encoding.
/// GitHub refuses addresses much past 8 KB, and encoding can triple a byte.
const PULL_REQUEST_BODY_LIMIT: usize = 2_500;
/// A title is one line; anything past this only lengthens the address.
const PULL_REQUEST_TITLE_LIMIT: usize = 256;

/// `url` with `draft` as the `title` and `body` GitHub's compare page reads.
fn filled_pull_request_url(
    mut url: url::Url,
    draft: &project::commit_message_generation::PullRequestDraft,
) -> url::Url {
    let (title, _) = cut_on_character(&draft.title, PULL_REQUEST_TITLE_LIMIT);
    let (body, cut) = cut_on_character(&draft.body, PULL_REQUEST_BODY_LIMIT);
    let body = if cut {
        format!("{body}\n\n…")
    } else {
        body.to_string()
    };
    url.query_pairs_mut()
        .append_pair("expand", "1")
        .append_pair("title", title)
        .append_pair("body", &body);
    url
}

/// `text` within `limit` bytes, cut on a character boundary, and whether it was cut.
fn cut_on_character(text: &str, limit: usize) -> (&str, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod pull_request_url_tests {
    use super::*;
    use project::commit_message_generation::PullRequestDraft;

    #[test]
    fn the_draft_goes_in_the_query_and_a_long_body_is_cut() {
        let base = url::Url::parse("https://github.com/o/r/pull/new/feature%2Fx").unwrap();
        let url = filled_pull_request_url(
            base.clone(),
            &PullRequestDraft {
                title: "Add login & tests".into(),
                body: "- one\n- two".into(),
            },
        );
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(url.path(), "/o/r/pull/new/feature%2Fx");
        assert_eq!(
            pairs,
            [
                ("expand".into(), "1".into()),
                ("title".into(), "Add login & tests".into()),
                ("body".into(), "- one\n- two".into()),
            ]
        );

        let long = filled_pull_request_url(
            base,
            &PullRequestDraft {
                title: "T".into(),
                body: "é".repeat(PULL_REQUEST_BODY_LIMIT),
            },
        );
        let body = long
            .query_pairs()
            .find(|(key, _)| key == "body")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        assert!(body.ends_with("\n\n…"));
        assert!(body.len() <= PULL_REQUEST_BODY_LIMIT + 5);
    }

    #[test]
    fn a_long_title_is_cut_on_a_character() {
        let base = url::Url::parse("https://github.com/o/r/pull/new/x").unwrap();
        let url = filled_pull_request_url(
            base,
            &PullRequestDraft {
                title: "é".repeat(PULL_REQUEST_TITLE_LIMIT),
                body: String::new(),
            },
        );
        let title = url
            .query_pairs()
            .find(|(key, _)| key == "title")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        assert!(title.len() <= PULL_REQUEST_TITLE_LIMIT, "{}", title.len());
        assert!(title.starts_with('é') && title.chars().all(|character| character == 'é'));
    }
}
