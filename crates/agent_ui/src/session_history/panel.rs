use crate::session_history::view::{Filters, Group, Listing, Scope};
use agent_sessions::{
    SessionCounts, SessionHolder, SessionProvider, SessionSummary, TranscriptSearch, Utterance,
};
use anyhow::Result;
use collections::HashMap;
use editor::Editor;
use gpui::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, Subscription, Task, WeakEntity, Window,
};
use i18n::{mark, t};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use ui::{ContextMenu, IconName, PopoverMenuHandle, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

/// The element group the panel's root declares. Hover-scoped controls inside a
/// row answer to it, so one const rather than a literal per call site.
pub(crate) const PANEL_GROUP: &str = "agent-history-panel";

/// How long typing has to pause before the transcripts are read. Each keystroke
/// inside it replaces the pending search before it has read a byte.
const TRANSCRIPT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

/// What an expanded row has of its session's conversation.
pub(crate) enum Said {
    Reading { _task: Task<()> },
    Read(Vec<Utterance>),
}

/// A search through the transcripts, running or finished.
///
/// Dropping it stops the search: the task stops at its next await, and the
/// flag stops the transcript being read on a background thread mid-file,
/// which dropping a task cannot reach.
pub(crate) struct TranscriptRun {
    pub(crate) search: Arc<TranscriptSearch>,
    _task: Task<()>,
}

impl Drop for TranscriptRun {
    fn drop(&mut self) {
        self.search.cancel();
    }
}

/// Where the expensive per-session numbers are in their journey.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CountState {
    /// A background task is scanning the transcript. The row shows `…`.
    Pending,
    Ready(SessionCounts),
}

/// Past agent sessions, for the project this workspace has open.
///
/// **Scoped to the project on purpose.** Every workspace builds its own panel
/// (`zed::initialize_workspace` observes each new `Workspace`), and the list is
/// filtered by that workspace's own worktree roots — so switching project in the
/// rail switches the history with it, without this panel watching anything.
pub struct AgentHistoryPanel {
    workspace: WeakEntity<Workspace>,
    /// The project this panel lists, held apart from the workspace because the
    /// panel is built inside the workspace's own update, where reading the
    /// workspace back panics.
    project: WeakEntity<project::Project>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) providers: Vec<Arc<dyn SessionProvider>>,
    /// The one sweep of both stores, shared with every other surface that needs
    /// it. Held rather than copied into a field of this panel: a second copy is
    /// a second thing to keep in step, and a second sweep to fill it. Filtering
    /// is a view over the index, recomputed per render.
    pub(crate) store: Entity<crate::SessionStore>,
    /// Whether this panel's project is opened over a remote server, so its
    /// sessions are on that host and nothing about them can be checked here.
    /// Fixed for the life of a project.
    pub(crate) remote: bool,
    pub(crate) counts: HashMap<Arc<str>, CountState>,
    /// Whether each working directory the sessions ran in still exists, as of
    /// the last sweep. Rows read this instead of stating the disk: a render runs
    /// per row per frame, and a stat on a stalled network mount would hold the
    /// window for as long as the mount stalls.
    cwd_alive: HashMap<PathBuf, bool>,
    cwd_check: Option<Task<()>>,
    /// One per row whose menu has been drawn, so a row can tell that its menu is
    /// open. Keyed by session id like `counts`, and dropped with them on refresh.
    menu_handles: HashMap<Arc<str>, PopoverMenuHandle<ContextMenu>>,
    /// The real editor behind the search box. Its text is the filter — read on
    /// render rather than mirrored into a field, so the two cannot disagree.
    pub(crate) filter_editor: Entity<Editor>,
    /// Sessions whose conversation mentions the query although their row does
    /// not, found by `transcript_run`.
    pub(crate) transcript_hits: super::list::TranscriptHits,
    /// The query `transcript_hits` answers, trimmed and lowercased.
    transcript_query: String,
    pub(crate) transcript_run: Option<TranscriptRun>,
    /// Whether `transcript_run` still has transcripts to read.
    pub(crate) searching_transcripts: bool,
    /// Which sections are closed.
    pub(crate) collapsed: collections::HashSet<Group>,
    /// Whether every project's sessions are listed, and how. Remembered.
    pub(crate) scope: Scope,
    pub(crate) filters: Filters,
    pub(crate) expanded_rows: collections::HashSet<Arc<str>>,
    /// The last things said in each expanded row's session, read when the row
    /// was opened and dropped when it is closed.
    pub(crate) excerpts: HashMap<Arc<str>, Said>,
    pub(crate) loading: bool,
    /// A bulk delete is in flight.
    ///
    /// Guards the header's Trash button against a second click while a sweep of
    /// several hundred transcripts is still running -- which would raise a
    /// second confirmation over a list already being emptied, and re-trash
    /// paths the first sweep has taken.
    ///
    /// Per panel, so the same project open in two windows can still run two
    /// sweeps at once. Left that way deliberately: all three halves are
    /// idempotent -- `forget_many` ignores ids the index no longer holds, a
    /// second `fs.trash` of a path already taken fails into `.log_err()`, and a
    /// second `Deletion::Command` re-checks `provider.find` on a non-zero exit
    /// (an already-deleted session's CLI naturally fails a second delete, e.g.
    /// `opencode session delete <already-gone>` exits 1) -- so the worst case
    /// is a wasted attempt, not a corrupt index. A cross-window lock would need
    /// shared state in the store for a race nobody has hit.
    pub(crate) deleting: bool,
    /// Set once the panel has been visible, so a closed panel never touches the
    /// disk: nothing about the history belongs on the startup path.
    loaded_once: bool,
    pub(crate) width: Option<Pixels>,
    /// A variable-height list, not a uniform one: a group header and a session
    /// row are different heights, and `uniform_list` measures the first item and
    /// spaces every row by it — which draws the rows overlapping each other.
    pub(crate) list_state: gpui::ListState,
    _subscriptions: Vec<Subscription>,
}

