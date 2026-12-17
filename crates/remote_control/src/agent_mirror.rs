//! Watches every agent tab and turns what it says about itself into the
//! summaries a remote device lists.
//!
//! Modelled on `agent_notify`: tabs are found through `observe_new` and
//! followed through their own events, and nothing in here owns a tab. The
//! internal types never leave this file -- what goes over the wire is
//! `AgentSummary`, so the wire format does not depend on them.
//!
//! Finding tabs is always on and costs a weak handle each. Following them is
//! only on while remote control is, so a Zode that has the feature switched
//! off carries no subscription and does no work per tab event.

use std::collections::HashMap;

use agent_sessions::AgentKind;
use agent_ui::{AgentView, AgentViewEvent};
use gpui::{App, Context, EntityId, EventEmitter, Subscription, WeakEntity};
use project::builtin_agent;
use remote_relay_protocol::{AgentStatus, AgentSummary};
use util::ResultExt as _;

use crate::{
    project_place::{Place, Places, observe_folder_changes},
    session_history::{tab_session_id, wire_agent},
};

/// The id a terminal is listed and attached under.
pub fn terminal_id(entity_id: EntityId) -> String {
    format!("terminal-{}", entity_id.as_u64())
}

pub(crate) fn agent_id_without_terminal(entity_id: EntityId) -> String {
    format!("agent-{}", entity_id.as_u64())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentMirrorEvent {
    /// A tab appeared or one of its fields changed.
    Changed(AgentSummary),
    Removed {
        id: String,
    },
}

struct Tracked {
    view: WeakEntity<AgentView>,
    last: Option<AgentSummary>,
    /// The folder the tab was last found in, and what it was found from, so
    /// the folders are only looked through again when that changes.
    place: Option<(PlaceKey, Option<Place>)>,
    /// Present only while mirroring is on.
    following: Vec<Subscription>,
    _release: Subscription,
}

pub struct AgentMirror {
    agents: HashMap<EntityId, Tracked>,
    active: bool,
    /// Counts the folders opened and closed in any window, so a tab's folder
    /// is looked for again once the folders it could be in have changed.
    folders_generation: u64,
    _observe_new: Subscription,
    _observe_projects: Subscription,
}

impl EventEmitter<AgentMirrorEvent> for AgentMirror {}

/// How a tab reads from the other side of the world.
///
/// A tab with no terminal is one that has not started or has handed its
/// terminal back, and neither is "finished" in a way worth announcing; one
/// whose CLI is no longer running is.
pub(crate) fn status_for(
    has_terminal: bool,
    working: bool,
    answering: bool,
    awaiting_approval: bool,
) -> AgentStatus {
    if !has_terminal {
        AgentStatus::Idle
    } else if !working {
        AgentStatus::Finished
    } else if awaiting_approval {
        AgentStatus::WaitingForInput
    } else if answering {
        AgentStatus::Working
    } else {
        AgentStatus::Idle
    }
}

/// What decides the folder a tab is in: the directory its CLI runs in, the
/// one it was opened to start in, and which folders are open.
#[derive(Clone, PartialEq, Eq)]
struct PlaceKey {
    running_in: Option<std::path::PathBuf>,
    start_in: Option<std::path::PathBuf>,
    folders_generation: u64,
}

impl PlaceKey {
    fn of(view: &AgentView, folders_generation: u64, cx: &App) -> Self {
        Self {
            folders_generation,
            running_in: view.terminal().and_then(|terminal_view| {
                terminal_view
                    .read(cx)
                    .terminal()
                    .read(cx)
                    .working_directory()
            }),
            start_in: view.start_in().map(Into::into),
        }
    }

    fn find(&self, view: &AgentView, places: &Places) -> Option<Place> {
        places.of_item(
            Some(view.workspace().entity_id()),
            self.running_in.iter().chain(self.start_in.iter()),
        )
    }
}

fn summarize(view: &AgentView, view_id: EntityId, place: Option<Place>, cx: &App) -> AgentSummary {
    let terminal_entity = view
        .terminal()
        .map(|terminal_view| terminal_view.read(cx).terminal().entity_id());
    let agent = view.agent_id();
    let name = builtin_agent(agent.as_ref())
        .map(|builtin| builtin.display_name.to_string())
        .unwrap_or_else(|| agent.to_string());
    AgentSummary {
        // A tab that has a terminal is listed under the terminal's id, so a
        // device can attach to what it sees without a second lookup.
        id: terminal_entity.map_or_else(|| agent_id_without_terminal(view_id), terminal_id),
        name,
        status: status_for(
            terminal_entity.is_some(),
            view.is_working(cx),
            view.is_answering(),
            view.awaiting_approval(),
        ),
        title: Some(view.tab_label().to_string()),
        session_id: view
            .session_id()
            .map(|id| tab_session_id(&view.workspace(), id, cx)),
        agent: AgentKind::from_builtin_agent_id(agent.as_ref())
            .map(|kind| wire_agent(kind).to_string()),
        worktree_id: place.as_ref().map(|place| place.worktree_id.clone()),
        project: place.map(|place| place.project),
    }
}

impl AgentMirror {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Held weakly: the callback lives as long as the app does, and the
        // subscription that would end it is a field of this very entity.
        let this = cx.weak_entity();
        let observe_new = cx.observe_new::<AgentView>(move |_view, window, cx| {
            if window.is_none() {
                // A view with no window is not on anyone's screen.
                return;
            }
            let view = cx.entity();
            this.update(cx, |this, cx| this.track(view, cx)).log_err();
        });
        let observe_projects = observe_folder_changes(Self::folders_changed, cx);
        Self {
            agents: HashMap::default(),
            active: false,
            folders_generation: 0,
            _observe_new: observe_new,
            _observe_projects: observe_projects,
        }
    }

    fn track(&mut self, view: gpui::Entity<AgentView>, cx: &mut Context<Self>) {
        let id = view.entity_id();
        if self.agents.contains_key(&id) {
            return;
        }
        // `observe_new` fires while the view is still being built, and reading
        // it then panics. Nothing here needs it until the build is over, so
        // the first read is deferred and everything else goes through events.
        let release = cx.observe_release(&view, move |this, _view, cx| this.untrack(id, cx));
        self.agents.insert(
            id,
            Tracked {
                view: view.downgrade(),
                last: None,
                place: None,
                following: Vec::new(),
                _release: release,
            },
        );
        if self.active {
            let weak = cx.weak_entity();
            let view = view.downgrade();
            cx.defer(move |cx| {
                weak.update(cx, |this, cx| this.follow(id, view, cx))
                    .log_err();
            });
        }
    }

    fn untrack(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let Some(tracked) = self.agents.remove(&id) else {
            return;
        };
        if let Some(last) = tracked.last {
            cx.emit(AgentMirrorEvent::Removed { id: last.id });
        }
    }

    /// Starts following tabs, existing and future. Idempotent.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if self.active {
            return;
        }
        self.active = true;
        let known: Vec<(EntityId, WeakEntity<AgentView>)> = self
            .agents
            .iter()
            .map(|(id, tracked)| (*id, tracked.view.clone()))
            .collect();
        let weak = cx.weak_entity();
        cx.defer(move |cx| {
            for (id, view) in known {
                weak.update(cx, |this, cx| this.follow(id, view, cx))
                    .log_err();
            }
        });
    }

    /// Stops following. Tabs stay known; their last summaries are forgotten so
    /// the next activation reports everything afresh.
    pub fn deactivate(&mut self) {
        self.active = false;
        for tracked in self.agents.values_mut() {
            tracked.following.clear();
            tracked.last = None;
            tracked.place = None;
        }
    }

    fn follow(&mut self, id: EntityId, view: WeakEntity<AgentView>, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        let Some(entity) = view.upgrade() else {
            return;
        };
        let Some(tracked) = self.agents.get_mut(&id) else {
            return;
        };
        if !tracked.following.is_empty() {
            return;
        }
        tracked.following = vec![
            cx.subscribe(
                &entity,
                |this, view, event: &AgentViewEvent, cx| match event {
                    AgentViewEvent::UpdateTab
                    | AgentViewEvent::Activity
                    | AgentViewEvent::Turn(_)
                    | AgentViewEvent::Attention => this.refresh(view.entity_id(), cx),
                    AgentViewEvent::Close => {}
                },
            ),
            // A tab's terminal arrives, and is replaced, through plain
            // notifications rather than an event of its own.
            cx.observe(&entity, |this, view, cx| this.refresh(view.entity_id(), cx)),
        ];
        self.refresh(id, cx);
    }

    /// Reports every followed tab again once the folders open have changed:
    /// one may now be in a folder opened deeper, or out of one that closed.
    fn folders_changed(&mut self, cx: &mut Context<Self>) {
        self.folders_generation += 1;
        if !self.active {
            return;
        }
        let places = Places::gather(cx);
        let ids: Vec<EntityId> = self.agents.keys().copied().collect();
        for id in ids {
            self.refresh_in(id, Some(&places), cx);
        }
    }

    fn refresh(&mut self, id: EntityId, cx: &mut Context<Self>) {
        self.refresh_in(id, None, cx);
    }

    /// Reports the tab if it changed, looking through `places`, or gathering
    /// them, only when what decides its folder has changed.
    fn refresh_in(&mut self, id: EntityId, places: Option<&Places>, cx: &mut Context<Self>) {
        let Some(tracked) = self.agents.get(&id) else {
            return;
        };
        if tracked.following.is_empty() {
            return;
        }
        let Some(view) = tracked.view.upgrade() else {
            return;
        };
        let key = PlaceKey::of(view.read(cx), self.folders_generation, cx);
        let place = match (&tracked.place, places) {
            (Some((known, place)), _) if *known == key => place.clone(),
            (_, Some(places)) => key.find(view.read(cx), places),
            (_, None) => key.find(view.read(cx), &Places::gather(cx)),
        };
        let summary = summarize(view.read(cx), id, place.clone(), cx);
        let Some(tracked) = self.agents.get_mut(&id) else {
            return;
        };
        tracked.place = Some((key, place));
        if tracked.last.as_ref() == Some(&summary) {
            return;
        }
        let renamed_from = tracked
            .last
            .replace(summary.clone())
            .filter(|previous| previous.id != summary.id);
        if let Some(previous) = renamed_from {
            // The terminal behind the tab changed, so the old listing is gone.
            cx.emit(AgentMirrorEvent::Removed { id: previous.id });
        }
        cx.emit(AgentMirrorEvent::Changed(summary));
    }

    /// The id a tab running `session_id` -- as a device knows it, with its
    /// host -- is listed under, if one is.
    ///
    /// Running, not merely open: a tab whose CLI ended is a screen of scrollback
    /// that nothing writes to any more, and resuming the session must still
    /// start it. `is_working` is only true while the CLI's terminal task runs,
    /// so it is also what says the tab has a terminal a device can attach to.
    /// With two such tabs the older one is named, so the answer does not move
    /// between calls.
    pub fn running_agent_for_session(&self, session_id: &str, cx: &App) -> Option<String> {
        self.agents
            .iter()
            .filter_map(|(id, tracked)| {
                let view = tracked.view.upgrade()?;
                let view = view.read(cx);
                if !view.is_working(cx) {
                    return None;
                }
                // Only the id and the session are read, so no folder is looked up.
                let summary = summarize(view, *id, None, cx);
                (summary.session_id.as_deref() == Some(session_id)).then_some((*id, summary.id))
            })
            .min_by_key(|(id, _)| id.as_u64())
            .map(|(_, listed_as)| listed_as)
    }

    /// The id the tab `view` is listed under, as it reads now, or as it was
    /// last listed if it has gone.
    pub fn agent_id_of(&self, view: EntityId, cx: &App) -> Option<String> {
        let tracked = self.agents.get(&view)?;
        match tracked.view.upgrade() {
            Some(entity) => Some(summarize(entity.read(cx), view, None, cx).id),
            None => tracked.last.as_ref().map(|summary| summary.id.clone()),
        }
    }

    /// Every tab as it reads right now, in a stable order.
    pub fn summaries(&self, cx: &App) -> Vec<AgentSummary> {
        let places = Places::gather(cx);
        let mut summaries: Vec<(EntityId, AgentSummary)> = self
            .agents
            .iter()
            .filter_map(|(id, tracked)| {
                let view = tracked.view.upgrade()?;
                let view = view.read(cx);
                let place = PlaceKey::of(view, self.folders_generation, cx).find(view, &places);
                Some((*id, summarize(view, *id, place, cx)))
            })
            .collect();
        summaries.sort_by_key(|(id, _)| id.as_u64());
        summaries.into_iter().map(|(_, summary)| summary).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_ui::AgentView;
    use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use settings::Settings as _;
    use std::cell::RefCell;
    use std::rc::Rc;
    use workspace::Workspace;

    #[test]
    fn a_status_reads_from_the_four_facts_about_a_tab() {
        use AgentStatus::*;
        assert_eq!(status_for(false, false, false, false), Idle, "not started");
        assert_eq!(
            status_for(true, false, false, false),
            Finished,
            "its CLI ended"
        );
        assert_eq!(
            status_for(true, true, false, false),
            Idle,
            "alive, at its prompt"
        );
        assert_eq!(status_for(true, true, true, false), Working);
        assert_eq!(
            status_for(true, true, true, true),
            WaitingForInput,
            "a dialog beats activity"
        );
        assert_eq!(status_for(true, true, false, true), WaitingForInput);
        assert_eq!(
            status_for(true, false, false, true),
            Finished,
            "a dead CLI waits for nothing"
        );
    }

    fn init_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            project::DisableAiSettings::register(cx);
        });
    }

    async fn workspace(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
        init_settings(cx);
        let fs = fs::FakeFs::new(cx.executor());
        let project = project::Project::test(fs, [], cx).await;
        let (multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
        (workspace, cx)
    }

    struct Recorded {
        events: Rc<RefCell<Vec<AgentMirrorEvent>>>,
        _subscription: Subscription,
    }

    fn record(mirror: &Entity<AgentMirror>, cx: &mut VisualTestContext) -> Recorded {
        let events = Rc::new(RefCell::new(Vec::new()));
        let subscription = cx.update(|_, cx| {
            let events = events.clone();
            cx.subscribe(mirror, move |_, event: &AgentMirrorEvent, _| {
                events.borrow_mut().push(event.clone());
            })
        });
        Recorded {
            events,
            _subscription: subscription,
        }
    }

    fn open_tab(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<AgentView> {
        workspace.update_in(cx, |workspace, window, cx| {
            AgentView::open(workspace, project::CLAUDE_CODE_AGENT_ID, None, window, cx);
        });
        cx.run_until_parked();
        workspace
            .read_with(cx, |workspace, cx| {
                workspace.items_of_type::<AgentView>(cx).next()
            })
            .expect("the tab opened")
    }

    #[gpui::test]
    fn the_mirror_is_released_when_nothing_else_holds_it(cx: &mut TestAppContext) {
        let mirror = cx.new(AgentMirror::new);
        let weak = mirror.downgrade();
        drop(mirror);
        cx.run_until_parked();
        assert!(
            weak.upgrade().is_none(),
            "the callback that finds new tabs must not keep the mirror alive"
        );
    }

    #[gpui::test]
    async fn tabs_are_listed_whether_or_not_the_mirror_is_following(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let _tab = open_tab(&workspace, cx);

        let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].name, "Claude Code");
        assert_eq!(summaries[0].status, AgentStatus::Idle);
        assert!(
            summaries[0].id.starts_with("agent-"),
            "no terminal yet: {}",
            summaries[0].id
        );
    }

    #[gpui::test]
    async fn an_inactive_mirror_follows_nothing(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let recorded = record(&mirror, cx);
        let tab = open_tab(&workspace, cx);
        tab.update(cx, |tab, cx| tab.simulate_cli_alive(true, cx));
        cx.run_until_parked();
        assert!(recorded.events.borrow().is_empty());
        mirror.read_with(cx, |mirror, _| {
            assert!(
                mirror
                    .agents
                    .values()
                    .all(|tracked| tracked.following.is_empty())
            );
        });
    }

    #[gpui::test]
    async fn changes_are_reported_once_each_while_active(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let tab = open_tab(&workspace, cx);
        let recorded = record(&mirror, cx);
        mirror.update(cx, |mirror, cx| mirror.activate(cx));
        cx.run_until_parked();

        let first = recorded.events.borrow().clone();
        assert_eq!(
            first.len(),
            1,
            "the starting state is reported on activation"
        );
        assert!(
            matches!(&first[0], AgentMirrorEvent::Changed(summary) if summary.status == AgentStatus::Idle)
        );

        tab.update(cx, |tab, cx| tab.simulate_approval(true, cx));
        cx.run_until_parked();
        tab.update(cx, |tab, cx| tab.simulate_approval(true, cx));
        cx.run_until_parked();

        let events = recorded.events.borrow().clone();
        // No terminal in this tab, so a dialog does not change what it reads
        // as; the point is that nothing is said twice for the same answer.
        let changes: Vec<_> = events
            .iter()
            .filter(|event| matches!(event, AgentMirrorEvent::Changed(_)))
            .collect();
        assert_eq!(changes.len(), 1, "{events:?}");
    }

    #[gpui::test]
    async fn a_tab_that_goes_away_is_reported_as_removed(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let tab = open_tab(&workspace, cx);
        let recorded = record(&mirror, cx);
        mirror.update(cx, |mirror, cx| mirror.activate(cx));
        cx.run_until_parked();
        let id = match &recorded.events.borrow()[0] {
            AgentMirrorEvent::Changed(summary) => summary.id.clone(),
            other => panic!("unexpected {other:?}"),
        };

        // The release observer is gpui's to fire; what is this module's is
        // what it does when it does.
        mirror.update(cx, |mirror, cx| mirror.untrack(tab.entity_id(), cx));
        assert!(
            recorded
                .events
                .borrow()
                .contains(&AgentMirrorEvent::Removed { id }),
            "{:?}",
            recorded.events.borrow()
        );
        assert!(mirror.read_with(cx, |mirror, cx| mirror.summaries(cx).is_empty()));
    }

    fn open_session_tab(
        workspace: &Entity<Workspace>,
        agent: &str,
        session_id: Option<&str>,
        cx: &mut VisualTestContext,
    ) -> Entity<AgentView> {
        let before = workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<AgentView>(cx).count()
        });
        workspace.update_in(cx, |workspace, window, cx| {
            let intent = session_id.map_or(agent_ui::SessionIntent::Untracked, |id| {
                agent_ui::SessionIntent::Tracked(id.to_string().into())
            });
            AgentView::open_tracked(
                workspace,
                agent,
                agent_ui::SessionOrigin::new(intent, Some("A past conversation")),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            let tabs: Vec<_> = workspace.items_of_type::<AgentView>(cx).collect();
            assert_eq!(tabs.len(), before + 1, "the tab opened");
            tabs.into_iter()
                .max_by_key(|tab| tab.entity_id().as_u64())
                .expect("a tab")
        })
    }

    const SESSION: &str = "0d6c6a52-9a3f-4a51-9f0e-6c1b2a3d4e5f";

    #[gpui::test]
    async fn a_summary_says_which_session_and_which_agent_the_tab_runs(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        open_session_tab(&workspace, "claude-acp", Some(SESSION), cx);
        open_session_tab(&workspace, "codex-acp", None, cx);

        let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].session_id.as_deref(), Some(SESSION));
        assert_eq!(summaries[0].agent.as_deref(), Some("claude"));
        assert_eq!(summaries[1].session_id, None, "an untracked tab has no id");
        assert_eq!(summaries[1].agent.as_deref(), Some("codex"));
    }

    #[gpui::test]
    async fn only_a_tab_whose_cli_runs_counts_as_running_its_session(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let tab = open_session_tab(&workspace, "claude-acp", Some(SESSION), cx);
        let running = |cx: &mut VisualTestContext, id: &str| {
            mirror.read_with(cx, |mirror, cx| mirror.running_agent_for_session(id, cx))
        };

        assert_eq!(running(cx, SESSION), None, "not started");
        tab.update(cx, |tab, cx| tab.simulate_cli_alive(true, cx));
        let listed_as = running(cx, SESSION).expect("its CLI runs");
        let summaries = mirror.read_with(cx, |mirror, cx| mirror.summaries(cx));
        assert_eq!(listed_as, summaries[0].id);
        assert_eq!(running(cx, "another-session"), None);

        tab.update(cx, |tab, cx| tab.simulate_cli_alive(false, cx));
        assert_eq!(running(cx, SESSION), None, "its CLI ended");
    }

    #[gpui::test]
    async fn a_tab_with_no_session_runs_no_session(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let tab = open_session_tab(&workspace, "codex-acp", None, cx);
        tab.update(cx, |tab, cx| tab.simulate_cli_alive(true, cx));
        assert_eq!(
            mirror.read_with(cx, |mirror, cx| mirror.running_agent_for_session("", cx)),
            None
        );
    }

    #[gpui::test]
    async fn with_two_tabs_on_one_session_the_older_is_named(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let older = open_session_tab(&workspace, "claude-acp", Some(SESSION), cx);
        let newer = open_session_tab(&workspace, "claude-acp", Some(SESSION), cx);
        for tab in [&older, &newer] {
            tab.update(cx, |tab, cx| tab.simulate_cli_alive(true, cx));
        }
        let listed_as = mirror
            .read_with(cx, |mirror, cx| {
                mirror.running_agent_for_session(SESSION, cx)
            })
            .expect("running");
        assert_eq!(listed_as, agent_id_without_terminal(older.entity_id()));
    }

    #[gpui::test]
    async fn deactivating_forgets_what_was_said(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        let mirror = cx.update(|_, cx| cx.new(AgentMirror::new));
        let _tab = open_tab(&workspace, cx);
        let recorded = record(&mirror, cx);
        mirror.update(cx, |mirror, cx| mirror.activate(cx));
        cx.run_until_parked();
        mirror.update(cx, |mirror, _| mirror.deactivate());
        mirror.update(cx, |mirror, cx| mirror.activate(cx));
        cx.run_until_parked();
        assert_eq!(
            recorded.events.borrow().len(),
            2,
            "a fresh activation says everything again"
        );
    }
}
