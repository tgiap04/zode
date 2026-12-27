//! Constructing the panel and keeping its rows current.
//!
//! Split out of `panel.rs` so the `Panel` trait implementation there stays
//! readable next to the struct it describes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use collections::{HashMap, HashSet};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, ListAlignment, ListState,
    WeakEntity, Window, px,
};
use project::git_store::RepositoryId;
use workspace::Workspace;

use crate::branch_panel::checkout_state::CheckoutViewState;
use crate::branch_panel::panel::{BranchPanel, SessionReload};
use crate::branch_panel::pull_requests::PullRequestCards;
use crate::branch_panel::state::{SerializedBranchPanel, StoredKey};
use crate::branch_panel::tree::{AgentActivity, AgentEntry, RowKey, TreeRow, build_rows};

/// How often the panel redraws while an agent is live.
///
/// Fast enough that the mark keeps up with an answer starting and finishing,
/// slow enough that it is a rounding error next to drawing the frame it asks
/// for.
const ACTIVITY_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a reload's spinner stays up even when the work under it is done sooner.
///
/// A clean repository rescans in milliseconds, and so does a sweep over a few
/// transcripts, so without a floor the spinner would vanish before it is ever drawn and
/// the click would look like it did nothing.
const MIN_RELOAD_SPINNER: std::time::Duration = std::time::Duration::from_millis(500);

