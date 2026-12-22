//! Reading the repositories out of the git store.
//!
//! Nothing here runs a git command. `RepositorySnapshot` already carries
//! `branch_list`, `linked_worktrees`, `stash_entries` and the current `branch`,
//! and the store keeps them current and announces every change. The panel is a
//! pure reader on top of that -- which is why a closed panel costs nothing at
//! all, and why two panels open at once do not double the git work.

use collections::HashSet;
use gpui::{App, Context, Entity, EntityId, SharedString, Subscription};
use project::git_store::{GitStore, GitStoreEvent, RepositoryEvent};

use crate::branch_panel::panel::BranchPanel;
use std::path::Path;
use std::sync::Arc;

use crate::branch_panel::tree::{AgentEntry, RepoData, SessionDetails};
use crate::branch_service::process_branches;
use workspace::Workspace;

/// The repository events that can change what the tree shows.
///
/// `StatusesChanged` is deliberately absent: it fires on every keystroke that
/// dirties a file and says nothing about branches, so reacting to it would
/// rebuild the tree continuously while the user types.
fn event_changes_the_tree(event: &RepositoryEvent) -> bool {
    matches!(
        event,
        RepositoryEvent::BranchListChanged
            | RepositoryEvent::HeadChanged
            | RepositoryEvent::StashEntriesChanged
            | RepositoryEvent::GitWorktreeListChanged
    )
}

impl BranchPanel {
    pub(crate) fn git_store(&self, cx: &App) -> Option<Entity<GitStore>> {
        let workspace = self.workspace.upgrade()?;
        Some(workspace.read(cx).project().read(cx).git_store().clone())
    }

    /// Subscribes to the one event stream that matters. Held in the panel's own
    /// `_subscriptions`, so it dies with the panel rather than firing into a
    /// dropped handle forever after.
    pub(crate) fn observe_git_store(
        cx: &mut Context<Self>,
        store: &Entity<GitStore>,
    ) -> Subscription {
        cx.subscribe(store, |panel, _, event, cx| match event {
            GitStoreEvent::RepositoryUpdated(_, repository_event, _) => {
                if event_changes_the_tree(repository_event) {
                    panel.mark_stale(cx);
                }
            }
            GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_) => {
                panel.mark_stale(cx);
            }
            _ => {}
        })
    }

    /// Marks the tree stale when an agent tab opens or closes, and asks the
    /// session index to re-read disk when one closes.
    ///
    /// Without this the panel only learned about agents when something *else*
    /// rebuilt it -- a git event, or switching checkouts, which builds a whole
    /// new panel. So pressing New Agent on the rail or in the editor added
    /// nothing visible, and the list only caught up once you switched away and
    /// back. That is not a refresh; that is a new panel.
    ///
    /// "That is a new panel" turned out to be the diagnosis of a second defect
    /// as well, not just an aside: the new panel used to read a record keyed to
    /// the workspace it was built in, so every switch found a different one and
    /// every agent list came back shut. `CheckoutViewState` is keyed by path
    /// instead, so the second panel reads what the first wrote.
    ///
    /// `ItemRemoved` carries only an id, so the panel remembers which ids are
    /// agent tabs (`agent_tabs`, seeded in `new` and kept by `ItemAdded`) and
    /// treats a removal of one of them as news. It must not be inferred from
    /// the rows: those are rebuilt only when the panel is drawn, so a tab
    /// opened and closed between two draws is not in them, and the close would
    /// go unnoticed.
    ///
    /// The finished session's transcript lands on disk the moment the tab
    /// closes, but the process-global index is only as fresh as its last sweep
    /// and may still be missing it; without the refresh, its row would not
    /// appear until something unrelated happened to trigger a sweep.
    pub(crate) fn observe_agent_tabs(
        cx: &mut Context<Self>,
        workspace: &Entity<Workspace>,
    ) -> Subscription {
        cx.subscribe(workspace, |panel, workspace, event, cx| match event {
            workspace::Event::ItemAdded { item } => {
                if item.downcast::<agent_ui::AgentView>().is_some() {
                    panel.agent_tabs.insert(item.item_id());
                    panel.mark_stale(cx);
                }
            }
            workspace::Event::ItemRemoved { item_id } => {
                // Moving a tab to another pane removes it from one and adds it
                // to the other, and both events are delivered once the move has
                // finished -- so a tab that is still somewhere in the workspace
                // was moved, not closed.
                if !panel.agent_tabs.contains(item_id) {
                    return;
                }
                let moved = workspace
                    .read(cx)
                    .items(cx)
                    .any(|item| item.item_id() == *item_id);
                if moved {
                    return;
                }
                if panel.agent_tabs.remove(item_id) {
                    panel.mark_stale(cx);
                    panel.refresh_sessions_after_close(cx);
                }
            }
            _ => {}
        })
    }

    /// Marks the tree stale when an agent tab opens, closes or follows a new
    /// session in *any* workspace, since the rows show every tab in the
    /// process and only a tab of this workspace announces itself on it.
    ///
    /// A tab that closed elsewhere is noticed by its id leaving the process-wide
    /// list, which is also what asks the index to re-read disk for it: the
    /// workspace's own `ItemRemoved` never fires for a tab it does not hold.
    pub(crate) fn observe_all_agent_tabs(cx: &mut Context<Self>) -> Subscription {
        agent_ui::observe_tabs(cx, |panel, cx| {
            let alive: collections::HashSet<EntityId> = agent_ui::all_agent_tabs(cx)
                .iter()
                .map(|view| view.entity_id())
                .collect();
            let before = panel.agent_tabs.len();
            panel.agent_tabs.retain(|id| alive.contains(id));
            let closed = panel.agent_tabs.len() != before;
            panel.agent_tabs.extend(alive);
            panel.mark_stale(cx);
            if closed {
                panel.refresh_sessions_after_close(cx);
            }
        })
    }

    /// The agent tabs already open when the panel is built, in any workspace,
    /// which no `ItemAdded` will ever announce. A tab of another workspace that
    /// is missing here would close without the index being asked to re-read.
    pub(crate) fn seed_agent_tabs(cx: &App) -> collections::HashSet<EntityId> {
        agent_ui::all_agent_tabs(cx)
            .iter()
            .map(|view| view.entity_id())
            .collect()
    }

    /// Asks the index to re-read disk for a closed agent tab.
    fn refresh_sessions_after_close(&mut self, cx: &mut Context<Self>) {
        // The store the panel already holds, else this project's if somebody
        // created it: another workspace's panel may be waiting on it even
        // though this one was never drawn. `try_for_project`, not
        // `for_project` -- a tab closing must not bring a store into existence.
        let Some(store) = self.session_store.clone().or_else(|| {
            let workspace = self.workspace.upgrade()?;
            agent_ui::SessionStore::try_for_project(workspace.read(cx).project(), cx)
        }) else {
            return;
        };
        // `SessionStore::refresh` coalesces a call that arrives mid-sweep into
        // one more sweep rather than queuing it, so closing several agent tabs
        // at once still costs at most two.
        store.update(cx, |store, cx| store.refresh(cx));
    }

    /// Re-reads every repository snapshot into the shape the tree wants.
    ///
    /// Cheap by construction -- it clones already-materialised `Arc`s and runs
    /// the branch list through the same folding the picker uses. Called only
    /// when the panel is visible and something actually changed.
    pub(crate) fn collect_repos(&self, cx: &App) -> Vec<RepoData> {
        let Some(store) = self.git_store(cx) else {
            return Vec::new();
        };

        // Snapshotted before the closure below rather than read from
        // `checkout_state` inside it: the closure already borrows `self`
        // (through `self.agents_by_checkout`), and pulling the entity read out
        // to a local here is what the phase's borrow-shape note asks for.
        let pinned = self.pinned(cx);
        let manual_order = self.manual_order(cx);

        let mut repos: Vec<RepoData> = store
            .read(cx)
            .repositories()
            .values()
            .map(|repo| {
                let repo = repo.read(cx);
                let checkouts = crate::branch_panel::tree::order_checkouts(
                    crate::branch_panel::tree::all_checkouts(
                        repo.work_directory_abs_path.as_ref(),
                        repo.branch.as_ref(),
                        repo.head_commit.as_ref().map(|commit| commit.sha.clone()),
                        &repo.linked_worktrees,
                    ),
                    &pinned,
                    &manual_order,
                );
                let branches = process_branches(&repo.branch_list);
                let mut local_branches = branches_to_switch_to(&branches, &checkouts);
                // Pinned first, the rest keeping their order (`sort_by_key` is stable).
                local_branches.sort_by_key(|branch| {
                    !pinned.contains(&crate::branch_panel::branch_menu::branch_pin_key(
                        &repo.original_repo_abs_path,
                        branch.name(),
                    ))
                });
                let (agents, branch_agents) =
                    self.agents_by_checkout(&checkouts, &local_branches, cx);
                RepoData {
                    id: repo.id,
                    path: repo.work_directory_abs_path.clone(),
                    anchor: repo.original_repo_abs_path.clone(),
                    name: repo_name(repo.work_directory_abs_path.as_ref()),
                    current_branch: repo
                        .branch
                        .as_ref()
                        .map(|branch| SharedString::from(branch.name().to_string())),
                    branches,
                    local_branches,
                    branch_agents,
                    worktrees: std::sync::Arc::from(checkouts),
                    agents,
                }
            })
            .collect();

        self.leave_out_repeated(&mut repos, cx);
        // Stable order, or the tree reshuffles itself on every rebuild: the
        // store hands back a HashMap, whose iteration order is arbitrary.
        repos.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.0.cmp(&b.id.0)));
        repos
    }

    /// Each repository lists all of its checkouts, so another checkout of one
    /// that is there adds nothing but the same cards again. That is what the
    /// worktrees in a folder of the project are, unless they are open as
    /// folders of their own.
    fn leave_out_repeated(&self, repos: &mut Vec<RepoData>, cx: &App) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let folders = workspace.read(cx).root_paths(cx);
        let has_folder = |repo: &RepoData| {
            let mut folders = folders.iter();
            folders.any(|folder| folder.starts_with(&repo.path))
        };
        repos.sort_by_key(|repo| {
            (
                !has_folder(repo),
                repo.path != repo.anchor,
                repo.path.clone(),
            )
        });
        let mut listed = HashSet::default();
        repos.retain(|repo| listed.insert(repo.anchor.clone()) || has_folder(repo));
    }
}