impl AgentHistoryPanel {
    pub fn new(workspace: &Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = crate::SessionStore::for_project(workspace.project(), cx);
        let remote = workspace.project().read(cx).is_via_remote_server();
        let names = crate::SessionNames::global(cx);
        let filter_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(mark("Search sessions"), window, cx);
            editor
        });
        let subscriptions = vec![
            // A project whose worktrees change while the panel is open must
            // re-filter, and the roots are read straight from the project on every
            // render, so an observe that only notifies is all this needs.
            cx.observe(&workspace.project().clone(), |_, _, cx| cx.notify()),
            cx.subscribe(&filter_editor, |this, _, event, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    this.search_transcripts(cx);
                    cx.notify();
                }
            }),
            // The sweep finishes on the store, not here. Without this the panel
            // would show an empty list until something else happened to notify it.
            //
            // Only a finished sweep ends the wait. The store notifies for a
            // forgotten session too, and one landing mid-sweep that cleared
            // `loading` would re-enable Delete-all over an index the sweep is
            // about to replace.
            // A session renamed in a tab is listed under that name here.
            cx.observe(&names, |_, _, cx| cx.notify()),
            // A row says whether a tab has its session open, so a tab opening
            // or closing redraws the list.
            crate::agent_tabs::observe_tabs(cx, |_, cx| cx.notify()),
            cx.observe(&store, |this, store, cx| {
                if !store.read(cx).is_scanning() {
                    this.loading = false;
                    this.check_working_directories(cx);
                }
                cx.notify();
            }),
        ];
        let mut panel = Self {
            filter_editor,
            _subscriptions: subscriptions,
            workspace: workspace.weak_handle(),
            project: workspace.project().downgrade(),
            focus_handle: cx.focus_handle(),
            providers: agent_sessions::default_providers(),
            store,
            remote,
            counts: HashMap::default(),
            cwd_alive: HashMap::default(),
            cwd_check: None,
            menu_handles: HashMap::default(),
            transcript_hits: Default::default(),
            transcript_query: String::new(),
            transcript_run: None,
            searching_transcripts: false,
            collapsed: Default::default(),
            scope: Scope::load(cx),
            filters: Filters::default(),
            expanded_rows: Default::default(),
            excerpts: HashMap::default(),
            loading: false,
            deleting: false,
            loaded_once: false,
            width: None,
            list_state: gpui::ListState::new(0, gpui::ListAlignment::Top, px(400.)),
        };
        panel.check_working_directories(cx);
        panel
    }

    /// Whether the directory a session ran in is there. A directory not checked
    /// yet reads as present: the controls it gates re-check in the background
    /// before they act, and a row that flashed "gone" until the check landed
    /// would be wrong more often than not.
    pub(crate) fn cwd_alive(&self, cwd: &std::path::Path) -> bool {
        self.cwd_alive.get(cwd).copied().unwrap_or(true)
    }

    /// Stats every distinct working directory in the index on the background
    /// executor and keeps the answers. Replaces the previous answers outright,
    /// so the map never holds more than the index does.
    fn check_working_directories(&mut self, cx: &mut Context<Self>) {
        let directories: Vec<PathBuf> = self
            .sessions(cx)
            .iter()
            .map(|session| session.cwd.clone())
            .collect::<collections::HashSet<_>>()
            .into_iter()
            .collect();
        let checked = if self.remote {
            // The directories are the remote host's, so only it can say. An
            // empty index asks nothing: a request with nothing in it is still
            // a request on the wire.
            let Some(host) = self.remote_host(cx).filter(|_| !directories.is_empty()) else {
                self.cwd_alive.clear();
                return;
            };
            let answer = host.directories_exist(directories.clone(), cx);
            cx.background_spawn(async move {
                match answer.await {
                    Ok(exists) => directories.into_iter().zip(exists).collect(),
                    Err(error) => {
                        log::warn!(
                            "checking session directories on the remote host failed: {error:#}"
                        );
                        HashMap::default()
                    }
                }
            })
        } else {
            cx.background_spawn(async move {
                directories
                    .into_iter()
                    .map(|directory| {
                        let exists = super::actions::directory_exists(&directory);
                        (directory, exists)
                    })
                    .collect::<HashMap<_, _>>()
            })
        };
        self.cwd_check = Some(cx.spawn(async move |this, cx| {
            let checked = checked.await;
            this.update(cx, |this, cx| {
                this.cwd_alive = checked;
                cx.notify();
            })
            .log_err();
        }));
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            cx.new(|cx| Self::new(workspace, window, cx))
        })
    }

    /// The worktree roots of this panel's own project.
    ///
    /// The list shows only sessions that ran inside one of these. A workspace with
    /// no worktree yet (a fresh window) shows nothing rather than everything —
    /// "every session on this machine" is not what the panel is for.
    pub(crate) fn project_roots(&self, cx: &App) -> Vec<PathBuf> {
        let Some(project) = self.project.upgrade() else {
            return Vec::new();
        };
        project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect()
    }

    /// What decides which sessions are listed and under what, as of now.
    pub(crate) fn listing(&self, cx: &App) -> Listing {
        Listing {
            roots: self.project_roots(cx),
            scope: if self.offers_every_project(cx) {
                self.scope
            } else {
                Scope::default()
            },
            filters: self.filters,
            open: if self.filters.in_a_tab.is_some() {
                crate::agent_tabs::open_sessions(cx)
            } else {
                Default::default()
            },
            today: super::view::day_of(SystemTime::now()),
        }
    }

    /// Whether every project's sessions can be listed here. A remote project's
    /// list is its host's, and a shared one's is a collaborator's: a folder
    /// there is not one this window can open by its path.
    pub(crate) fn offers_every_project(&self, cx: &App) -> bool {
        !self.remote
            && self
                .project
                .upgrade()
                .is_some_and(|project| project.read(cx).is_local())
    }

    pub(crate) fn lists_every_project(&self, cx: &App) -> bool {
        self.scope.every_project && self.offers_every_project(cx)
    }

    pub(crate) fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        scope.save(cx).detach();
        self.restart_search(cx);
    }

    pub(crate) fn set_filters(&mut self, filters: Filters, cx: &mut Context<Self>) {
        if self.filters == filters {
            return;
        }
        self.filters = filters;
        self.restart_search(cx);
    }

    /// Searches again for the same query, over what is listed now.
    fn restart_search(&mut self, cx: &mut Context<Self>) {
        self.transcript_query.clear();
        self.transcript_hits.clear();
        self.transcript_run = None;
        self.searching_transcripts = false;
        self.search_transcripts(cx);
        cx.notify();
    }

    /// Asks the shared store for a fresh sweep. The result arrives through the
    /// observe registered in `new`, not through a task owned here -- two panels
    /// asking at once must still cost one sweep.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.counts.clear();
        self.menu_handles.clear();
        self.excerpts.clear();
        self.expanded_rows.clear();
        self.store.update(cx, |store, cx| store.refresh(cx));
    }

    /// Every session both stores can see, unfiltered.
    pub(crate) fn sessions<'a>(&self, cx: &'a App) -> &'a [agent_sessions::SessionSummary] {
        self.store.read(cx).index().sessions()
    }

    /// Fetch the counts for one session, once.
    ///
    /// Called from the list for rows that are actually on screen. The `Pending`
    /// mark is what keeps a fast scroll from spawning the same scan repeatedly.
    pub(crate) fn ensure_counts(&mut self, session: &SessionSummary, cx: &mut Context<Self>) {
        if self.counts.contains_key(&session.id) {
            return;
        }
        let counting = if self.remote {
            let Some(host) = self.remote_host(cx) else {
                return;
            };
            host.counts(session, cx)
        } else {
            let Some(provider) = self
                .providers
                .iter()
                .find(|provider| provider.agent() == session.agent)
                .cloned()
            else {
                return;
            };
            let session = session.clone();
            cx.background_spawn(async move { provider.counts(&session) })
        };
        self.counts.insert(session.id.clone(), CountState::Pending);
        let id = session.id.clone();
        cx.spawn(async move |this, cx| {
            let counts = counting.await;
            this.update(cx, |this, cx| {
                match counts {
                    Ok(counts) => {
                        this.counts.insert(id, CountState::Ready(counts));
                    }
                    Err(error) => {
                        log::warn!("counting a session failed: {error}");
                        this.counts
                            .insert(id, CountState::Ready(SessionCounts::default()));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Starts reading the transcripts of the listed sessions for the query
    /// in the search box, replacing any search already running.
    ///
    /// Only sessions whose row does not already match are read, newest first,
    /// one per background task so each hit shows as soon as it is found. A
    /// remote project's transcripts are on its host, which offers no search,
    /// so its list filters by the rows alone.
    fn search_transcripts(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let needle = query.trim().to_lowercase();
        if needle == self.transcript_query {
            return;
        }
        self.transcript_query = needle;
        self.transcript_hits.clear();
        self.transcript_run = None;
        self.searching_transcripts = false;
        if self.remote {
            return;
        }
        let Some(search) = TranscriptSearch::new(&query).map(Arc::new) else {
            return;
        };

        let listing = self.listing(cx);
        let names = crate::SessionNames::try_global(cx);
        let names = names.as_ref().map(|names| names.read(cx));
        let candidates: Vec<(SessionSummary, Arc<dyn SessionProvider>)> = self
            .sessions(cx)
            .iter()
            .filter(|session| listing.keeps(session))
            .filter(|session| {
                let name = names.and_then(|names| names.name(&session.id));
                !super::list::matches(session, name, search.needle())
            })
            .filter_map(|session| Some((session.clone(), self.provider_for(session)?)))
            .collect();
        if candidates.is_empty() {
            return;
        }

        self.searching_transcripts = true;
        let task = cx.spawn({
            let search = search.clone();
            async move |this, cx| {
                cx.background_executor()
                    .timer(TRANSCRIPT_SEARCH_DEBOUNCE)
                    .await;
                for (session, provider) in candidates {
                    if search.is_cancelled() {
                        return;
                    }
                    let found = cx
                        .background_spawn({
                            let search = search.clone();
                            let session = session.clone();
                            async move { provider.search_transcript(&session, &search) }
                        })
                        .await;
                    match found {
                        Ok(Some(hit)) => {
                            let shown = this.update(cx, |this, cx| {
                                this.transcript_hits
                                    .insert((session.agent, session.id), hit.snippet.into());
                                cx.notify();
                            });
                            if shown.is_err() {
                                return;
                            }
                        }
                        Ok(None) => {}
                        Err(error) => log::warn!(
                            "searching the {} session {} failed: {error:#}",
                            session.agent.label(),
                            session.id
                        ),
                    }
                }
                this.update(cx, |this, cx| {
                    this.searching_transcripts = false;
                    cx.notify();
                })
                .ok();
            }
        });
        self.transcript_run = Some(TranscriptRun {
            search,
            _task: task,
        });
    }

    /// Opens or closes a row. Opening one reads the end of its transcript in
    /// the background; nothing is started for it.
    pub(crate) fn toggle_row(&mut self, session: &SessionSummary, cx: &mut Context<Self>) {
        if self.expanded_rows.remove(&session.id) {
            self.excerpts.remove(&session.id);
        } else {
            self.expanded_rows.insert(session.id.clone());
            self.read_excerpt(session, cx);
        }
        cx.notify();
    }

    fn read_excerpt(&mut self, session: &SessionSummary, cx: &mut Context<Self>) {
        // A remote session's transcript is on its host, which offers no
        // excerpt.
        if self.remote {
            return;
        }
        let Some(provider) = self.provider_for(session) else {
            return;
        };
        let id = session.id.clone();
        let session = session.clone();
        let reading = cx.spawn(async move |this, cx| {
            let said = cx
                .background_spawn({
                    let session = session.clone();
                    async move { provider.recent(&session) }
                })
                .await;
            let said = said.unwrap_or_else(|error| {
                log::warn!(
                    "reading the {} session {} failed: {error:#}",
                    session.agent.label(),
                    session.id
                );
                Vec::new()
            });
            this.update(cx, |this, cx| {
                this.excerpts.insert(session.id, Said::Read(said));
                cx.notify();
            })
            .log_err();
        });
        self.excerpts.insert(id, Said::Reading { _task: reading });
    }

    /// The handle behind one row's ellipsis menu, made on first ask.
    pub(crate) fn menu_handle(&mut self, session_id: &Arc<str>) -> PopoverMenuHandle<ContextMenu> {
        self.menu_handles
            .entry(session_id.clone())
            .or_default()
            .clone()
    }

    pub(crate) fn provider_for(
        &self,
        session: &SessionSummary,
    ) -> Option<Arc<dyn SessionProvider>> {
        self.providers
            .iter()
            .find(|provider| provider.agent() == session.agent)
            .cloned()
    }

    /// The account `session` ran under, when its agent has several. A remote
    /// project's agents know none.
    pub(crate) fn account_label(&self, session: &SessionSummary) -> Option<SharedString> {
        if self.remote {
            return None;
        }
        agent_sessions::session_holder(session.agent, &session.id).map(holder_label)
    }

    pub(crate) fn workspace(&self) -> &WeakEntity<Workspace> {
        &self.workspace
    }

    /// This panel's own project's connection to its remote host. Asked per
    /// request rather than kept: the shared store must not hold a connection
    /// this project has closed, and neither should anything else.
    fn remote_host(&self, cx: &App) -> Option<project::agent_session_host::RemoteSessionHost> {
        self.project.upgrade()?.read(cx).remote_session_host(cx)
    }

    /// Whether this machine's file manager can show a session's paths. A
    /// remote host's paths name nothing here, except on a WSL distro this
    /// machine can reach through its `\\wsl$` share -- the same rule the
    /// project panel's reveal follows.
    pub(crate) fn can_reveal(&self, cx: &App) -> bool {
        let wsl_with_interop = self.remote
            && self
                .project
                .upgrade()
                .is_some_and(|project| project.read(cx).is_via_wsl_with_host_interop(cx));
        reveal_reaches_the_path(self.remote, wsl_with_interop)
    }

    pub(crate) fn query(&self, cx: &App) -> String {
        self.filter_editor.read(cx).text(cx)
    }

    /// Stores whose absence the list should mention rather than hide.
    ///
    /// A remote host's stores are named by its last sweep: asking the
    /// providers here would stat this machine's home instead of the host's.
    pub(crate) fn unavailable(&self, cx: &App) -> Vec<(&'static str, String)> {
        if self.remote {
            return self
                .store
                .read(cx)
                .unavailable()
                .iter()
                .map(|(agent, reason)| (agent.label(), reason.clone()))
                .collect();
        }
        self.providers
            .iter()
            .filter_map(|provider| match provider.availability() {
                agent_sessions::Availability::Ready => None,
                agent_sessions::Availability::Unavailable(reason) => {
                    Some((provider.agent().label(), reason))
                }
            })
            .collect()
    }
}

pub(crate) fn holder_label(holder: SessionHolder) -> SharedString {
    match holder {
        SessionHolder::Own => t("Own sign-in").into(),
        SessionHolder::Account(account) => account.label.into(),
    }
}

/// [`AgentHistoryPanel::can_reveal`], given the two facts it reads.
pub(crate) fn reveal_reaches_the_path(remote: bool, wsl_with_interop: bool) -> bool {
    !remote || wsl_with_interop
}

impl EventEmitter<PanelEvent> for AgentHistoryPanel {}

impl Focusable for AgentHistoryPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for AgentHistoryPanel {
    fn persistent_name() -> &'static str {
        "Agent History"
    }

    fn panel_key() -> &'static str {
        "AgentHistoryPanel"
    }

    /// The tool column, opposite the rail. Pinned for the same reason the project
    /// panel is: the button that opens it lives in that column's own header, and a
    /// panel that could wander away from its button is a panel you cannot find.
    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        DockPosition::Right
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Right)
    }

    /// Ignored, like the project panel's.
    fn set_position(
        &mut self,
        _position: DockPosition,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        self.width.unwrap_or(px(420.))
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::Astroid)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some(t("Agent History"))
    }

    /// Named in the dock's own header strip, beside the panel switcher, as the
    /// project panel is; the panel draws no second strip of its own.
    fn header_title(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some(t("Sessions"))
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(zode_actions::agent::ToggleHistory)
    }

    /// Closed until asked for. Opening it is what makes it read the disk.
    fn starts_open(&self, _window: &Window, _cx: &App) -> bool {
        false
    }

    /// After the project panel, so the tool column still opens on the file tree.
    fn activation_priority(&self) -> u32 {
        5
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if active && !self.loaded_once {
            self.loaded_once = true;
            self.refresh(cx);
        }
    }
}