impl BranchPanel {
    pub fn new(
        workspace: &mut Workspace,
        _window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let workspace_handle = workspace.weak_handle();
        let workspace_entity = cx.entity();
        cx.new(|cx| {
            let mut subscriptions = Vec::new();

            // Created here rather than reused from `load` for panels that never
            // go through it (every test in this module, and any future caller
            // that builds a panel directly). `CheckoutViewState::global` is
            // idempotent -- a panel built after `load` already ran the shared
            // read gets the same entity back, not a second one.
            let checkout_state = CheckoutViewState::global(cx);
            // Registering an observe does not read the entity, so it is safe
            // here where a `read` inside this closure would panic -- see the
            // note on the git store subscription below.
            subscriptions.push(cx.observe(&checkout_state, |panel: &mut Self, _, cx| {
                panel.mark_stale(cx)
            }));
            // Same reason, for the same kind of record: one process-global store
            // shared by every panel is only observably shared if the panels
            // watch it. Without this, enabling a bypass in one window leaves the
            // other window's card unmarked until something unrelated redraws it.
            let bypass = agent_ui::PermissionBypassStore::global(cx);
            subscriptions.push(cx.observe(&bypass, |panel: &mut Self, _, cx| panel.mark_stale(cx)));
            let notes = agent_ui::CheckoutNotesStore::global(cx);
            subscriptions.push(cx.observe(&notes, |panel: &mut Self, _, cx| panel.mark_stale(cx)));

            let mut panel = Self {
                workspace: workspace_handle,
                focus_handle: cx.focus_handle(),
                checkout_state,
                list_state: ListState::new(0, ListAlignment::Top, px(256.)),
                session_store: None,
                _session_subscription: None,
                _session_names_subscription: None,
                session_reload: None,
                _agent_tab_names: Vec::new(),
                agent_tabs: Self::seed_agent_tabs(cx),
                row_kinds: Vec::new(),
                is_active: false,
                stale: true,
                flipped_rows: HashSet::default(),
                collapsed_subagents: HashSet::default(),
                rebuild_count: 0,
                repos: Vec::new(),
                last_known_agents: HashMap::default(),
                rows: Vec::new(),
                running_remote_ops: collections::HashSet::default(),
                switching: false,
                reloading: false,
                _reload_task: None,
                context_menu: None,
                _activity_tick: None,
                listening_ports: Default::default(),
                _ports_scan: None,
                _pull_request_poll: None,
                _subscriptions: Vec::new(),
            };

            // The git store is taken from the `workspace` we were handed, not
            // read back through `panel.workspace`. This body runs inside
            // `Workspace::update`, and reading the workspace entity from in
            // there panics -- the same re-entrancy trap the project rail's
            // panel toggle hit once before.
            let store = workspace.project().read(cx).git_store().clone();
            subscriptions.push(Self::observe_git_store(cx, &store));
            // Registering a subscription does not read the entity, so this is
            // safe where a `read` inside this closure would panic.
            subscriptions.push(Self::observe_agent_tabs(cx, &workspace_entity));
            subscriptions.push(Self::observe_all_agent_tabs(cx));
            let cards = PullRequestCards::global(cx);
            subscriptions.push(cx.observe(&cards, |panel, _, cx| panel.pull_requests_changed(cx)));
            panel._subscriptions = subscriptions;
            panel
        })
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        let checkout_state = cx.update(|_, cx| CheckoutViewState::global(cx))?;

        // Both reads below are awaited before the panel is built, and that
        // ordering is load-bearing, not incidental. `BranchPanel::load`
        // completing on the first poll of the `futures::join!` in
        // `zode.rs:593` (`initialize_panels`) is what stops `starts_open: true`
        // collapsing a dock stack that is being restored -- see
        // docs/journals/2026-09-11-dock-state-read-from-the-wrong-owner.md,
        // "Latent, recorded, not fixed" #1. Removing this await is a change to
        // dock restore behaviour, not a cleanup.
        let shared_load = checkout_state.update(&mut cx, |state, cx| state.load(cx));
        // The panel draws the permission-bypass mark and builds the menu entry
        // from this record, so it has to be read here too. Awaiting only
        // `checkout_state` left the card dark and the menu unchecked for a
        // bypassed checkout after every restart, while the launch path -- which
        // does its own load -- went on appending the flag.
        let bypass = cx.update(|_, cx| agent_ui::PermissionBypassStore::global(cx))?;
        let bypass_load = bypass.update(&mut cx, |store, cx| store.load(cx));
        let notes = cx.update(|_, cx| agent_ui::CheckoutNotesStore::global(cx))?;
        let notes_load = notes.update(&mut cx, |store, cx| store.load(cx));
        let legacy = SerializedBranchPanel::load(&workspace, &mut cx).await;
        shared_load.await;
        bypass_load.await;
        notes_load.await;

        // Offered only after the shared read landed: `seed_from_legacy` itself
        // no-ops once a shared record was found, but that flag is only correct
        // once `load` above has actually finished setting it.
        if let Some(legacy) = legacy {
            checkout_state.update(&mut cx, |state, cx| state.seed_from_legacy(legacy, cx));
        }

        workspace.update_in(&mut cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        })
    }

    /// Re-reads git, rather than only rebuilding from what the store already holds.
    ///
    /// `mark_stale` on its own would rebuild the tree out of the same cached
    /// `RepositorySnapshot` and produce identical rows -- useless as a reload. So this
    /// also schedules each repository's scan, which re-runs `git worktree list` inside
    /// `compute_snapshot`, keeping this module a reader rather than something that shells
    /// out to git itself.
    ///
    /// Two things then bring the result in, and both are needed. A scan that finds the list
    /// changed emits `GitWorktreeListChanged`, which the panel's existing subscription turns
    /// into a rebuild. A scan that finds nothing changed emits **nothing at all** -- so the
    /// completion below is what settles the spinner, and it is why this waits on the scan
    /// rather than on an event.
    ///
    /// The scan is a keyed job (`ReloadGitState`), and the queue drops a keyed job when a
    /// newer one with the same key is already waiting -- so leaning on the button
    /// coalesces instead of queueing one scan per press.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        // Open agent tabs come from the workspace and are picked up by the rebuild itself.
        // Finished sessions come from the transcripts on disk, which nothing re-reads on
        // its own once the first sweep is done -- a session run from a terminal outside
        // Zode would otherwise never appear.
        self.mark_stale(cx);
        if let Some(store) = self.session_store.clone() {
            store.update(cx, |store, cx| store.refresh(cx));
        }

        let Some(git_store) = self.git_store(cx) else {
            return;
        };
        let scans = git_store.update(cx, |git_store, cx| {
            git_store.refresh_all_repositories_and_wait(cx)
        });

        self.reloading = true;
        let shown_for_at_least = cx.background_executor().timer(MIN_RELOAD_SPINNER);
        self._reload_task = Some(cx.spawn(async move |panel, cx| {
            futures::join!(scans, shown_for_at_least);
            panel
                .update(cx, |panel, cx| {
                    panel.reloading = false;
                    // The scan may have changed nothing, in which case no repository event
                    // fired and this is the only thing that redraws the settled icon.
                    panel.mark_stale(cx);
                    cx.notify();
                })
                // A failed update means the panel is gone, and so is this task.
                .ok();
        }));
    }

    /// Re-reads the agent sessions on disk, with the spinner on `checkout`'s card.
    ///
    /// The sweep is shared and covers every checkout -- the session stores are not
    /// indexed by directory, so there is no cheaper read for one of them -- but it is
    /// asked for from one card, and that card is where the answer is awaited.
    pub(crate) fn reload_sessions(&mut self, checkout: PathBuf, cx: &mut Context<Self>) {
        // The store exists once the panel has drawn, which it has if a card was clicked.
        // Creating it here would start its first sweep and then chain a second one for
        // this same click.
        let Some(store) = self.session_store.clone() else {
            return;
        };
        store.update(cx, |store, cx| store.refresh(cx));

        let shown_for_at_least = cx.background_executor().timer(MIN_RELOAD_SPINNER);
        let min_spinner = cx.spawn(async move |panel, cx| {
            shown_for_at_least.await;
            panel
                .update(cx, |panel, cx| {
                    if let Some(reload) = panel.session_reload.as_mut() {
                        reload.shown_long_enough = true;
                    }
                    panel.settle_session_reload(cx);
                })
                // A failed update means the panel is gone, and so is this task.
                .ok();
        });
        // Replacing an earlier reload restarts the floor rather than stacking a second
        // wait behind it: the old task is dropped with the value it lived in.
        self.session_reload = Some(SessionReload {
            checkout,
            shown_long_enough: false,
            _min_spinner: min_spinner,
        });
        cx.notify();
    }

    /// Takes the spinner down once both the floor has passed and the sweep has landed,
    /// whichever comes second -- so this runs from both of them.
    ///
    /// Asking `is_scanning` rather than counting notifications: a refresh that arrives
    /// mid-sweep chains one more sweep (`SessionStore::refresh`), and the store
    /// notifies between the two, so a notification alone does not mean the answer
    /// this card asked for is in.
    pub(crate) fn settle_session_reload(&mut self, cx: &mut Context<Self>) {
        let Some(reload) = &self.session_reload else {
            return;
        };
        if !reload.shown_long_enough || self.index_is_settling(cx) {
            return;
        }
        self.session_reload = None;
        cx.notify();
    }

    /// Whether `checkout`'s card is waiting on a sweep it asked for.
    pub(crate) fn is_reloading_sessions(&self, checkout: &Path) -> bool {
        self.session_reload
            .as_ref()
            .is_some_and(|reload| reload.checkout == checkout)
    }

    /// Marks the tree for a rebuild. Rebuilding happens in `render`, so a burst
    /// of git events collapses into one rebuild, and a hidden panel does none.
    pub(crate) fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.stale = true;
        if self.is_active {
            cx.notify();
        }
    }

    /// Rebuilds `repos` and `rows` if anything changed. Called from `render`.
    pub(crate) fn refresh_if_stale(&mut self, cx: &mut Context<Self>) {
        if !self.stale {
            return;
        }
        self.stale = false;
        self.rebuild_count += 1;
        self.repos = self.collect_repos(cx);
        self.prune_flipped_rows();
        self.hold_known_agents(cx);
        self.prune_dead_checkouts(cx);

        // Resolved once per rebuild rather than looked up per row: a row only
        // carries a `RepositoryId`, which means nothing on disk, so every row
        // needs the id turned back into the path the shared record is keyed
        // by. Building this here keeps `row_open_for` an O(1) lookup instead
        // of a scan of `self.repos` per row.
        //
        // `anchor`, not `path` -- see `RepoData::anchor`. The record has to
        // answer the same question from every checkout of a repository, and
        // `path` is a different directory in each of them.
        let paths: HashMap<RepositoryId, Arc<Path>> = self
            .repos
            .iter()
            .map(|repo| (repo.id, repo.anchor.clone()))
            .collect();

        // Cloning the handle rather than borrowing `self.checkout_state`
        // directly: `state` below ties its lifetime to `cx`, and `self.repos`
        // is read immutably by `build_rows` at the same time. Both borrows are
        // shared and coexist fine -- it is the `self.rows = rows` afterwards
        // that needs them gone first, which is why this is scoped into its
        // own block.
        let checkout_state = self.checkout_state.clone();
        let rows = {
            let state = checkout_state.read(cx);
            // No filter from the panel: the header carries one button, and the row
            // builder's filter stays for whatever exposes one next.
            build_rows(
                &self.repos,
                &|key| match key.kept_by_panel() {
                    Some(_) => self.panel_row_open(key),
                    None => Self::row_open_for(state, &paths, key),
                },
                "",
            )
        };
        let mut rows = rows;
        let loose = self.loose_agents(cx);
        self.prune_collapsed_subagents(&loose);
        if !loose.is_empty() {
            rows.push(TreeRow::LooseAgents {
                agents: loose,
                expanded: self.panel_row_open(&RowKey::LooseAgents),
            });
        }
        self.rows = rows;
        self.sync_list_state();
        self.track_agent_tab_names(cx);
        self.track_listening_ports(cx);
    }

    /// Whether the disk index cannot yet be trusted to speak for a checkout it
    /// currently says nothing about.
    ///
    /// `None` counts as settling: no sweep has ever run for this panel, so
    /// there is no "before" to compare an empty answer against, and treating
    /// it as trustworthy would let the very first rebuild evict a hold it
    /// never had the chance to earn. Once a store exists,
    /// `SessionStore::scanning` is assigned synchronously inside `refresh`
    /// (`session_store.rs:97-99` -- via `session_store.rs:94-99`), so
    /// `is_scanning()` is already true by the time this rebuild asks. That
    /// ordering is structural, not lucky: it is the whole reason
    /// `hold_known_agents` catches the frame a sweep starts in, rather than
    /// trailing it by one.
    pub(crate) fn index_is_settling(&self, cx: &App) -> bool {
        match &self.session_store {
            Some(store) => store.read(cx).is_scanning(),
            None => true,
        }
    }

    /// Backfills a checkout's agent list from what it last showed while the
    /// disk index cannot yet speak for it, and forgets the hold once a
    /// checkout genuinely has nothing or stops being listed at all.
    ///
    /// A separate pass over `self.repos` rather than a change inside
    /// `collect_repos`/`agents_by_checkout` (`data.rs`), for two reasons: it
    /// keeps `build_rows` a pure function of its input exactly as `data.rs`
    /// states, and it keeps the borrows simple -- `collect_repos` takes
    /// `&self` and reads through a closure, so it cannot also take `&mut self`
    /// to write a hold as it goes.
    pub(crate) fn hold_known_agents(&mut self, cx: &App) {
        let settling = self.index_is_settling(cx);
        let store = self.session_store.as_ref().map(|store| store.read(cx));

        for repo in self.repos.iter_mut() {
            for worktree in repo.worktrees.iter() {
                let path: Arc<Path> = Arc::from(worktree.path.as_path());
                match repo.agents.get(&path) {
                    // Non-empty, from either source: this is the freshest
                    // truth this checkout has, so it replaces whatever was
                    // held before -- extending instead would let a closed tab
                    // and its later, disk-swept twin sit side by side.
                    Some(agents) if !agents.is_empty() => {
                        self.last_known_agents.insert(path, agents.clone());
                    }
                    // Empty, and the index cannot yet be believed: hand back
                    // what this checkout last showed, if anything did.
                    _ if settling => {
                        if let Some(held) = self.last_known_agents.get(&path).cloned() {
                            // A session deleted while this sweep runs is gone
                            // for good; the sweep just has not caught up, and
                            // holding it would draw a deleted row until it does.
                            let kept: Arc<[AgentEntry]> = match store {
                                Some(store) => held
                                    .iter()
                                    .filter(|entry| match entry {
                                        AgentEntry::Past { id, .. } => {
                                            !store.was_forgotten_during_sweep(id)
                                        }
                                        AgentEntry::Open { .. } => true,
                                    })
                                    .cloned()
                                    .collect(),
                                None => held.clone(),
                            };
                            // Written back so the hold itself forgets the row: the
                            // store's record only lasts one sweep, and a later one
                            // would otherwise find the deleted entry still held.
                            if kept.len() != held.len() {
                                if kept.is_empty() {
                                    self.last_known_agents.remove(&path);
                                } else {
                                    self.last_known_agents.insert(path.clone(), kept.clone());
                                }
                            }
                            if !kept.is_empty() {
                                repo.agents.insert(path, kept);
                            }
                        }
                    }
                    // Empty, and nothing is in flight to excuse it: the
                    // checkout genuinely has nothing now, so the hold is
                    // stale and is dropped rather than left to answer for a
                    // checkout that no longer needs it.
                    _ => {
                        self.last_known_agents.remove(&path);
                    }
                }
            }
        }

        let live_paths: HashSet<Arc<Path>> = self
            .repos
            .iter()
            .flat_map(|repo| repo.worktrees.iter().map(|w| Arc::from(w.path.as_path())))
            .collect();
        // A repository with no checkouts yet is warming up, not truly empty --
        // `build_rows` makes the same call about an empty worktree list
        // (`tree/build.rs:57-64`, "an empty list means something went wrong").
        // Its checkouts are therefore missing from `live_paths` for a reason
        // that is not "they are gone", so their holds are spared.
        //
        // Scoped to the repositories actually warming up, rather than skipping
        // eviction entirely while any one of them is: a single project still
        // being read would otherwise hold every other project's entries alive,
        // which is how a bounded cache stops being bounded.
        let warming: Vec<Arc<Path>> = self
            .repos
            .iter()
            .filter(|repo| repo.worktrees.is_empty())
            .map(|repo| repo.path.clone())
            .collect();
        // Bounded by the number of checkouts currently on screen (CLAUDE.md:
        // no unbounded caches) -- a checkout that stops being listed, because
        // its worktree was removed or its repository closed, stops being held
        // for it too.
        self.last_known_agents.retain(|path, _| {
            live_paths.contains(path) || warming.iter().any(|repo| path.starts_with(repo))
        });
    }

    /// Drops checkouts of each repository that no longer exist, scoped to that
    /// repository alone -- a panel showing one project has no standing to
    /// prune another's entries out of the shared record.
    fn prune_dead_checkouts(&self, cx: &mut Context<Self>) {
        let host = self.bypass_host(cx);
        for repo in &self.repos {
            let live: Vec<PathBuf> = repo.worktrees.iter().map(|w| w.path.clone()).collect();
            let anchor = repo.anchor.clone();
            self.checkout_state
                .update(cx, |state, cx| state.prune(&anchor, &live, cx));
            // Same anchor, same live list: a checkout that stops existing should
            // not keep a permission bypass recorded against its path.
            if let Some(host) = &host {
                agent_ui::PermissionBypassStore::global(cx)
                    .update(cx, |store, cx| store.prune(host, &anchor, &live, cx));
                agent_ui::CheckoutNotesStore::global(cx)
                    .update(cx, |store, cx| store.prune(host, &anchor, &live, cx));
            }
        }
    }

    /// The host this panel's checkouts are directories on, which is what the
    /// permission bypass is recorded against. `None` once the workspace is
    /// gone, or for a collaboration guest, and then nothing is read or
    /// written.
    pub(crate) fn bypass_host(&self, cx: &App) -> Option<agent_ui::BypassHost> {
        let workspace = self.workspace.upgrade()?;
        let project = workspace.read(cx).project().read(cx);
        agent_ui::BypassHost::for_project(project, cx)
    }

    /// Listens to every open agent tab, so renaming one redraws the row that
    /// names it.
    ///
    /// A rename emits `UpdateTab` on the view and touches nothing else: no git
    /// command ran and no row was rebuilt. The activity tick below carries the
    /// case where the agent is still alive, but it stops the moment the CLI
    /// exits -- so a tab renamed after its agent finished sat under its old
    /// name until something unrelated rebuilt the panel.
    ///
    /// A notify is all this needs and all it does. `AgentEntry::label` reads
    /// the name through the view at render, so there is nothing to rebuild;
    /// marking the tree stale here would re-read every repository to change one
    /// string.
    ///
    /// Refreshed from the process-wide tab list rather than from the rows: the rows are
    /// what this keeps correct, so deriving the listeners from them would mean
    /// a tab whose row has not been built yet is the one tab nobody is
    /// listening to.
    pub(crate) fn track_agent_tab_names(&mut self, cx: &mut Context<Self>) {
        self._agent_tab_names = agent_ui::all_agent_tabs(cx)
            .into_iter()
            .map(|view| {
                cx.subscribe(&view, |panel, _, event, cx| {
                    if matches!(event, agent_ui::AgentViewEvent::UpdateTab) {
                        // Only when the panel is on screen. An invisible panel
                        // rebuilds from scratch when it comes back.
                        if panel.is_active {
                            cx.notify();
                        }
                    }
                })
            })
            .collect();
    }

    /// Keeps the panel redrawing while a live agent is listed, and stops when
    /// none is.
    ///
    /// An agent's mark is the one thing here that changes without an event to
    /// hang a redraw on: no git command ran, no row was rebuilt, the CLI simply
    /// started or stopped writing. So it is polled. The tick exists only while
    /// there is something whose mark could change -- a panel showing nothing
    /// but finished transcripts costs nothing, which is the same rule the
    /// rebuild follows.
    pub(crate) fn track_agent_activity(&mut self, cx: &mut Context<Self>) {
        let live = self.rows.iter().any(|row| match row {
            TreeRow::Worktree { agents, .. }
            | TreeRow::Branch { agents, .. }
            | TreeRow::LooseAgents { agents, .. } => agents
                .iter()
                .any(|agent| agent.activity(cx) != AgentActivity::Gone),
            _ => false,
        });

        if !live {
            self._activity_tick = None;
            return;
        }
        if self._activity_tick.is_some() {
            return;
        }

        self._activity_tick = Some(cx.spawn(async move |panel, cx| {
            loop {
                cx.background_executor().timer(ACTIVITY_TICK).await;
                // The panel owns this task, so a failed update means the panel
                // is gone and so is the task about to be dropped with it.
                if panel.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        }));
    }

    /// Tells `ListState` which rows changed.
    ///
    /// `reset` would be the easy call, but it discards the scroll position, and
    /// expanding a section near the bottom of a long list would then throw the
    /// user back to the top -- the row they just clicked scrolled out of sight,
    /// which reads as the toggle having done nothing at all.
    ///
    /// Comparing variants finds the slice whose rows were added or removed, and
    /// `splice` re-anchors the scroll offset around it. It does not see a card
    /// whose height changed in place -- one gaining or losing subagent rows
    /// under its agent -- and does not need to: the list remeasures the rows
    /// that are on screen each frame.
    fn sync_list_state(&mut self) {
        let new_kinds: Vec<_> = self.rows.iter().map(std::mem::discriminant).collect();

        // Defensive: the two are kept in step by this function alone, but a
        // silent disagreement would corrupt every splice after it.
        if self.list_state.item_count() != self.row_kinds.len() {
            self.list_state.reset(new_kinds.len());
            self.row_kinds = new_kinds;
            return;
        }

        if let Some((old_range, new_count)) = ui::utils::changed_range(&self.row_kinds, &new_kinds)
        {
            self.list_state.splice(old_range, new_count);
            self.row_kinds = new_kinds;
        }
    }

    /// Whether a row is drawn open, resolved through the shared record.
    ///
    /// The two polarities live in `CheckoutViewState::is_open` now -- a
    /// repository is open until somebody closes it, every other row closed
    /// until somebody opens it. See that method's doc for why the repository
    /// goes the other way round. `paths` is the O(1) index `refresh_if_stale`
    /// builds once per rebuild; a row whose repository is not in it (gone
    /// between the collect and the build, in principle) draws by the row's
    /// own default rather than asking the record about an id it cannot name.
    fn row_open_for(
        state: &CheckoutViewState,
        paths: &HashMap<RepositoryId, Arc<Path>>,
        key: &RowKey,
    ) -> bool {
        let Some(path) = key.repository_id().and_then(|id| paths.get(&id)) else {
            return matches!(key, RowKey::Repo(_));
        };
        StoredKey::from_row_key(key, &path.to_string_lossy())
            .is_some_and(|stored| state.is_open(&stored))
    }

    /// The same question as `row_open_for`, for callers outside a rebuild --
    /// tests, exclusively, which is why this resolves the path itself instead
    /// of taking the `paths` index: it is not called once per row here, so
    /// the scan `refresh_if_stale` avoids is not a cost this pays. Gated to
    /// test builds because nothing else calls it -- a production caller
    /// wanting this should go through `refresh_if_stale`'s own resolution
    /// instead of paying for a fresh scan of `self.repos`.
    #[cfg(test)]
    pub(crate) fn row_is_open(&self, key: &RowKey, cx: &App) -> bool {
        if key.kept_by_panel().is_some() {
            return self.panel_row_open(key);
        }
        let Some(repo) = self
            .repos
            .iter()
            .find(|repo| Some(repo.id) == key.repository_id())
        else {
            return matches!(key, RowKey::Repo(_));
        };
        let anchor = repo.anchor.to_string_lossy();
        StoredKey::from_row_key(key, &anchor)
            .is_some_and(|stored| self.checkout_state.read(cx).is_open(&stored))
    }

    /// Forgets a flip for a row that can no longer be drawn -- a deleted
    /// branch, a repository gone from the store -- so the set holds no more
    /// than the rows there are.
    fn prune_flipped_rows(&mut self) {
        let repos = &self.repos;
        self.flipped_rows.retain(|key| match key {
            RowKey::LooseAgents => true,
            RowKey::Branches(id) => repos.iter().any(|repo| repo.id == *id),
            RowKey::BranchAgents(id, name) => repos.iter().any(|repo| {
                repo.id == *id
                    && repo
                        .local_branches
                        .iter()
                        .any(|branch| branch.name() == name.as_ref())
            }),
            RowKey::Repo(_) | RowKey::WorktreeAgents(..) => false,
        });
    }

    /// Open state of a row the panel keeps itself: its default, unless the
    /// reader flipped it.
    pub(crate) fn panel_row_open(&self, key: &RowKey) -> bool {
        key.kept_by_panel().unwrap_or(false) != self.flipped_rows.contains(key)
    }

    pub(crate) fn toggle_row(&mut self, key: RowKey, cx: &mut Context<Self>) {
        if key.kept_by_panel().is_some() {
            if !self.flipped_rows.remove(&key) {
                self.flipped_rows.insert(key);
            }
            self.stale = true;
            cx.notify();
            return;
        }
        let Some(path) = self
            .repos
            .iter()
            .find(|repo| Some(repo.id) == key.repository_id())
            .map(|repo| repo.anchor.to_string_lossy().to_string())
        else {
            return;
        };
        let Some(stored) = StoredKey::from_row_key(&key, &path) else {
            return;
        };
        self.checkout_state
            .update(cx, |state, cx| state.toggle(stored, cx));
        self.stale = true;
        cx.notify();
    }

    /// Checkouts the reader pinned, resolved to paths for callers comparing
    /// against a `Worktree::path`. Read straight from the shared record on
    /// every call rather than cached on the panel: two panels must agree the
    /// instant either one changes it.
    pub(crate) fn pinned(&self, cx: &App) -> collections::HashSet<PathBuf> {
        self.checkout_state
            .read(cx)
            .pinned()
            .iter()
            .map(PathBuf::from)
            .collect()
    }

    /// The reader's own drag order, resolved to paths. See `pinned` for why
    /// this is not cached.
    pub(crate) fn manual_order(&self, cx: &App) -> Vec<PathBuf> {
        self.checkout_state
            .read(cx)
            .order()
            .iter()
            .map(PathBuf::from)
            .collect()
    }

    /// Creates the session store for this panel's project the first time the
    /// panel is drawn, and asks it for its one sweep: the process-wide one for
    /// a project on this machine, the one for its host for a remote project,
    /// so a checkout's agents are the ones that ran in it there.
    ///
    /// Not at construction: reading the agents' histories opens every
    /// transcript on disk. `AgentHistoryPanel` already carries the rule that
    /// none of that belongs on the startup path, and a panel nobody opens must
    /// not pay for it either.
    pub(crate) fn ensure_session_store(&mut self, cx: &mut Context<Self>) {
        if self.session_store.is_some() {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        let store = agent_ui::SessionStore::for_project(&project, cx);
        // The sweep lands on the store, so the panel has to be told when it
        // does. Held in a field, never detached: a detached observe outlives
        // the panel and fires into a dropped handle.
        self._session_subscription = Some(cx.observe(&store, |panel, _, cx| {
            panel.mark_stale(cx);
            panel.settle_session_reload(cx);
        }));
        // A finished session is listed under the name it was given, so naming
        // one has to redraw the list as much as a sweep does.
        let names = agent_ui::SessionNames::global(cx);
        self._session_names_subscription =
            Some(cx.observe(&names, |panel, _, cx| panel.mark_stale(cx)));
        store.update(cx, |store, cx| store.refresh(cx));
        self.session_store = Some(store);
    }
}

#[cfg(test)]
pub(in crate::branch_panel) mod tests;