impl BranchPanel {
    /// Which agents belong to which checkout.
    ///
    /// Keyed by the worktree's own path, which is what a checkout actually is:
    /// a worktree created here starts detached and has no branch name, and two
    /// repositories can both have a `main`.
    ///
    /// Two sources, gathered once per rebuild so `build_rows` stays pure:
    ///
    /// - **Open**: every agent tab in the process, whichever window holds it.
    ///   Each belongs to the checkout its own workspace has open, so opening
    ///   one from the editor's New Agent button lands under the checkout you
    ///   are in -- from the moment it opens, not from the moment its CLI
    ///   answers -- and a tab running in another worktree shows under that one. Whether it is working is
    ///   the mark's business, not this list's.
    /// - **Finished**: from the shared session index, under the innermost
    ///   checkout holding the directory each one ran in -- unless it recorded
    ///   one of `local_branches`, which no checkout has out any more: then it
    ///   goes under that branch, the second map.
    fn agents_by_checkout(
        &self,
        worktrees: &[git::repository::Worktree],
        local_branches: &[git::repository::Branch],
        cx: &App,
    ) -> (
        collections::HashMap<Arc<Path>, Arc<[AgentEntry]>>,
        collections::HashMap<SharedString, Arc<[AgentEntry]>>,
    ) {
        let mut by_path: collections::HashMap<Arc<Path>, Vec<AgentEntry>> = Default::default();
        let index = self
            .session_store
            .as_ref()
            .map(|store| store.read(cx).index().clone());
        // Sessions an open tab is already showing. Their transcripts are on
        // disk and the index finds them, so without this the same session is
        // listed twice -- once as the tab you are looking at, once as a
        // finished one you could resume into a second copy of itself.
        let mut open_sessions: collections::HashSet<String> = Default::default();

        // This workspace's own tabs first, in pane order, then everyone else's:
        // the order the rows have always had for the tabs you are looking at.
        let mut tabs: Vec<Entity<agent_ui::AgentView>> = Vec::new();
        let mut seen: collections::HashSet<EntityId> = Default::default();
        if let Some(workspace) = self.workspace.upgrade() {
            for view in workspace.read(cx).items_of_type::<agent_ui::AgentView>(cx) {
                if seen.insert(view.entity_id()) {
                    tabs.push(view);
                }
            }
        }
        for view in agent_ui::all_agent_tabs(cx) {
            if seen.insert(view.entity_id()) {
                tabs.push(view);
            }
        }

        for view in tabs {
            let tab = view.read(cx);
            // The checkout is the one the tab's own workspace stands in: a
            // running agent has no other checkout it could be editing, and a
            // tab in another worktree's workspace is not in this one's.
            let Some(workspace) = tab.workspace().upgrade() else {
                continue;
            };
            let roots = workspace.read(cx).root_paths(cx);
            let Some(here) = checkout_containing(worktrees, &roots) else {
                continue;
            };
            // Only a tab this panel draws hides its session's finished row: a
            // tab of another repository leaves nothing here to stand for it.
            if let Some(id) = tab.session_id() {
                open_sessions.insert(id.to_string());
            }
            by_path
                .entry(Arc::from(here.path.as_path()))
                .or_default()
                .push(AgentEntry::Open {
                    label: tab.tab_label(),
                    agent: tab.agent_id().to_string().into(),
                    view: view.downgrade(),
                    details: open_tab_details(index.as_ref(), tab.session_id()),
                });
        }

        let Some(index) = index else {
            return (finish(by_path), Default::default());
        };
        let branch_names: collections::HashSet<&str> =
            local_branches.iter().map(|branch| branch.name()).collect();
        let mut past_by_branch: collections::HashMap<SharedString, Vec<AgentEntry>> =
            Default::default();

        let names = agent_ui::SessionNames::try_global(cx);
        let names = names.as_ref().map(|names| names.read(cx));
        // Filed by the same rule as an open tab -- the innermost checkout holding
        // the directory -- and not by an exact match on the checkout's path. A
        // workspace opened on a subdirectory of a repository runs its agent
        // there, so the tab is drawn under the checkout and its transcript
        // records the subdirectory; an exact match found no row for it, and the
        // session vanished from the list the moment its tab closed.
        let mut past_by_path: collections::HashMap<Arc<Path>, Vec<AgentEntry>> = Default::default();
        for directory in index.directories() {
            let Some(checkout) = checkout_containing(worktrees, std::slice::from_ref(directory))
            else {
                continue;
            };
            for session in index
                .sessions_for(directory)
                .filter(|session| !open_sessions.contains(session.id.as_ref()))
            {
                let entry = AgentEntry::Past {
                    label: names
                        .and_then(|names| names.name(&session.id).cloned())
                        .unwrap_or_else(|| session.title.clone().into()),
                    agent: session.agent.builtin_agent_id().into(),
                    id: session.id.clone(),
                    updated_at: session.updated_at,
                    details: SessionDetails::from_summary(session),
                };
                match session
                    .branch
                    .as_deref()
                    .filter(|branch| branch_names.contains(branch))
                {
                    Some(branch) => past_by_branch
                        .entry(SharedString::from(branch.to_string()))
                        .or_default()
                        .push(entry),
                    None => past_by_path
                        .entry(Arc::from(checkout.path.as_path()))
                        .or_default()
                        .push(entry),
                }
            }
        }
        for (path, mut past) in past_by_path {
            if past.is_empty() {
                continue;
            }
            // Several directories can feed one checkout, each newest first on
            // its own; the list as a whole has to be too.
            past.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at()));
            by_path.entry(path).or_default().extend(past);
        }
        for past in past_by_branch.values_mut() {
            past.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at()));
        }

        (finish(by_path), finish(past_by_branch))
    }
}

impl BranchPanel {
    /// The agents of this workspace that ran in no checkout of any repository
    /// the panel lists: open tabs of this workspace first, then finished
    /// sessions, newest first.
    ///
    /// A finished session counts only when it ran inside one of this
    /// workspace's folders. The index holds every session on the machine, and
    /// a session from an unrelated project is not "outside a checkout" of this
    /// one -- it is simply not this workspace's.
    pub(crate) fn loose_agents(&self, cx: &App) -> Arc<[AgentEntry]> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Arc::from([]);
        };
        let roots = workspace.read(cx).root_paths(cx);
        let checkouts: Vec<git::repository::Worktree> = self
            .repos
            .iter()
            .flat_map(|repo| repo.worktrees.iter().cloned())
            .collect();
        let in_a_checkout = |paths: &[Arc<Path>]| checkout_containing(&checkouts, paths).is_some();

        let mut entries = Vec::new();
        let index = self
            .session_store
            .as_ref()
            .map(|store| store.read(cx).index().clone());
        // As in `agents_by_checkout`: only a tab drawn here hides its session's
        // finished row, so a session open elsewhere is not lost from this list.
        let mut open_sessions: collections::HashSet<String> = Default::default();
        if !in_a_checkout(&roots) {
            for view in agent_ui::all_agent_tabs(cx) {
                let tab = view.read(cx);
                if tab.workspace().upgrade().as_ref() != Some(&workspace) {
                    continue;
                }
                if let Some(id) = tab.session_id() {
                    open_sessions.insert(id.to_string());
                }
                entries.push(AgentEntry::Open {
                    label: tab.tab_label(),
                    agent: tab.agent_id().to_string().into(),
                    view: view.downgrade(),
                    details: open_tab_details(index.as_ref(), tab.session_id()),
                });
            }
        }

        let Some(index) = index else {
            return Arc::from(entries);
        };
        let names = agent_ui::SessionNames::try_global(cx);
        let names = names.as_ref().map(|names| names.read(cx));
        let mut past = Vec::new();
        for directory in index.directories() {
            let in_this_workspace = roots.iter().any(|root| directory.starts_with(root));
            if !in_this_workspace || in_a_checkout(std::slice::from_ref(directory)) {
                continue;
            }
            past.extend(
                index
                    .sessions_for(directory)
                    .filter(|session| !open_sessions.contains(session.id.as_ref()))
                    .map(|session| AgentEntry::Past {
                        label: names
                            .and_then(|names| names.name(&session.id).cloned())
                            .unwrap_or_else(|| session.title.clone().into()),
                        agent: session.agent.builtin_agent_id().into(),
                        id: session.id.clone(),
                        updated_at: session.updated_at,
                        details: SessionDetails::from_summary(session),
                    }),
            );
        }
        past.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at()));
        entries.extend(past);
        Arc::from(entries)
    }
}

/// The details of the session an open tab runs, when the index knows it.
///
/// Linear in the index, and run once per open tab while the tree is built --
/// never while a row is drawn.
fn open_tab_details(
    index: Option<&Arc<agent_sessions::SessionIndex>>,
    session_id: Option<&str>,
) -> SessionDetails {
    index
        .zip(session_id)
        .and_then(|(index, id)| index.find(id))
        .map(SessionDetails::from_summary)
        .unwrap_or_default()
}

/// The local branches the panel offers to switch to: every one no checkout has
/// out, in `process_branches`' order (most recent first).
///
/// A branch another checkout has out is left off: git refuses to check one
/// branch out twice, and that checkout's own card already stands for it.
pub(crate) fn branches_to_switch_to(
    branches: &[git::repository::Branch],
    checkouts: &[git::repository::Worktree],
) -> Vec<git::repository::Branch> {
    let checked_out: collections::HashSet<&str> = checkouts
        .iter()
        .filter_map(|checkout| checkout.ref_name.as_ref().map(|name| name.as_ref()))
        .collect();
    branches
        .iter()
        .filter(|branch| branch.ref_name.starts_with("refs/heads/"))
        .filter(|branch| !branch.is_head && !checked_out.contains(branch.ref_name.as_ref()))
        .cloned()
        .collect()
}

/// Freezes the gathered lists so a branch row can clone an `Arc` rather than a
/// `Vec` on every rebuild.
fn finish<K: std::hash::Hash + Eq>(
    by_path: collections::HashMap<K, Vec<AgentEntry>>,
) -> collections::HashMap<K, Arc<[AgentEntry]>> {
    by_path
        .into_iter()
        .map(|(path, entries)| (path, Arc::from(entries)))
        .collect()
}

/// The checkout a workspace is standing in: the *innermost* one whose path
/// contains a root of it.
///
/// The deepest match and not the first, because one checkout can live inside
/// another. `git.worktree_directory` is a relative path, so a reader who points
/// it into the repository -- `.claude/worktrees`, say -- gets linked worktrees
/// nested under the main checkout, and every one of their paths then starts
/// with the main checkout's too. `all_checkouts` deliberately lists the main
/// one first (`tree.rs:325`), so taking the first match filed every open agent
/// tab under the main row however deep the worktree it was really running in --
/// and the moment that tab closed, the session came back from the index under
/// its real working directory, on a different row. The agent did not go
/// anywhere; the row it had been drawn on was never its own.
///
/// Ties keep the first, so the answer follows `all_checkouts`' own order rather
/// than the iteration accident of `max_by_key`. A tie needs a multi-root
/// workspace whose roots sit in two equally deep checkouts; there is no better
/// answer for that, only a stable one.
pub(crate) fn checkout_containing<'a>(
    worktrees: &'a [git::repository::Worktree],
    roots: &[Arc<Path>],
) -> Option<&'a git::repository::Worktree> {
    worktrees
        .iter()
        .filter(|worktree| roots.iter().any(|root| root.starts_with(&worktree.path)))
        .reduce(|deepest, worktree| {
            if worktree.path.components().count() > deepest.path.components().count() {
                worktree
            } else {
                deepest
            }
        })
}

/// The directory name is what the user calls the repository; the full path is
/// too long for a 360px panel and its tail is the part that identifies it.
fn repo_name(path: &std::path::Path) -> SharedString {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
        .into()
}

/// Tests for the `ItemRemoved` sweep decision.
///
/// Lives here rather than beside `lifecycle`'s existing agent-tab tests
/// (`lifecycle/tests.rs`) because that file belongs to a phase running
/// concurrently with this one; duplicating its small harness setup keeps this
/// phase's file list to `data.rs` alone. The setup mirrors
/// `lifecycle::tests::panel_over_a_repo` -- a real repository is required so
/// `collect_repos` has a checkout to attribute an open agent tab to.
#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use project::Project;
    use settings::SettingsStore;
    use workspace::dock::Panel as _;
    use workspace::{AppState, Workspace};

    use crate::branch_panel::panel::BranchPanel;

    fn init_test(cx: &mut TestAppContext) -> std::sync::Arc<AppState> {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            // A database of this test's own. Nothing here reads the checkout
            // record today, so without this the tests still pass -- but
            // `AppDatabase::global` falls back to a process-wide static
            // (`db.rs:85-86`), and the record now lives under one un-scoped
            // key, so the first test in this module that ever calls `load`
            // would start sharing a row with every other test in the binary.
            // That failure arrives as a flake, which is the expensive kind to
            // diagnose; one line here is cheaper than the next investigation.
            cx.set_global(db::AppDatabase::test_new());
            let state = AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
            state
        })
    }

    /// A panel over a project that really holds a repository, so an agent tab
    /// opened against it lands under a checkout `collect_repos` finds.
    async fn panel_over_a_repo(
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<BranchPanel>, &mut VisualTestContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            "/repos/zode",
            serde_json::json!({
                ".git": {},
                "src": { "main.rs": "fn main() {}" },
            }),
        )
        .await;
        let project = Project::test(fs.clone(), ["/repos/zode".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        (panel, cx)
    }

    /// Opens an agent tab and rebuilds the panel so its row shows the tab as
    /// open, then returns the tab's item id and pane for the test to close.
    async fn panel_with_one_open_agent_tab(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        gpui::Entity<workspace::Workspace>,
        gpui::Entity<workspace::pane::Pane>,
        gpui::EntityId,
        &mut VisualTestContext,
    ) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        let workspace = panel.read_with(cx, |panel, _| panel.workspace.clone());
        let workspace = workspace.upgrade().expect("workspace still alive");

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.refresh_if_stale(cx);
        });

        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let item_id = pane.read_with(cx, |pane, _| {
            pane.items()
                .next()
                .expect("the agent tab was just opened")
                .item_id()
        });

        (panel, workspace, pane, item_id, cx)
    }

    /// **T12.** Closing an agent tab must ask the index to re-read disk.
    ///
    /// Falsifiable by dropping the refresh from the `ItemRemoved` arm:
    /// `is_scanning()` then stays `false` after the tab closes.
    #[gpui::test]
    async fn closing_an_agent_tab_asks_the_index_to_resweep(cx: &mut TestAppContext) {
        let (panel, _workspace, pane, item_id, cx) = panel_with_one_open_agent_tab(cx).await;

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            let store = panel
                .session_store
                .as_ref()
                .expect("ensure_session_store just created it");
            assert!(
                !store.read(cx).is_scanning(),
                "the initial sweep must have finished settling before the close, \
                 or the assertion below would pass for the wrong reason"
            );
        });

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        // Deliberately not parked yet: the sweep is asynchronous
        // (`SessionStore::refresh` spawns onto the background executor), so
        // the moment to see it *started* is right after the synchronous event
        // dispatch, before the executor has a chance to run it to
        // completion and flip `is_scanning()` back to `false`.
        panel.read_with(cx, |panel, cx| {
            let store = panel
                .session_store
                .as_ref()
                .expect("ensure_session_store already ran");
            assert!(
                store.read(cx).is_scanning(),
                "closing the last open agent tab must ask the session index to resweep"
            );
        });

        cx.run_until_parked();
    }

    /// Dragging a tab to another pane removes it from one and adds it to the
    /// other, so the removal event alone cannot tell a move from a close.
    #[gpui::test]
    async fn moving_an_agent_tab_to_another_pane_is_not_a_close(cx: &mut TestAppContext) {
        let (panel, workspace, source, item_id, cx) = panel_with_one_open_agent_tab(cx).await;
        cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(Vec::new(), cx);
        });
        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();
        let generation_before = panel.read_with(cx, |panel, cx| {
            panel.session_store.as_ref().unwrap().read(cx).generation()
        });

        let destination = workspace.update_in(cx, |workspace, window, cx| {
            workspace.split_pane(source.clone(), workspace::SplitDirection::Right, window, cx)
        });
        cx.update(|window, cx| {
            workspace::move_item(&source, &destination, item_id, 0, true, window, cx);
        });
        panel.read_with(cx, |panel, cx| {
            assert!(
                !panel.session_store.as_ref().unwrap().read(cx).is_scanning(),
                "a move is not a close and must not ask for a sweep"
            );
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, cx| {
            assert_eq!(
                panel.session_store.as_ref().unwrap().read(cx).generation(),
                generation_before,
                "no sweep ran for the move"
            );
            assert!(
                panel.agent_tabs.contains(&item_id),
                "the moved tab is still an open agent tab"
            );
        });
    }

    /// One window can host several workspaces, each with its own panel, and the
    /// session store is shared. A panel that was never drawn has no store of
    /// its own, but the others are still waiting on the global one.
    ///
    /// Run against a single workspace with the global store installed and the
    /// panel undrawn: that is the half of the situation the closing panel owns.
    #[gpui::test]
    async fn an_undrawn_panel_still_refreshes_the_shared_store_on_close(cx: &mut TestAppContext) {
        let written = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (panel, _workspace, pane, item_id, cx) = panel_with_one_open_agent_tab(cx).await;
        let store = cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(
                vec![std::sync::Arc::new(LateTranscript {
                    written: written.clone(),
                    with_older: false,
                    cwd: "/repos/zode",
                })],
                cx,
            )
        });
        let generation_before = store.read_with(cx, |store, _| store.generation());

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        cx.run_until_parked();

        store.read_with(cx, |store, _| {
            assert_eq!(
                store.generation(),
                generation_before + 1,
                "closing an agent tab must refresh the shared store even from an undrawn panel"
            );
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                panel.session_store.is_none(),
                "and still must not hand the panel a store it never asked for"
            );
        });
    }

    /// **T13.** Closing an ordinary file tab must not.
    ///
    /// Falsifiable by sweeping on every `ItemRemoved` instead of only for the
    /// ids recorded as agent tabs: it would then fail here.
    #[gpui::test]
    async fn closing_a_file_tab_does_not_resweep(cx: &mut TestAppContext) {
        let (panel, workspace, _pane, _item_id, cx) = panel_with_one_open_agent_tab(cx).await;

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();

        let generation_before = panel.read_with(cx, |panel, cx| {
            panel
                .session_store
                .as_ref()
                .expect("ensure_session_store already ran")
                .read(cx)
                .generation()
        });

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let file_item_id = workspace.update_in(cx, |workspace, window, cx| {
            let editor = cx.new(|cx| editor::Editor::single_line(window, cx));
            let item_id = editor.entity_id();
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
            item_id
        });
        cx.run_until_parked();

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(file_item_id, true, true, window, cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, cx| {
            let store = panel.session_store.as_ref().unwrap();
            assert!(
                !store.read(cx).is_scanning(),
                "closing a file tab must not cost a sweep"
            );
            assert_eq!(
                store.read(cx).generation(),
                generation_before,
                "no sweep means no new generation either"
            );
        });
    }

    /// **T14.** Closing several agent tabs in one burst costs at most one more
    /// sweep, not one per tab -- `SessionStore::refresh` coalesces a request
    /// that arrives mid-sweep rather than queuing it.
    ///
    /// Falsifiable by calling `refresh` outside the store's own coalescing
    /// (for example, spawning a fresh sweep per closed tab instead of asking
    /// the shared store).
    #[gpui::test]
    async fn closing_several_agent_tabs_at_once_costs_one_more_sweep(cx: &mut TestAppContext) {
        let (panel, workspace, pane, first_item_id, cx) = panel_with_one_open_agent_tab(cx).await;

        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();

        let second_item_id = pane.read_with(cx, |pane, _| {
            pane.items()
                .map(|item| item.item_id())
                .find(|id| *id != first_item_id)
                .expect("a second agent tab was just opened")
        });

        let generation_before = panel.read_with(cx, |panel, cx| {
            panel.session_store.as_ref().unwrap().read(cx).generation()
        });

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(first_item_id, true, true, window, cx);
            pane.remove_item(second_item_id, true, true, window, cx);
        });
        // Both `ItemRemoved` events are dispatched synchronously before this
        // call returns, so `refresh` is asked for twice before the executor
        // gets a turn: the first call starts a sweep, the second finds one
        // already running and only sets `rescan_requested`
        // (`session_store.rs:94-99`). Settling both takes exactly two
        // completed sweeps, not two-per-tab and not one shared with T12's
        // single-tab case.
        cx.run_until_parked();

        panel.read_with(cx, |panel, cx| {
            let store = panel.session_store.as_ref().unwrap();
            assert!(
                !store.read(cx).is_scanning(),
                "both the running sweep and its coalesced re-run must have settled"
            );
            assert_eq!(
                store.read(cx).generation(),
                generation_before + 2,
                "two refresh() calls arriving before the first sweep finishes must still \
                 produce exactly the running sweep plus one coalesced re-run -- not a \
                 sweep per closed tab"
            );
        });
    }

    /// The checkout an open agent tab is filed under, with no window needed.
    ///
    /// Built in `all_checkouts`' own order -- the main checkout first, then the
    /// rest by path (`tree.rs:325`) -- because that order is what made the
    /// first-match version wrong.
    mod checkout_containing {
        use super::super::checkout_containing;
        use std::path::{Path, PathBuf};
        use std::sync::Arc;

        fn worktree(path: &str, is_main: bool) -> git::repository::Worktree {
            git::repository::Worktree {
                path: PathBuf::from(path),
                ref_name: None,
                sha: Default::default(),
                is_main,
                is_bare: false,
                is_prunable: false,
            }
        }

        fn roots(paths: &[&str]) -> Vec<Arc<Path>> {
            paths
                .iter()
                .map(|path| Arc::from(Path::new(path)))
                .collect()
        }

        /// The regression. A worktree kept inside the repository -- what
        /// `git.worktree_directory: ".claude/worktrees"` produces -- has a path
        /// that starts with the main checkout's, and the main checkout is
        /// listed first. Taking the first match filed the agent under the main
        /// row, so closing its tab moved the session to the row it had always
        /// belonged to and it read as having been deleted.
        #[test]
        fn a_nested_worktree_wins_over_the_main_checkout_that_contains_it() {
            let worktrees = [
                worktree("/repos/zode", true),
                worktree("/repos/zode/.claude/worktrees/feature", false),
            ];

            let here = checkout_containing(
                &worktrees,
                &roots(&["/repos/zode/.claude/worktrees/feature"]),
            )
            .expect("a root inside a checkout has a checkout");

            assert_eq!(
                here.path,
                PathBuf::from("/repos/zode/.claude/worktrees/feature"),
                "the innermost checkout containing the root is the one the window is standing in"
            );
        }

        /// The counterweight: standing in the main checkout must still answer
        /// the main checkout, however many worktrees are nested under it.
        #[test]
        fn standing_in_the_main_checkout_still_answers_the_main_checkout() {
            let worktrees = [
                worktree("/repos/zode", true),
                worktree("/repos/zode/.claude/worktrees/feature", false),
            ];

            let here = checkout_containing(&worktrees, &roots(&["/repos/zode"]))
                .expect("a root inside a checkout has a checkout");

            assert_eq!(here.path, PathBuf::from("/repos/zode"));
        }

        /// A sibling worktree -- the shipped default, `"../worktrees"` -- was
        /// never ambiguous, and must not become so.
        #[test]
        fn a_sibling_worktree_is_unaffected() {
            let worktrees = [
                worktree("/repos/zode", true),
                worktree("/repos/worktrees/feature", false),
            ];

            let here = checkout_containing(&worktrees, &roots(&["/repos/worktrees/feature"]))
                .expect("a root inside a checkout has a checkout");

            assert_eq!(here.path, PathBuf::from("/repos/worktrees/feature"));
        }

        /// Component-wise, not textual: `/repos/zode-kit` is not inside
        /// `/repos/zode`, and filing its agents under a neighbouring project
        /// would be worse than filing them nowhere.
        #[test]
        fn a_name_that_merely_starts_the_same_is_not_inside() {
            let worktrees = [worktree("/repos/zode", true)];

            assert!(checkout_containing(&worktrees, &roots(&["/repos/zode-kit"])).is_none());
        }

        /// A window over something no checkout holds has no checkout to file an
        /// agent under, and must say so rather than guess at the first one.
        #[test]
        fn a_root_outside_every_checkout_has_no_checkout() {
            let worktrees = [
                worktree("/repos/zode", true),
                worktree("/repos/zode/.claude/worktrees/feature", false),
            ];

            assert!(checkout_containing(&worktrees, &roots(&["/elsewhere"])).is_none());
        }
    }

    /// A provider whose transcript only exists once `written` is set, standing
    /// in for a Claude session started after the last sweep.
    struct LateTranscript {
        written: std::sync::Arc<std::sync::atomic::AtomicBool>,
        with_older: bool,
        /// Where the late session ran.
        cwd: &'static str,
    }

    impl agent_sessions::SessionProvider for LateTranscript {
        fn agent(&self) -> agent_sessions::AgentKind {
            agent_sessions::AgentKind::Claude
        }
        fn availability(&self) -> agent_sessions::Availability {
            agent_sessions::Availability::Ready
        }
        fn list(&self) -> anyhow::Result<Vec<agent_sessions::SessionSummary>> {
            let mut sessions = Vec::new();
            if self.with_older {
                sessions.push(agent_sessions::SessionSummary {
                    id: std::sync::Arc::from("00000000-0000-4000-8000-000000000000"),
                    agent: agent_sessions::AgentKind::Claude,
                    title: "older".into(),
                    preview: String::new(),
                    preview_speaker: None,
                    cwd: std::path::PathBuf::from("/repos/zode"),
                    branch: None,
                    model: None,
                    updated_at: std::time::SystemTime::UNIX_EPOCH,
                    log_path: None,
                    log_bytes: 0,
                });
            }
            if !self.written.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(sessions);
            }
            sessions.push(agent_sessions::SessionSummary {
                id: std::sync::Arc::from("11111111-1111-4111-8111-111111111111"),
                agent: agent_sessions::AgentKind::Claude,
                title: "hello".into(),
                preview: String::new(),
                preview_speaker: None,
                cwd: std::path::PathBuf::from(self.cwd),
                branch: None,
                model: None,
                updated_at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
                log_path: None,
                log_bytes: 0,
            });
            Ok(sessions)
        }
        fn find(&self, _id: &str) -> anyhow::Result<Option<agent_sessions::SessionSummary>> {
            Ok(None)
        }
        fn new_session_command(
            &self,
            _id: &str,
            _cwd: &std::path::Path,
        ) -> Option<agent_sessions::AgentCommand> {
            None
        }
        fn counts(
            &self,
            _session: &agent_sessions::SessionSummary,
        ) -> anyhow::Result<agent_sessions::SessionCounts> {
            Ok(Default::default())
        }
        fn resume_command(
            &self,
            _s: &agent_sessions::SessionSummary,
            _f: agent_sessions::Fork,
        ) -> Option<agent_sessions::AgentCommand> {
            None
        }
        fn deletion(&self, _session: &agent_sessions::SessionSummary) -> agent_sessions::Deletion {
            agent_sessions::Deletion::Nothing
        }
    }

    fn listed(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) -> (usize, usize) {
        panel.read_with(cx, |panel, _| {
            let mut open = 0;
            let mut past = 0;
            for row in &panel.rows {
                if let crate::branch_panel::tree::TreeRow::Worktree { agents, .. } = row {
                    for agent in agents.iter() {
                        if agent.is_open() {
                            open += 1;
                        } else {
                            past += 1;
                        }
                    }
                }
            }
            (open, past)
        })
    }

    /// `drawn_while_tab_open`: whether the panel was drawn (rows rebuilt) while
    /// the tab was open. Returns what the panel lists right after the close.
    async fn listed_after_closing_a_late_transcript_tab(
        cx: &mut TestAppContext,
        drawn_while_tab_open: bool,
    ) -> (usize, usize) {
        let (before_reload, after_reload) = close_then_reload(cx, drawn_while_tab_open).await;
        assert_eq!(
            after_reload,
            (0, 1),
            "control: a manual reload always restores the row"
        );
        before_reload
    }

    async fn close_then_reload(
        cx: &mut TestAppContext,
        drawn_while_tab_open: bool,
    ) -> ((usize, usize), (usize, usize)) {
        let written = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (panel, cx) = panel_over_a_repo(cx).await;
        cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(
                vec![std::sync::Arc::new(LateTranscript {
                    written: written.clone(),
                    with_older: false,
                    cwd: "/repos/zode",
                })],
                cx,
            );
        });
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace alive");
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        if drawn_while_tab_open {
            panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
            assert_eq!(listed(&panel, cx).0, 1, "the open tab must be listed");
        }

        // The CLI has now written its transcript.
        written.store(true, std::sync::atomic::Ordering::SeqCst);

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let item_id = pane.read_with(cx, |pane, _| pane.items().next().unwrap().item_id());
        let close = pane.update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(item_id, workspace::SaveIntent::Close, window, cx)
        });
        close.await.expect("close");
        cx.run_until_parked();
        // What `render` does when the panel is shown.
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        let before_reload = listed(&panel, cx);
        panel.update(cx, |panel, cx| panel.reload(cx));
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        (before_reload, listed(&panel, cx))
    }

    /// A sweep still in flight when the panel next draws, and an older session
    /// already listed under the checkout: the closed session must join it once
    /// the sweep lands.
    #[gpui::test]
    async fn a_closed_tab_joins_the_listed_sessions_once_the_sweep_lands(cx: &mut TestAppContext) {
        let written = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (panel, cx) = panel_over_a_repo(cx).await;
        cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(
                vec![std::sync::Arc::new(LateTranscript {
                    written: written.clone(),
                    with_older: true,
                    cwd: "/repos/zode",
                })],
                cx,
            );
        });
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace alive");
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        written.store(true, std::sync::atomic::Ordering::SeqCst);

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let item_id = pane.read_with(cx, |pane, _| pane.items().next().unwrap().item_id());
        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        // The panel draws while the sweep has not run yet.
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        assert_eq!(listed(&panel, cx), (0, 2));
    }

    /// Finished sessions at fixed places, for the rows outside every checkout.
    /// `(id, cwd, branch)`: a session sorts newer the later it is listed.
    struct SessionsAt(Vec<(&'static str, &'static str, Option<&'static str>)>);

    impl agent_sessions::SessionProvider for SessionsAt {
        fn agent(&self) -> agent_sessions::AgentKind {
            agent_sessions::AgentKind::Claude
        }
        fn availability(&self) -> agent_sessions::Availability {
            agent_sessions::Availability::Ready
        }
        fn list(&self) -> anyhow::Result<Vec<agent_sessions::SessionSummary>> {
            Ok(self
                .0
                .iter()
                .enumerate()
                .map(|(ix, (id, cwd, branch))| agent_sessions::SessionSummary {
                    id: std::sync::Arc::from(*id),
                    agent: agent_sessions::AgentKind::Claude,
                    title: (*id).into(),
                    preview: String::new(),
                    preview_speaker: None,
                    cwd: std::path::PathBuf::from(cwd),
                    branch: branch.map(str::to_string),
                    model: None,
                    updated_at: std::time::SystemTime::UNIX_EPOCH
                        + std::time::Duration::from_secs(ix as u64),
                    log_path: None,
                    log_bytes: 0,
                })
                .collect())
        }
        fn find(&self, _id: &str) -> anyhow::Result<Option<agent_sessions::SessionSummary>> {
            Ok(None)
        }
        fn new_session_command(
            &self,
            _id: &str,
            _cwd: &std::path::Path,
        ) -> Option<agent_sessions::AgentCommand> {
            None
        }
        fn counts(
            &self,
            _session: &agent_sessions::SessionSummary,
        ) -> anyhow::Result<agent_sessions::SessionCounts> {
            Ok(Default::default())
        }
        fn resume_command(
            &self,
            _s: &agent_sessions::SessionSummary,
            _f: agent_sessions::Fork,
        ) -> Option<agent_sessions::AgentCommand> {
            None
        }
        fn deletion(&self, _session: &agent_sessions::SessionSummary) -> agent_sessions::Deletion {
            agent_sessions::Deletion::Nothing
        }
    }

    async fn panel_over<'a>(
        roots: &[&str],
        sessions: Vec<(&'static str, &'static str, Option<&'static str>)>,
        cx: &'a mut TestAppContext,
    ) -> (gpui::Entity<BranchPanel>, &'a mut VisualTestContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            "/repos",
            serde_json::json!({
                "zode": { ".git": {}, "src": { "main.rs": "" } },
                "notes": { "todo.md": "", "drafts": { "a.md": "" } },
            }),
        )
        .await;
        fs.insert_branches(
            std::path::Path::new("/repos/zode/.git"),
            &["main", "feature", "spike"],
        );
        let roots = roots.iter().map(|root| std::path::Path::new(*root));
        let project = Project::test(fs.clone(), roots, cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(
                vec![std::sync::Arc::new(SessionsAt(sessions))],
                cx,
            );
        });
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        (panel, cx)
    }

    fn loose(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) -> Vec<String> {
        panel.read_with(cx, |panel, cx| {
            panel
                .rows
                .iter()
                .filter_map(|row| match row {
                    crate::branch_panel::tree::TreeRow::LooseAgents { agents, .. } => Some(agents),
                    _ => None,
                })
                .flat_map(|agents| agents.iter().map(|agent| agent.label(cx).to_string()))
                .collect()
        })
    }

    /// A session from a folder outside git, opened beside a repository, is
    /// listed on its own row, newest first -- and only this workspace's: the
    /// index holds every session on the machine.
    #[gpui::test]
    async fn sessions_outside_every_checkout_get_their_own_row(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over(
            &["/repos/zode", "/repos/notes"],
            vec![
                ("in-the-repo", "/repos/zode/src", None),
                ("notes-old", "/repos/notes", None),
                ("elsewhere", "/somewhere/else", None),
                ("notes-new", "/repos/notes/drafts", None),
            ],
            cx,
        )
        .await;
        assert_eq!(loose(&panel, cx), ["notes-new", "notes-old"]);
        let last_is_loose = panel.read_with(cx, |panel, _| {
            matches!(
                panel.rows.last(),
                Some(crate::branch_panel::tree::TreeRow::LooseAgents {
                    expanded: false,
                    ..
                })
            )
        });
        assert!(last_is_loose, "drawn last and closed until opened");

        panel.update_in(cx, |panel, _, cx| {
            panel.toggle_row(crate::branch_panel::tree::RowKey::LooseAgents, cx);
            panel.refresh_if_stale(cx);
        });
        let opened = panel.read_with(cx, |panel, _| {
            matches!(
                panel.rows.last(),
                Some(crate::branch_panel::tree::TreeRow::LooseAgents { expanded: true, .. })
            )
        });
        assert!(opened, "the row opens like a checkout's agents");
    }

    /// A workspace with no repository at all still shows its agents, where the
    /// panel used to show nothing.
    #[gpui::test]
    async fn a_folder_without_git_still_lists_its_agents(cx: &mut TestAppContext) {
        let (panel, cx) =
            panel_over(&["/repos/notes"], vec![("notes", "/repos/notes", None)], cx).await;
        assert_eq!(loose(&panel, cx), ["notes"]);
    }

    /// Every session of a repository's workspace ran in a checkout: no extra row.
    #[gpui::test]
    async fn a_repository_alone_draws_no_extra_row(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over(
            &["/repos/zode"],
            vec![("in-the-repo", "/repos/zode", None)],
            cx,
        )
        .await;
        assert!(loose(&panel, cx).is_empty());
    }

    /// Only local branches no checkout has out: not the head, not one a linked
    /// worktree holds (git refuses a second checkout of it), not a remote ref.
    #[test]
    fn the_branches_to_switch_to_are_the_local_ones_nobody_has_out() {
        let branch = |ref_name: &str, is_head: bool| git::repository::Branch {
            is_head,
            ref_name: ref_name.to_string().into(),
            upstream: None,
            most_recent_commit: None,
        };
        let checkout = |path: &str, ref_name: &str, is_main: bool| git::repository::Worktree {
            path: std::path::PathBuf::from(path),
            ref_name: Some(ref_name.to_string().into()),
            sha: "abc".into(),
            is_main,
            is_bare: false,
            is_prunable: false,
        };
        let branches = [
            branch("refs/heads/main", true),
            branch("refs/heads/feature", false),
            branch("refs/heads/in-a-worktree", false),
            branch("refs/remotes/origin/only-remote", false),
            branch("refs/heads/spike", false),
        ];
        let checkouts = [
            checkout("/repos/zode", "refs/heads/main", true),
            checkout("/repos/zode-wt", "refs/heads/in-a-worktree", false),
        ];
        let names: Vec<String> = super::branches_to_switch_to(&branches, &checkouts)
            .iter()
            .map(|branch| branch.name().to_string())
            .collect();
        assert_eq!(names, ["feature", "spike"]);
    }

    /// A finished session goes under the local branch it recorded when no
    /// checkout has that branch out; the rest stay with their checkout.
    #[gpui::test]
    async fn a_session_on_a_branch_no_checkout_has_out_is_listed_under_that_branch(
        cx: &mut TestAppContext,
    ) {
        let (panel, cx) = panel_over(
            &["/repos/zode"],
            vec![
                ("on-feature", "/repos/zode", Some("feature")),
                ("on-main", "/repos/zode/src", Some("main")),
                ("on-a-deleted-branch", "/repos/zode", Some("gone")),
                ("no-branch", "/repos/zode", None),
                ("feature-later", "/repos/zode/src", Some("feature")),
            ],
            cx,
        )
        .await;
        let (branches, under_branch, under_checkout) = panel.read_with(cx, |panel, cx| {
            let repo = &panel.repos[0];
            let names =
                |agents: Option<&std::sync::Arc<[crate::branch_panel::tree::AgentEntry]>>| {
                    agents
                        .map(|agents| {
                            agents
                                .iter()
                                .map(|agent| agent.label(cx).to_string())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                };
            (
                repo.local_branches
                    .iter()
                    .map(|branch| branch.name().to_string())
                    .collect::<Vec<_>>(),
                names(repo.branch_agents.get("feature")),
                names(repo.agents.get(&repo.path)),
            )
        });
        assert_eq!(
            branches,
            ["feature", "spike"],
            "every local branch but the one checked out"
        );
        assert_eq!(under_branch, ["feature-later", "on-feature"]);
        assert_eq!(
            under_checkout,
            ["no-branch", "on-a-deleted-branch", "on-main"],
            "the checked-out branch, an unknown one and none stay with the checkout"
        );
    }

    /// A workspace opened on a subdirectory of the repository runs its agent
    /// there, and the transcript records that subdirectory. The tab was drawn
    /// under the checkout while open; closing it must not drop the session off
    /// the list, and it sorts above the older session from the checkout root.
    #[gpui::test]
    async fn a_closed_tab_from_a_subdirectory_stays_under_its_checkout(cx: &mut TestAppContext) {
        let written = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (panel, cx) = panel_over_a_repo(cx).await;
        cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(
                vec![std::sync::Arc::new(LateTranscript {
                    written: written.clone(),
                    with_older: true,
                    cwd: "/repos/zode/src",
                })],
                cx,
            );
        });
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace alive");
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        assert_eq!(listed(&panel, cx), (1, 1), "the open tab and the older one");
        written.store(true, std::sync::atomic::Ordering::SeqCst);

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let item_id = pane.read_with(cx, |pane, _| pane.items().next().unwrap().item_id());
        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        assert_eq!(listed(&panel, cx), (0, 2));
        let labels: Vec<String> = panel.read_with(cx, |panel, cx| {
            panel
                .rows
                .iter()
                .filter_map(|row| match row {
                    crate::branch_panel::tree::TreeRow::Worktree { agents, .. } => Some(agents),
                    _ => None,
                })
                .flat_map(|agents| agents.iter().map(|agent| agent.label(cx).to_string()))
                .collect()
        });
        assert_eq!(
            labels,
            ["hello", "older"],
            "newest first across directories"
        );
    }

    #[gpui::test]
    async fn a_closed_tab_comes_back_when_the_panel_was_drawn_while_it_was_open(
        cx: &mut TestAppContext,
    ) {
        let (open, past) = listed_after_closing_a_late_transcript_tab(cx, true).await;
        assert_eq!(
            (open, past),
            (0, 1),
            "closed tab must come back as a Past row"
        );
    }

    /// The owner regression test: the refresh on close must not depend on the
    /// last draw having listed the open tab.
    #[gpui::test]
    async fn a_closed_tab_comes_back_even_if_the_panel_was_not_drawn_while_it_was_open(
        cx: &mut TestAppContext,
    ) {
        let (open, past) = listed_after_closing_a_late_transcript_tab(cx, false).await;
        assert_eq!(
            (open, past),
            (0, 1),
            "closed tab must come back as a Past row"
        );
    }

    /// **T15.** A panel that has never been drawn has no session store to ask,
    /// and must not create one just because a tab closed.
    ///
    /// Falsifiable by reaching for `agent_ui::SessionStore::global` in the
    /// `ItemRemoved` arm instead of reading `self.session_store`.
    #[gpui::test]
    async fn undrawn_panel_does_not_sweep_on_tab_close(cx: &mut TestAppContext) {
        let (panel, _workspace, pane, item_id, cx) = panel_with_one_open_agent_tab(cx).await;

        panel.read_with(cx, |panel, _| {
            assert!(
                panel.session_store.is_none(),
                "ensure_session_store must not have run in this test"
            );
        });

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert!(
                panel.session_store.is_none(),
                "a closed tab must not bring a session store into existence"
            );
        });
        assert!(
            cx.update(|_, cx| agent_ui::SessionStore::try_global(cx).is_none()),
            "nor a global one: closing a tab must not create the shared store"
        );
    }
}
