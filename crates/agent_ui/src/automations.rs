//! Starts agents on a schedule, or when an issue or pull request is opened,
//! for as long as Zode runs. What is due and what is new is decided in
//! `agent_toolkit::automations`; this acts on it.
//!
//! The list is shared with every other Zode that is open, such as one of
//! another release channel. One of them runs it, the first to claim it, and
//! all of them can change it.
//!
//! An agent started here asks for permission as usual, whatever its checkout
//! is set to: nobody is there to have chosen otherwise for this run.

use std::{
    cell::Cell,
    fs::File,
    path::{Path, PathBuf},
    process::Stdio,
    rc::Rc,
    time::Duration,
};

use agent_toolkit::automations::{
    self, Automation, Automations, Cause, Due, End, EndedHow, Item, Run, RunStatus, RunWorktree,
    Trigger, check_repo,
};
use anyhow::{Context as _, Result, bail, ensure};
use chrono::{DateTime, Local, Utc};
use collections::{HashMap, HashSet};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Subscription, Task,
    WeakEntity,
};
use i18n::{Message, mark, t, tr, tr_message};
use project::AgentId;
use serde::Deserialize;
use util::ResultExt as _;
use workspace::{AppState, MultiWorkspace, OpenOptions, Workspace};

use crate::{
    agent_view::{AgentView, AgentViewEvent},
    orchestration::ModelChoice,
    turn_tracker::TurnEvent,
};

/// A minute is the finest a schedule gets.
const TICK: Duration = Duration::from_secs(20);
/// Between two looks at a repository, which count against the user's GitHub
/// rate limit.
const GITHUB_EVERY: chrono::Duration = chrono::Duration::minutes(5);
const GITHUB_TIMEOUT: Duration = Duration::from_secs(30);
const PRECHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// Agents nobody started by hand that may be open before no more are added.
/// Whoever can open an issue decides how many are asked for.
pub(crate) const MAX_UNATTENDED: usize = 16;

/// How many [`OnItsWay`] there are.
#[derive(Default)]
struct OnTheirWay(Rc<Cell<usize>>);

impl Global for OnTheirWay {}

/// An agent nobody started by hand that is not a tab yet, as while its worktree
/// is made. It counts towards [`MAX_UNATTENDED`] for as long as this is held.
pub(crate) struct OnItsWay(Rc<Cell<usize>>);

impl OnItsWay {
    pub(crate) fn note(cx: &mut App) -> Self {
        let count = cx.default_global::<OnTheirWay>().0.clone();
        count.set(count.get() + 1);
        Self(count)
    }
}

impl Drop for OnItsWay {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

pub(crate) fn on_their_way(cx: &App) -> usize {
    cx.try_global::<OnTheirWay>()
        .map_or(0, |on_their_way| on_their_way.0.get())
}

/// Agents nobody started by hand whose tabs are open.
pub(crate) fn unattended_tabs(cx: &App) -> usize {
    crate::all_agent_tabs(cx)
        .iter()
        .filter(|tab| tab.read(cx).runs_unattended(cx))
        .count()
}

/// One agent a run is to start.
pub(crate) struct Job {
    pub(crate) cause: Cause,
    pub(crate) prompt: String,
}

struct GlobalRunner(Entity<AutomationRunner>);

impl Global for GlobalRunner {}

pub(crate) struct AutomationRunner {
    saved: Automations,
    file: PathBuf,
    /// The list could not be read. Nothing runs and nothing is written, so
    /// that what is in the file is not lost.
    unreadable: Option<Message>,
    loaded: bool,
    /// The right to run the list; without it another Zode does.
    claim: Option<File>,
    /// Why this Zode does not run it.
    idle: Option<SharedString>,
    /// Changes made so far, and those of them not written down yet: a list
    /// read before one of them must not take its place.
    changes: u64,
    saving: usize,
    starting: HashSet<String>,
    github_checked: HashMap<String, DateTime<Utc>>,
    save: Option<Task<()>>,
    save_failed: Option<SharedString>,
    /// What the runs noted here say their tabs are in.
    zode: String,
    /// Held for as long as this Zode runs, so that others know it does.
    mark: Option<File>,
    /// What listens to the tab of each run whose end is still to be noted.
    watches: HashMap<String, [Subscription; 3]>,
    /// The tabs of runs started here, by run, for as long as they are open.
    tabs: HashMap<String, WeakEntity<AgentView>>,
    /// Quitting closes every tab, which says nothing of how the agents were
    /// doing.
    quitting: bool,
    _quit: Subscription,
    _ticks: Task<()>,
}

pub(crate) fn init(cx: &mut App) {
    let runner = cx.new(|cx| AutomationRunner::new(automations::file(), cx));
    cx.set_global(GlobalRunner(runner));
}

/// A runner on `file`, where the app's own would be.
#[cfg(test)]
pub(crate) fn init_for_test(file: PathBuf, cx: &mut App) -> Entity<AutomationRunner> {
    let runner = cx.new(|cx| AutomationRunner::new(file, cx));
    cx.set_global(GlobalRunner(runner.clone()));
    runner
}

pub(crate) fn runner(cx: &App) -> Option<Entity<AutomationRunner>> {
    cx.try_global::<GlobalRunner>()
        .map(|runner| runner.0.clone())
}

impl AutomationRunner {
    fn new(file: PathBuf, cx: &mut Context<Self>) -> Self {
        let ticks = cx.spawn(async move |this, cx| {
            while Self::look(&this, cx).await.is_ok() {
                cx.background_executor().timer(TICK).await;
            }
        });
        Self {
            saved: Automations::default(),
            file,
            unreadable: None,
            loaded: false,
            claim: None,
            idle: None,
            changes: 0,
            saving: 0,
            starting: HashSet::default(),
            github_checked: HashMap::default(),
            save: None,
            save_failed: None,
            zode: uuid::Uuid::new_v4().to_string(),
            mark: None,
            watches: HashMap::default(),
            tabs: HashMap::default(),
            quitting: false,
            _quit: cx.on_app_quit(|this, _| {
                this.quitting = true;
                async {}
            }),
            _ticks: ticks,
        }
    }

    /// Reads the list again and starts what is due, if that falls to this Zode.
    /// Fails once the runner is gone.
    async fn look(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (file, claimed, changes, saving, zode, marked) = this.read_with(cx, |this, _| {
            (
                this.file.clone(),
                this.claim.is_some(),
                this.changes,
                this.saving > 0,
                this.zode.clone(),
                this.mark.is_some(),
            )
        })?;
        let (claim, mark, read) = cx
            .background_spawn(async move {
                let claim = (!claimed).then(|| automations::claim(&file));
                // Before anything is noted as running in this Zode.
                let mark = (!marked).then(|| automations::mark_running(&file, &zode));
                let settled = automations::end_left_open(&file, &zode);
                // After the claim, so that the last the other Zode did is in it.
                let read = automations::read(&file);
                // A list that cannot be read is told of by the reading.
                if read.is_ok() {
                    settled.log_err();
                }
                (claim, mark, read)
            })
            .await;
        this.update(cx, |this, cx| {
            if let Some(mark) = mark {
                this.mark = mark.log_err();
            }
            match claim {
                None => {}
                Some(Ok(Some(claim))) => {
                    this.claim = Some(claim);
                    this.idle = None;
                }
                Some(Ok(None)) => {
                    this.idle = Some(
                        t("Another Zode that is open runs these. This one takes over when that one \
                         is quit.")
                            .into(),
                    );
                }
                Some(Err(error)) => {
                    let why = tr_message!(
                        "These do not run: whether another Zode does cannot be told ({error})",
                        error = Message::of(&error)
                    );
                    if this.idle.as_ref().is_none_or(|known| known != why.shown()) {
                        log::error!("{why}");
                    }
                    this.idle = Some(why.shown().to_string().into());
                }
            }
            let mut is_current = claimed;
            match read {
                Ok(saved) => {
                    if this.changes == changes && !saving {
                        this.adopt(saved);
                        is_current = true;
                    }
                    this.loaded = true;
                    this.unreadable = None;
                }
                Err(error) => {
                    let why = Message::of(&error);
                    if this.unreadable.as_ref().is_none_or(|known| *known != why) {
                        log::error!("the list of automations: {why}");
                    }
                    this.loaded = false;
                    this.unreadable = Some(why);
                }
            }
            cx.notify();
            // One just taken over has to be read first: what is known here is
            // older than what the other Zode did last.
            if this.loaded && this.claim.is_some() && is_current {
                this.tick(Utc::now(), cx);
            }
        })
    }

    /// Takes the list as it is on disk, but for what is known here to have been
    /// dealt with: when writing that down failed, it must not start again.
    fn adopt(&mut self, mut saved: Automations) {
        for automation in &mut saved.automations {
            let Some(known) = self
                .saved
                .automations
                .iter()
                .find(|known| known.id == automation.id && known.trigger == automation.trigger)
            else {
                continue;
            };
            automation.last_slot = automation.last_slot.max(known.last_slot);
            // None has it counted from the next look on.
            if let Some(number) = &mut automation.last_number {
                *number = (*number).max(known.last_number.unwrap_or(0));
            }
        }
        self.saved = saved;
    }

    /// Why nothing in the list starts by itself, when nothing does.
    pub(crate) fn idle(&self) -> Option<SharedString> {
        self.idle.clone()
    }

    pub(crate) fn saved(&self) -> &Automations {
        &self.saved
    }

    pub(crate) fn unreadable(&self) -> Option<Message> {
        self.unreadable.clone()
    }

    pub(crate) fn save_failed(&self) -> Option<SharedString> {
        self.save_failed.clone()
    }

    /// Changes the list: the one known here at once, and then the one on disk,
    /// where another Zode may have made changes of its own.
    pub(crate) fn change<R>(
        &mut self,
        change: impl Fn(&mut Automations) -> R + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Result<R> {
        ensure!(
            self.loaded,
            mark("The list of automations has not been read")
        );
        let changed = change(&mut self.saved);
        self.changes += 1;
        self.saving += 1;
        let file = self.file.clone();
        // One after the other, in the order they were made.
        let previous = self.save.take();
        let save = cx.background_spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            automations::change(&file, |saved| {
                change(saved);
            })
        });
        self.save = Some(cx.spawn(async move |this, cx| {
            let saved = save.await;
            this.update(cx, |this, cx| {
                this.saving -= 1;
                this.save_failed = match saved {
                    Ok(saved) => {
                        if this.saving == 0 {
                            this.adopt(saved);
                        }
                        None
                    }
                    Err(error) => {
                        log::error!("saving the automations: {error:#}");
                        Some(
                            tr!(
                                "The automations could not be saved: {error}",
                                error = format!("{:#}", error)
                            )
                            .into(),
                        )
                    }
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
        Ok(changed)
    }

    pub(crate) fn run_now(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(automation) = self.find(id) else {
            return;
        };
        let job = Job {
            cause: Cause {
                by_hand: true,
                item: None,
            },
            prompt: automation.prompt.clone(),
        };
        self.start(automation, vec![job], cx);
    }

    /// Starts an agent for a run that failed or was skipped, on what that one
    /// was about and on the prompt as it is now.
    pub(crate) fn run_again(&mut self, run: &Run, cx: &mut Context<Self>) {
        let Some(automation) = self.find(&run.automation) else {
            return;
        };
        let Some((cause, prompt)) = automation.again(run) else {
            return;
        };
        self.start(automation, vec![Job { cause, prompt }], cx);
    }

    /// The tab `run`'s agent is in, or one that has its session.
    pub(crate) fn tab(&self, run: &Run, cx: &App) -> Option<Entity<AgentView>> {
        let started_here = run.id.as_ref().and_then(|id| self.tabs.get(id));
        if let Some(view) = started_here.and_then(WeakEntity::upgrade) {
            return Some(view);
        }
        let automation = self.find(&run.automation)?;
        let agent = AgentId::new(automation.agent);
        crate::agent_tabs::open_tab(&agent, run.session.as_deref()?, cx)
    }

    fn find(&self, id: &str) -> Option<Automation> {
        self.saved
            .automations
            .iter()
            .find(|automation| automation.id == id)
            .cloned()
    }

    fn tick(&mut self, now: DateTime<Utc>, cx: &mut Context<Self>) {
        for automation in self.saved.automations.clone() {
            if !automation.enabled || self.starting.contains(&automation.id) {
                continue;
            }
            match &automation.trigger {
                Trigger::Schedule { .. } => self.follow_schedule(automation, now, cx),
                Trigger::NewIssue { .. } | Trigger::NewPullRequest { .. } => {
                    let due = self
                        .github_checked
                        .get(&automation.id)
                        .is_none_or(|checked| now - *checked >= GITHUB_EVERY);
                    if due {
                        self.github_checked.insert(automation.id.clone(), now);
                        self.look_at_github(automation, cx);
                    }
                }
            }
        }
    }

    fn follow_schedule(
        &mut self,
        automation: Automation,
        now: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        let (slot, missed) = match automation.due(now, &Local) {
            Due::No => return,
            Due::Run(slot) => (slot, false),
            Due::Missed(slot) => (slot, true),
        };
        // Before anything is started: a run that takes Zode down with it must
        // not be started again by the next launch.
        let id = automation.id.clone();
        self.change(
            move |saved| {
                if let Some(automation) = saved.get_mut(&id) {
                    automation.last_slot = Some(slot);
                }
                if missed {
                    saved.record(Run::new(&id, slot, RunStatus::Missed));
                }
            },
            cx,
        )
        .log_err();
        if !missed {
            let job = Job {
                cause: Cause::default(),
                prompt: automation.prompt.clone(),
            };
            self.start(automation, vec![job], cx);
        }
    }

    fn look_at_github(&mut self, automation: Automation, cx: &mut Context<Self>) {
        self.starting.insert(automation.id.clone());
        let listing = cx.background_spawn({
            let executor = cx.background_executor().clone();
            let trigger = automation.trigger.clone();
            let last_seen = automation.last_number;
            async move {
                let listing = list_open(&trigger, last_seen);
                within(&executor, GITHUB_TIMEOUT, "GitHub", listing).await
            }
        });
        cx.spawn(async move |this, cx| {
            let listed = listing.await;
            this.update(cx, |this, cx| {
                this.starting.remove(&automation.id);
                let listed = match listed {
                    Ok(listed) => listed,
                    Err(error) => {
                        this.record_failure(&automation.id, Cause::default(), &error, cx);
                        return;
                    }
                };
                let numbers: Vec<u64> = listed.iter().map(|listed| listed.number).collect();
                let (id, trigger) = (automation.id.clone(), automation.trigger.clone());
                let new = this
                    .change(
                        move |saved| {
                            saved
                                .get_mut(&id)
                                // Changed meanwhile, this answer is for
                                // another repository.
                                .filter(|current| current.enabled && current.trigger == trigger)
                                .map(|automation| automation.new_numbers(&numbers))
                                .unwrap_or_default()
                        },
                        cx,
                    )
                    .log_err()
                    .unwrap_or_default();
                let prompts: Vec<_> = new
                    .into_iter()
                    .filter_map(|number| listed.iter().find(|listed| listed.number == number))
                    .map(|listed| Job {
                        prompt: automation.prompt_for(listed.number, &listed.url),
                        cause: Cause {
                            by_hand: false,
                            item: item_of(&automation.trigger, listed),
                        },
                    })
                    .collect();
                if !prompts.is_empty() {
                    this.start(automation, prompts, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Starts one agent for each prompt, unless the precheck says not to.
    fn start(&mut self, automation: Automation, jobs: Vec<Job>, cx: &mut Context<Self>) {
        if !self.starting.insert(automation.id.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = run(&InTabs, &automation, jobs, &this, cx).await;
            if let Err(error) = outcome {
                log::warn!("automation {:?}: {error:#}", automation.name);
            }
            this.update(cx, |this, cx| {
                this.starting.remove(&automation.id);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn still_wants(&self, automation: &Automation) -> bool {
        self.saved.automations.iter().any(|current| {
            current.id == automation.id && current.enabled && current.trigger == automation.trigger
        })
    }

    /// Notes that an issue or pull request has been dealt with.
    fn saw(&mut self, automation: &Automation, number: u64, cx: &mut Context<Self>) {
        let (id, trigger) = (automation.id.clone(), automation.trigger.clone());
        self.change(
            move |saved| {
                if let Some(current) = saved
                    .get_mut(&id)
                    .filter(|current| current.trigger == trigger)
                {
                    current.saw(number);
                }
            },
            cx,
        )
        .log_err();
    }

    fn record(&mut self, id: &str, cause: Cause, status: RunStatus, cx: &mut Context<Self>) {
        let mut run = Run::new(id, Utc::now(), status);
        run.cause = Some(cause);
        self.change(move |saved| saved.record(run.clone()), cx)
            .log_err();
    }

    /// Records what kept a run from being taken. One nobody asked for is kept
    /// once however often it repeats, as being offline does at every look.
    fn record_failure(
        &mut self,
        id: &str,
        cause: Cause,
        error: &anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        let status = RunStatus::Failed {
            reason: format!("{error:#}"),
        };
        let number = |cause: Option<&Cause>| cause?.item.as_ref().map(|item| item.number);
        if !cause.by_hand
            && self.saved.last_run(id).is_some_and(|last| {
                last.status == status && number(last.cause.as_ref()) == number(Some(&cause))
            })
        {
            cx.notify();
            return;
        }
        self.record(id, cause, status, cx);
    }

    /// Notes a run as under way, before anything of it is made.
    fn take(&mut self, id: &str, cause: Cause, cx: &mut Context<Self>) -> Result<String> {
        let run_id = uuid::Uuid::new_v4().to_string();
        let mut run = Run::new(id, Utc::now(), RunStatus::Started);
        run.id = Some(run_id.clone());
        run.zode = self.mark.is_some().then(|| self.zode.clone());
        run.cause = Some(cause);
        self.change(move |saved| saved.record(run.clone()), cx)?;
        Ok(run_id)
    }

    fn update_run(
        &mut self,
        run_id: &str,
        update: impl Fn(&mut Run) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let run_id = run_id.to_string();
        self.change(
            move |saved| {
                let run = saved
                    .runs
                    .iter_mut()
                    .find(|run| run.id.as_deref() == Some(run_id.as_str()));
                if let Some(run) = run {
                    update(run);
                }
            },
            cx,
        )
        .log_err();
    }

    /// Notes the end of `run` once its agent's tab tells of it.
    fn watch(&mut self, run: String, view: &Entity<AgentView>, cx: &mut Context<Self>) {
        self.tabs.retain(|_, view| view.upgrade().is_some());
        self.tabs.insert(run.clone(), view.downgrade());
        let changes = cx.observe(view, {
            let run = run.clone();
            move |this, view, cx| this.look_at_tab(&run, &view, cx)
        });
        let events = cx.subscribe(view, {
            let run = run.clone();
            move |this, view, event: &AgentViewEvent, cx| {
                if let AgentViewEvent::Turn(TurnEvent::Ended) = event {
                    let session = view.read(cx).session_id().map(str::to_string);
                    this.end(&run, EndedHow::Finished, session, cx);
                } else {
                    this.look_at_tab(&run, &view, cx);
                }
            }
        });
        let closed = cx.observe_release(view, {
            let run = run.clone();
            move |this, view, cx| {
                let session = view.session_id().map(str::to_string);
                this.end(&run, EndedHow::Closed, session, cx);
            }
        });
        self.watches.insert(run.clone(), [changes, events, closed]);
        self.look_at_tab(&run, view, cx);
    }

    fn look_at_tab(&mut self, run: &str, view: &Entity<AgentView>, cx: &mut Context<Self>) {
        if !self.watches.contains_key(run) {
            return;
        }
        // Kept as soon as it is known: Zode may quit before the run ends.
        let session = view.read(cx).session_id().map(str::to_string);
        self.keep_session(run, session.clone(), cx);
        let tab = view.read(cx);
        let how = if let Some(reason) = tab.failed_to_start() {
            EndedHow::Failed {
                reason: reason.to_string(),
            }
        } else if tab.is_working(cx) || tab.is_hibernated() || tab.is_starting() {
            // `is_starting` covers a restart too, which an unattended tab does
            // by itself to move to another account.
            return;
        } else if exited_with_an_error(tab, cx) {
            EndedHow::Failed {
                reason: "Its CLI ended with an error".to_string(),
            }
        } else {
            EndedHow::Closed
        };
        self.end(run, how, session, cx);
    }

    fn keep_session(&mut self, run: &str, session: Option<String>, cx: &mut Context<Self>) {
        let Some(session) = session else {
            return;
        };
        let new =
            self.saved.runs.iter().any(|kept| {
                kept.id.as_deref() == Some(run) && kept.session.as_ref() != Some(&session)
            });
        if new {
            self.update_run(run, move |run| run.session = Some(session.clone()), cx);
        }
    }

    fn end(&mut self, run: &str, how: EndedHow, session: Option<String>, cx: &mut Context<Self>) {
        if self.quitting || self.watches.remove(run).is_none() {
            return;
        }
        let at = Utc::now();
        self.update_run(
            run,
            move |run| {
                run.ended = Some(End {
                    how: how.clone(),
                    at: Some(at),
                });
                if session.is_some() {
                    run.session = session.clone();
                }
            },
            cx,
        );
    }

    pub(crate) fn is_starting(&self, id: &str) -> bool {
        self.starting.contains(id)
    }
}

/// Where the agents of a run are opened.
trait Opens {
    type Project;
    /// Agents nobody started by hand that are open now.
    fn unattended(&self, cx: &App) -> usize;
    async fn project(&self, path: &Path, cx: &mut AsyncApp) -> Result<Self::Project>;
    fn workspace(&self, project: &Self::Project) -> WeakEntity<Workspace>;
    /// The tab the agent is in, for its end to be noted.
    async fn agent(
        &self,
        project: &Self::Project,
        automation: &Automation,
        prompt: String,
        directory: PathBuf,
        model: ModelChoice,
        cx: &mut AsyncApp,
    ) -> Result<Option<Entity<AgentView>>>;
}

struct InTabs;

impl Opens for InTabs {
    type Project = (gpui::WindowHandle<MultiWorkspace>, WeakEntity<Workspace>);

    fn unattended(&self, cx: &App) -> usize {
        unattended_tabs(cx)
    }

    async fn project(&self, path: &Path, cx: &mut AsyncApp) -> Result<Self::Project> {
        open_project(path, cx).await
    }

    fn workspace(&self, (_, workspace): &Self::Project) -> WeakEntity<Workspace> {
        workspace.clone()
    }

    async fn agent(
        &self,
        (window, workspace): &Self::Project,
        automation: &Automation,
        prompt: String,
        directory: PathBuf,
        model: ModelChoice,
        cx: &mut AsyncApp,
    ) -> Result<Option<Entity<AgentView>>> {
        let workspace = workspace.clone();
        let automation = automation.clone();
        let view = window
            .update(cx, |_, window, cx| {
                window.spawn(cx, async move |cx| {
                    crate::first_prompt::open_with_prompt(
                        &workspace,
                        &automation.agent,
                        &automation.name,
                        Some(directory),
                        prompt,
                        model,
                        cx,
                    )
                    .await
                })
            })?
            .await?;
        Ok(Some(view))
    }
}

/// Starts an agent for each job, unless the precheck says not to, and keeps
/// what came of each.
async fn run<O: Opens>(
    opens: &O,
    automation: &Automation,
    jobs: Vec<Job>,
    runner: &WeakEntity<AutomationRunner>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let Some(first) = jobs.first().map(|job| job.cause.clone()) else {
        return Ok(());
    };
    // The list is a file anybody can write to.
    let model = ModelChoice::new(
        &automation.agent,
        automation.model.clone(),
        automation.effort.clone(),
    );
    let project = automation.project.clone();
    let executor = cx.background_executor().clone();
    let precheck = automation.precheck.clone();
    let checked = async {
        let model = model?;
        let passed = cx
            .background_spawn(async move {
                ensure!(
                    project.is_dir(),
                    tr_message!("{project} is not there", project = project.display())
                );
                match precheck.filter(|command| !command.trim().is_empty()) {
                    Some(command) => {
                        precheck_passes(&command, &project, PRECHECK_TIMEOUT, &executor).await
                    }
                    None => Ok(true),
                }
            })
            .await?;
        anyhow::Ok((model, passed))
    }
    .await;
    let (model, passed) = match checked {
        Ok(checked) => checked,
        Err(error) => return not_taken(automation, first, error, runner, cx),
    };
    if !passed {
        for job in jobs {
            runner.update(cx, |runner, cx| {
                if let Some(number) = job.number() {
                    runner.saw(automation, number, cx);
                }
                let status = RunStatus::SkippedByPrecheck;
                runner.record(&automation.id, job.cause, status, cx);
            })?;
        }
        return Ok(());
    }
    let project = match opens.project(&automation.project, cx).await {
        Ok(project) => project,
        Err(error) => return not_taken(automation, first, error, runner, cx),
    };
    for job in jobs {
        // Changed or switched off since it was looked for.
        if !job.cause.by_hand
            && job.number().is_some()
            && !runner.read_with(cx, |runner, _| runner.still_wants(automation))?
        {
            break;
        }
        let taken = runner.update(cx, |runner, cx| {
            let open = opens.unattended(cx) + on_their_way(cx);
            ensure!(
                open < MAX_UNATTENDED,
                tr_message!("{open} agents started by automations or other agents are still open; close some \
                 first", open));
            // Before anything is made: a run that takes Zode down, or fails,
            // would otherwise be started again at every look.
            if let Some(number) = job.number() {
                runner.saw(automation, number, cx);
            }
            let run = runner.take(&automation.id, job.cause.clone(), cx)?;
            Ok((run, OnItsWay::note(cx)))
        })?;
        let (run, on_its_way) = match taken {
            Ok(run) => run,
            Err(error) => return not_taken(automation, job.cause, error, runner, cx),
        };
        let started = open_agent(
            opens,
            &project,
            automation,
            &run,
            job,
            model.clone(),
            runner,
            cx,
        )
        .await;
        drop(on_its_way);
        runner.update(cx, |runner, cx| {
            if let Err(error) = &started {
                let reason = format!("{error:#}");
                runner.update_run(
                    &run,
                    move |run| {
                        run.status = RunStatus::Failed {
                            reason: reason.clone(),
                        }
                    },
                    cx,
                );
            }
        })?;
        started?;
    }
    Ok(())
}

fn not_taken(
    automation: &Automation,
    cause: Cause,
    error: anyhow::Error,
    runner: &WeakEntity<AutomationRunner>,
    cx: &mut AsyncApp,
) -> Result<()> {
    runner.update(cx, |runner, cx| {
        runner.record_failure(&automation.id, cause, &error, cx)
    })?;
    Err(error)
}

/// Makes the worktree a run that is taken works in, when it is to have one,
/// and opens its agent.
async fn open_agent<O: Opens>(
    opens: &O,
    project: &O::Project,
    automation: &Automation,
    run: &str,
    job: Job,
    model: ModelChoice,
    runner: &WeakEntity<AutomationRunner>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut directory = automation.project.clone();
    let mut checkout = None;
    if automation.own_worktree {
        let (made, inside) = crate::orchestration::add_project_worktree(
            &opens.workspace(project),
            &automation.project,
            automation.base.as_deref(),
            &automation.name,
            cx,
        )
        .await?;
        let worktree = RunWorktree {
            path: made.worktree.path.clone(),
            branch: made.worktree.branch.clone(),
        };
        runner.update(cx, |runner, cx| {
            runner.update_run(run, move |run| run.worktree = Some(worktree.clone()), cx);
        })?;
        // A checkout takes long enough for the user to have said otherwise.
        ensure!(
            job.cause.by_hand
                || runner.read_with(cx, |runner, _| runner.still_wants(automation))?,
            mark("It was switched off or changed before its agent started")
        );
        directory = inside;
        checkout = Some(made);
    }
    let view = opens
        .agent(project, automation, job.prompt, directory, model, cx)
        .await?;
    if let Some(view) = view {
        if let Some(checkout) = checkout {
            cx.update(|cx| crate::orchestration::keep_checkout(&view, checkout, cx));
        }
        runner.update(cx, |runner, cx| runner.watch(run.to_string(), &view, cx))?;
    }
    Ok(())
}

fn exited_with_an_error(tab: &AgentView, cx: &App) -> bool {
    tab.terminal().is_some_and(|view| {
        let task = view.read(cx).terminal().read(cx).task();
        task.is_some_and(|task| task.status == ::terminal::TaskStatus::Completed { success: false })
    })
}

impl Job {
    fn number(&self) -> Option<u64> {
        self.cause.item.as_ref().map(|item| item.number)
    }
}

fn item_of(trigger: &Trigger, listed: &Listed) -> Option<Item> {
    let (repo, pull_request) = match trigger {
        Trigger::Schedule { .. } => return None,
        Trigger::NewIssue { repo } => (repo, false),
        Trigger::NewPullRequest { repo } => (repo, true),
    };
    Some(Item {
        repo: repo.clone(),
        pull_request,
        number: listed.number,
        url: listed.url.clone(),
    })
}

/// The window that has the project open, or one opened for it without taking
/// the keyboard from whatever the user is doing.
pub(crate) async fn open_project(
    project: &Path,
    cx: &mut AsyncApp,
) -> Result<(gpui::WindowHandle<MultiWorkspace>, WeakEntity<Workspace>)> {
    let open = cx.update(|cx| {
        workspace::local_workspace_windows(cx)
            .into_iter()
            .find_map(|window| {
                let workspaces: Vec<_> = window.read(cx).ok()?.workspaces().cloned().collect();
                let workspace = workspaces.into_iter().find(|workspace| {
                    workspace
                        .read(cx)
                        .root_paths(cx)
                        .iter()
                        .any(|root| root.as_ref() == project)
                })?;
                Some((window, workspace.downgrade()))
            })
    });
    if let Some(open) = open {
        return Ok(open);
    }
    let opened = cx
        .update(|cx| {
            let app_state = AppState::global(cx);
            workspace::open_paths(
                &[project.to_path_buf()],
                app_state,
                OpenOptions {
                    focus: Some(false),
                    ..OpenOptions::default()
                },
                cx,
            )
        })
        .await
        .with_context(|| tr_message!("opening {project}", project = project.display()))?;
    Ok((opened.window, opened.workspace.downgrade()))
}

async fn within<T>(
    executor: &gpui::BackgroundExecutor,
    limit: Duration,
    what: &str,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let timer = executor.timer(limit);
    match futures::future::select(Box::pin(work), Box::pin(timer)).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => {
            bail!(tr_message!(
                "{what} took over {seconds} seconds",
                what = Message::from(what),
                seconds = limit.as_secs()
            ))
        }
    }
}

/// Its output goes nowhere, and what it started ends with it at the limit.
async fn precheck_passes(
    command: &str,
    project: &Path,
    limit: Duration,
    executor: &gpui::BackgroundExecutor,
) -> Result<bool> {
    let mut check = if cfg!(windows) {
        let mut check = util::command::new_std_command("powershell.exe");
        check.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        check
    } else {
        let mut check = util::command::new_std_command("/bin/sh");
        check.args(["-c", command]);
        check
    };
    check.current_dir(project);
    let mut check = util::process::Child::spawn(check, Stdio::null(), Stdio::null(), Stdio::null())
        .context(mark("running the check before it"))?;
    let ended = {
        let status = std::pin::pin!(check.status());
        match futures::future::select(status, Box::pin(executor.timer(limit))).await {
            futures::future::Either::Left((status, _)) => Some(status?),
            futures::future::Either::Right(_) => None,
        }
    };
    if let Some(status) = ended {
        return Ok(status.success());
    }
    end_tree(&mut check).await?;
    bail!(tr_message!(
        "The check before it took over {seconds} seconds",
        seconds = limit.as_secs()
    ))
}

/// Ends a command with everything it started.
pub(crate) async fn end_tree(command: &mut util::process::Child) -> Result<()> {
    #[cfg(windows)]
    util::command::new_command("taskkill.exe")
        .args(["/T", "/F", "/PID", &command.id().to_string()])
        .output()
        .await?;
    #[cfg(not(windows))]
    command.kill()?;
    Ok(())
}

#[derive(Deserialize)]
struct Listed {
    number: u64,
    /// Where it is: `gh` also lists from hosts other than github.com.
    url: String,
}

/// The arguments that have `gh` list what `trigger` watches, newest first.
fn listing_args(trigger: &Trigger, limit: usize) -> Result<Vec<String>> {
    let (kind, repo) = match trigger {
        Trigger::Schedule { .. } => bail!(mark("a schedule watches no repository")),
        Trigger::NewIssue { repo } => ("issue", repo),
        Trigger::NewPullRequest { repo } => ("pr", repo),
    };
    check_repo(repo)?;
    Ok([
        kind,
        "list",
        "--repo",
        repo,
        "--state",
        "open",
        "--limit",
        &limit.to_string(),
        "--json",
        "number,url",
    ]
    .map(str::to_string)
    .to_vec())
}

async fn list_open(trigger: &Trigger, last_seen: Option<u64>) -> Result<Vec<Listed>> {
    /// Enough on all but a rare look.
    const FEW: usize = 50;
    const MANY: usize = 1000;
    let listed = list_newest(trigger, FEW).await?;
    // GitHub lists the newest first. All of them new means there may be older
    // ones that are too, which would be passed over for good.
    let all_new = last_seen.is_some_and(|seen| listed.iter().all(|listed| listed.number > seen));
    if listed.len() < FEW || !all_new {
        return Ok(listed);
    }
    list_newest(trigger, MANY).await
}

async fn list_newest(trigger: &Trigger, limit: usize) -> Result<Vec<Listed>> {
    let args = listing_args(trigger, limit)?;
    let gh = which::which("gh").context(mark("GitHub's `gh` command is not installed"))?;
    let output = util::command::new_command(gh)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(
        output.status.success(),
        tr_message!(
            "gh: {stderr}",
            stderr = String::from_utf8_lossy(&output.stderr).trim()
        )
    );
    read_listing(&output.stdout)
}

fn read_listing(output: &[u8]) -> Result<Vec<Listed>> {
    let listed: Vec<Listed> = serde_json::from_slice(output)?;
    for listed in &listed {
        // It becomes part of a prompt.
        ensure!(
            url::Url::parse(&listed.url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
                && !listed.url.contains(char::is_whitespace),
            tr_message!("gh gave no address for {number}", number = listed.number)
        );
    }
    Ok(listed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_toolkit::automations::Cron;
    use gpui::TestAppContext;

    fn automation(trigger: Trigger, project: &Path) -> Automation {
        Automation {
            id: "a".into(),
            name: "Nightly".into(),
            agent: "no-such-agent".into(),
            project: project.to_path_buf(),
            prompt: "look around".into(),
            trigger,
            own_worktree: false,
            base: None,
            model: None,
            effort: None,
            precheck: None,
            enabled: true,
            grace_minutes: 60,
            created_at: Utc::now() - chrono::Duration::days(3),
            last_slot: None,
            last_number: None,
        }
    }

    fn every_minute() -> Trigger {
        Trigger::Schedule {
            cron: "* * * * *".parse::<Cron>().unwrap(),
        }
    }

    fn runner_with(
        file: PathBuf,
        automations: Vec<Automation>,
        cx: &mut TestAppContext,
    ) -> Entity<AutomationRunner> {
        cx.executor().allow_parking();
        agent_toolkit::store::save(
            &file,
            &Automations {
                automations,
                runs: Default::default(),
            },
        )
        .unwrap();
        cx.new(|cx| AutomationRunner::new(file, cx))
    }

    #[gpui::test]
    async fn a_run_is_marked_as_taken_before_it_starts_and_its_failure_is_kept(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("automations.json");
        let missing = dir.path().join("gone");
        let runner = runner_with(file.clone(), vec![automation(every_minute(), &missing)], cx);
        cx.run_until_parked();
        runner.read_with(cx, |runner, _| {
            assert!(runner.saved.automations[0].last_slot.is_some());
            assert_eq!(runner.saved.runs.len(), 1);
            assert!(matches!(
                &runner.saved.runs[0].status,
                RunStatus::Failed { reason } if reason.contains("is not there")
            ));
            assert!(!runner.is_starting("a"));
        });
        let written: Automations = agent_toolkit::store::load(&file).unwrap();
        assert!(written.automations[0].last_slot.is_some());
        assert_eq!(written.runs.len(), 1);
    }

    #[gpui::test]
    async fn a_disabled_automation_does_nothing(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut disabled = automation(every_minute(), dir.path());
        disabled.enabled = false;
        let runner = runner_with(dir.path().join("a.json"), vec![disabled], cx);
        cx.run_until_parked();
        runner.read_with(cx, |runner, _| {
            assert_eq!(runner.saved.automations[0].last_slot, None);
            assert!(runner.saved.runs.is_empty());
        });
    }

    #[gpui::test]
    async fn a_list_that_cannot_be_read_is_left_as_it_is(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("automations.json");
        std::fs::write(&file, "{ not json").unwrap();
        let runner = cx.new(|cx| AutomationRunner::new(file.clone(), cx));
        cx.run_until_parked();
        runner.update(cx, |runner, cx| {
            assert!(runner.unreadable().is_some());
            assert!(runner.change(|_| (), cx).is_err());
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json");
    }

    #[test]
    fn a_repository_cannot_smuggle_in_an_option() {
        let args = listing_args(
            &Trigger::NewIssue {
                repo: "zode/zode".into(),
            },
            50,
        )
        .unwrap();
        assert_eq!(args[..4], ["issue", "list", "--repo", "zode/zode"]);
        assert!(
            listing_args(
                &Trigger::NewPullRequest {
                    repo: "--web".into()
                },
                50
            )
            .is_err()
        );
        assert!(listing_args(&every_minute(), 50).is_err());
    }

    #[gpui::test]
    async fn a_check_passes_only_on_success(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        for (command, passes) in [("exit 0", true), ("exit 3", false)] {
            let passed =
                precheck_passes(command, dir.path(), PRECHECK_TIMEOUT, &cx.executor()).await;
            assert_eq!(passed.unwrap(), passes, "{command}");
        }
    }

    #[test]
    fn an_issue_is_dealt_with_only_for_the_repository_it_is_in() {
        let mut cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let mut watching = automation(
            Trigger::NewIssue {
                repo: "me/new".into(),
            },
            dir.path(),
        );
        watching.enabled = false;
        watching.last_number = Some(3);
        let mut before = watching.clone();
        before.trigger = Trigger::NewIssue {
            repo: "me/old".into(),
        };
        let runner = runner_with(dir.path().join("a.json"), vec![watching.clone()], &mut cx);
        cx.run_until_parked();
        runner.update(&mut cx, |runner, cx| {
            runner.saw(&before, 900, cx);
            assert!(!runner.still_wants(&watching), "it is switched off");
            assert_eq!(runner.saved.automations[0].last_number, Some(3));
            runner.saw(&watching, 4, cx);
            assert_eq!(runner.saved.automations[0].last_number, Some(4));
        });
        cx.run_until_parked();
    }

    #[test]
    fn an_issue_is_linked_where_gh_found_it() {
        let listed =
            read_listing(br#"[{"number": 7, "url": "https://git.work.example/me/app/issues/7"}]"#)
                .unwrap();
        assert_eq!(listed[0].number, 7);
        assert_eq!(listed[0].url, "https://git.work.example/me/app/issues/7");
        for bad in ["", "javascript:x", "https://x.dev/ and then"] {
            let listing = serde_json::json!([{"number": 7, "url": bad}]).to_string();
            assert!(read_listing(listing.as_bytes()).is_err(), "{bad}");
        }
        let args = listing_args(&new_issue(), 50).unwrap();
        assert_eq!(args.last().map(String::as_str), Some("number,url"));
    }

    fn new_issue() -> Trigger {
        Trigger::NewIssue {
            repo: "me/app".into(),
        }
    }

    #[gpui::test]
    async fn of_two_zodes_one_runs_the_list_and_both_can_change_it(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("automations.json");
        let missing = dir.path().join("gone");
        let first = runner_with(file.clone(), vec![automation(every_minute(), &missing)], cx);
        cx.run_until_parked();
        let second = cx.new(|cx| AutomationRunner::new(file.clone(), cx));
        cx.run_until_parked();
        first.read_with(cx, |runner, _| assert_eq!(runner.idle(), None));
        second.read_with(cx, |runner, _| {
            assert!(
                runner
                    .idle()
                    .is_some_and(|why| why.contains("Another Zode"))
            );
            assert_eq!(
                runner.saved.automations.len(),
                1,
                "it is shown all the same"
            );
            assert_eq!(runner.saved.runs.len(), 1, "what the first ran");
        });

        // Neither has seen what the other adds.
        let add = |id: &'static str| {
            let mut added = automation(new_issue(), &missing);
            added.id = id.into();
            added.enabled = false;
            move |saved: &mut Automations| saved.automations.push(added.clone())
        };
        first.update(cx, |runner, cx| runner.change(add("b"), cx).unwrap());
        cx.run_until_parked();
        second.update(cx, |runner, cx| runner.change(add("c"), cx).unwrap());
        cx.run_until_parked();
        let ids = |list: &Automations| -> Vec<String> {
            list.automations
                .iter()
                .map(|automation| automation.id.clone())
                .collect()
        };
        assert_eq!(ids(&automations::read(&file).unwrap()), ["a", "b", "c"]);
        second.read_with(cx, |runner, _| {
            assert_eq!(ids(&runner.saved), ["a", "b", "c"])
        });
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
        first.read_with(cx, |runner, _| {
            assert_eq!(ids(&runner.saved), ["a", "b", "c"])
        });

        drop(first);
        cx.update(|_| {});
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
        second.read_with(cx, |runner, _| assert_eq!(runner.idle(), None));
    }

    #[gpui::test]
    async fn what_was_dealt_with_is_not_forgotten_when_it_could_not_be_saved(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut listed = automation(every_minute(), dir.path());
        listed.enabled = false;
        let on_disk = Automations {
            automations: vec![listed],
            runs: Default::default(),
        };
        let runner = runner_with(dir.path().join("a.json"), Vec::new(), cx);
        cx.run_until_parked();
        let slot = Utc::now();
        runner.update(cx, |runner, _| {
            runner.saved = on_disk.clone();
            runner.saved.automations[0].last_slot = Some(slot);
            runner.adopt(on_disk.clone());
            assert_eq!(runner.saved.automations[0].last_slot, Some(slot));
        });
    }

    /// Opens nothing, and notes for each agent asked for which issue was last
    /// marked as seen by then.
    struct Noted {
        unattended: usize,
        runner: Entity<AutomationRunner>,
        opened: std::cell::RefCell<Vec<(String, Option<u64>)>>,
        fails: bool,
        switches_off: bool,
    }

    impl Opens for Noted {
        type Project = ();

        fn unattended(&self, _: &App) -> usize {
            self.unattended + self.opened.borrow().len()
        }

        async fn project(&self, _: &Path, _: &mut AsyncApp) -> Result<()> {
            Ok(())
        }

        fn workspace(&self, _: &()) -> WeakEntity<Workspace> {
            WeakEntity::new_invalid()
        }

        async fn agent(
            &self,
            _: &(),
            _: &Automation,
            prompt: String,
            _: PathBuf,
            _: ModelChoice,
            cx: &mut AsyncApp,
        ) -> Result<Option<Entity<AgentView>>> {
            let seen = self.runner.update(cx, |runner, cx| {
                if self.switches_off {
                    runner
                        .change(|saved| saved.automations[0].enabled = false, cx)
                        .unwrap();
                }
                runner.saved.automations[0].last_number
            });
            self.opened.borrow_mut().push((prompt, seen));
            ensure!(!self.fails, mark("it did not open"));
            Ok(None)
        }
    }

    fn issue_job(number: u64, prompt: &str) -> Job {
        Job {
            cause: Cause {
                by_hand: false,
                item: Some(Item {
                    repo: "me/app".into(),
                    pull_request: false,
                    number,
                    url: format!("https://github.com/me/app/issues/{number}"),
                }),
            },
            prompt: prompt.into(),
        }
    }

    /// The number and status of each run kept, oldest first.
    fn history(
        runner: &Entity<AutomationRunner>,
        cx: &mut TestAppContext,
    ) -> Vec<(Option<u64>, RunStatus)> {
        runner.read_with(cx, |runner, _| {
            let runs = runner.saved.runs.iter();
            runs.map(|run| {
                let item = run.cause.as_ref().and_then(|cause| cause.item.as_ref());
                (item.map(|item| item.number), run.status.clone())
            })
            .collect()
        })
    }

    /// What a run for issues 5 and 6 came to, what it opened, the last issue
    /// marked as seen afterwards and what was kept of it.
    async fn run_for_issues(
        precheck: Option<&str>,
        set_up: impl FnOnce(&mut Noted),
        cx: &mut TestAppContext,
    ) -> (
        Result<()>,
        Vec<(String, Option<u64>)>,
        Option<u64>,
        Vec<(Option<u64>, RunStatus)>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut watching = automation(new_issue(), dir.path());
        watching.last_number = Some(4);
        watching.precheck = precheck.map(str::to_string);
        let runner = runner_with(dir.path().join("a.json"), Vec::new(), cx);
        cx.run_until_parked();
        // Not from the file: the first look would ask GitHub about it.
        let listed = watching.clone();
        runner.update(cx, |runner, cx| {
            runner
                .change(move |saved| saved.automations.push(listed.clone()), cx)
                .unwrap()
        });
        let mut opens = Noted {
            unattended: 0,
            runner: runner.clone(),
            opened: Default::default(),
            fails: false,
            switches_off: false,
        };
        set_up(&mut opens);
        let jobs = vec![issue_job(5, "five"), issue_job(6, "six")];
        let outcome = run(
            &opens,
            &watching,
            jobs,
            &runner.downgrade(),
            &mut cx.to_async(),
        )
        .await;
        let seen = runner.read_with(cx, |runner, _| runner.saved.automations[0].last_number);
        cx.run_until_parked();
        let kept = history(&runner, cx);
        (outcome, opens.opened.into_inner(), seen, kept)
    }

    #[gpui::test]
    async fn an_issue_is_marked_as_seen_before_its_agent_opens(cx: &mut TestAppContext) {
        let (outcome, opened, seen, kept) = run_for_issues(None, |_| (), cx).await;
        outcome.unwrap();
        assert_eq!(
            kept,
            [(Some(5), RunStatus::Started), (Some(6), RunStatus::Started)]
        );
        assert_eq!(
            opened,
            [("five".to_string(), Some(5)), ("six".to_string(), Some(6))]
        );
        assert_eq!(seen, Some(6));

        // One that fails to open is not opened again at every look, and those
        // after it are there at the next.
        let (outcome, opened, seen, kept) =
            run_for_issues(None, |opens| opens.fails = true, cx).await;
        assert!(outcome.is_err());
        let failed = RunStatus::Failed {
            reason: "it did not open".into(),
        };
        assert_eq!(kept, [(Some(5), failed)]);
        assert_eq!(opened.len(), 1);
        assert_eq!(seen, Some(5));
    }

    #[gpui::test]
    async fn a_failing_check_opens_nothing_and_passes_the_issues_over(cx: &mut TestAppContext) {
        let (outcome, opened, seen, kept) = run_for_issues(Some("exit 3"), |_| (), cx).await;
        outcome.unwrap();
        let skipped = RunStatus::SkippedByPrecheck;
        assert_eq!(kept, [(Some(5), skipped.clone()), (Some(6), skipped)]);
        assert!(opened.is_empty());
        assert_eq!(seen, Some(6));
    }

    #[gpui::test]
    async fn issues_wait_while_too_many_agents_are_open(cx: &mut TestAppContext) {
        let full = |opens: &mut Noted| opens.unattended = MAX_UNATTENDED;
        let (outcome, opened, seen, kept) = run_for_issues(None, full, cx).await;
        assert!(outcome.unwrap_err().to_string().contains("still open"));
        assert!(matches!(
            &kept[..],
            [(Some(5), RunStatus::Failed { reason })] if reason.contains("still open")
        ));
        assert!(opened.is_empty());
        assert_eq!(seen, Some(4), "there at the next look");

        let nearly = |opens: &mut Noted| opens.unattended = MAX_UNATTENDED - 1;
        let (outcome, opened, seen, _) = run_for_issues(None, nearly, cx).await;
        assert!(outcome.is_err());
        assert_eq!((opened.len(), seen), (1, Some(5)));
    }

    #[gpui::test]
    async fn issues_wait_while_too_many_agents_are_on_their_way(cx: &mut TestAppContext) {
        let mut others: Vec<_> =
            cx.update(|cx| (0..MAX_UNATTENDED).map(|_| OnItsWay::note(cx)).collect());
        let (outcome, opened, ..) = run_for_issues(None, |_| (), cx).await;
        assert!(outcome.unwrap_err().to_string().contains("still open"));
        assert!(opened.is_empty());

        others.pop();
        let (outcome, opened, ..) = run_for_issues(None, |_| (), cx).await;
        assert!(outcome.is_err());
        assert_eq!(
            opened.len(),
            1,
            "it is no longer on its way once it is a tab"
        );
        assert_eq!(cx.update(|cx| on_their_way(cx)), others.len());
    }

    #[gpui::test]
    async fn one_switched_off_opens_no_more(cx: &mut TestAppContext) {
        let off = |opens: &mut Noted| opens.switches_off = true;
        let (outcome, opened, seen, _) = run_for_issues(None, off, cx).await;
        outcome.unwrap();
        assert_eq!((opened.len(), seen), (1, Some(5)));
    }

    mod in_a_project {
        use super::*;
        use std::cell::RefCell;

        use agent_toolkit::automations::{EndedHow, RunWorktree};
        use fs::Fs as _;
        use gpui::WindowHandle;
        use project::{FakeFs, Project};
        use settings::SettingsStore;
        use zode_actions::agent::AgentViewMode;

        use crate::{agent_view::SessionOrigin, turn_tracker::TurnEvent};

        /// Tabs that never start a CLI, in a real window on a project whose
        /// Git is a fake.
        struct Tabs {
            window: WindowHandle<MultiWorkspace>,
            workspace: Entity<Workspace>,
            project: Entity<Project>,
            fs: std::sync::Arc<FakeFs>,
            /// On the disk too: the runner looks for the folder there.
            root: PathBuf,
            opened: RefCell<Vec<(Entity<AgentView>, String, PathBuf, ModelChoice)>>,
            _folder: tempfile::TempDir,
        }

        impl Opens for Tabs {
            type Project = (WindowHandle<MultiWorkspace>, WeakEntity<Workspace>);

            fn unattended(&self, cx: &App) -> usize {
                InTabs.unattended(cx)
            }

            async fn project(&self, _: &Path, _: &mut AsyncApp) -> Result<Self::Project> {
                Ok((self.window, self.workspace.downgrade()))
            }

            fn workspace(&self, (_, workspace): &Self::Project) -> WeakEntity<Workspace> {
                workspace.clone()
            }

            async fn agent(
                &self,
                _: &Self::Project,
                automation: &Automation,
                prompt: String,
                directory: PathBuf,
                model: ModelChoice,
                cx: &mut AsyncApp,
            ) -> Result<Option<Entity<AgentView>>> {
                let agent = project::AgentId::new(automation.agent.clone());
                let origin = SessionOrigin::for_new_tab(&agent)
                    .starting_on(prompt.clone())
                    .running_on(model.clone())
                    .starting_in(directory.clone());
                let view = self.window.update(cx, |_, window, cx| {
                    self.workspace.update(cx, |workspace, cx| {
                        let handle = workspace.weak_handle();
                        let project = self.project.clone();
                        let view = cx.new(|cx| {
                            AgentView::test_new(
                                agent,
                                AgentViewMode::Terminal,
                                project,
                                handle,
                                origin,
                                cx,
                            )
                        });
                        let item = Box::new(view.clone());
                        workspace.add_item_to_active_pane(item, None, true, window, cx);
                        view
                    })
                })?;
                let opening = (view.clone(), prompt, directory, model);
                self.opened.borrow_mut().push(opening);
                Ok(Some(view))
            }
        }

        async fn tabs(files: serde_json::Value, cx: &mut TestAppContext) -> Tabs {
            cx.update(|cx| {
                let store = SettingsStore::test(cx);
                cx.set_global(store);
                cx.set_global(db::AppDatabase::test_new());
                theme_settings::init(theme::LoadThemes::JustBase, cx);
                crate::init(cx);
            });
            cx.executor().allow_parking();
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path().join("app");
            std::fs::create_dir(&root).unwrap();
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(&root, files).await;
            let project = Project::test(fs.clone(), [root.as_path()], cx).await;
            let window =
                cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
            let workspace = window
                .read_with(cx, |multi, _| multi.workspace().clone())
                .unwrap();
            cx.run_until_parked();
            Tabs {
                window,
                workspace,
                project,
                fs,
                root,
                opened: Default::default(),
                _folder: folder,
            }
        }

        fn nightly(tabs: &Tabs) -> Automation {
            let mut automation = automation(every_minute(), &tabs.root);
            automation.agent = "claude-acp".into();
            automation.enabled = false;
            automation
        }

        fn by_hand() -> Job {
            Job {
                cause: Cause {
                    by_hand: true,
                    item: None,
                },
                prompt: "look around".into(),
            }
        }

        /// A runner that has `automation` in its list, in a file of its own.
        fn listed(
            tabs: &Tabs,
            automation: &Automation,
            cx: &mut TestAppContext,
        ) -> Entity<AutomationRunner> {
            let file = tabs._folder.path().join("automations.json");
            let runner = runner_with(file, vec![automation.clone()], cx);
            cx.run_until_parked();
            runner
        }

        async fn run_once(
            tabs: &Tabs,
            automation: &Automation,
            runner: &Entity<AutomationRunner>,
            cx: &mut TestAppContext,
        ) -> Result<()> {
            let outcome = run(
                tabs,
                automation,
                vec![by_hand()],
                &runner.downgrade(),
                &mut cx.to_async(),
            )
            .await;
            cx.run_until_parked();
            outcome
        }

        fn last(runner: &Entity<AutomationRunner>, cx: &mut TestAppContext) -> Run {
            runner.read_with(cx, |runner, _| {
                runner.saved.runs.back().cloned().expect("a run")
            })
        }

        fn how(run: &Run) -> Option<EndedHow> {
            run.ended.as_ref().map(|ended| ended.how.clone())
        }

        #[gpui::test]
        async fn a_run_in_a_worktree_of_its_own_is_made_like_a_workers(cx: &mut TestAppContext) {
            let tabs = tabs(serde_json::json!({ ".git": {} }), cx).await;
            let mut automation = nightly(&tabs);
            automation.own_worktree = true;
            automation.model = Some("opus".into());
            automation.effort = Some("high".into());
            let runner = listed(&tabs, &automation, cx);
            run_once(&tabs, &automation, &runner, cx).await.unwrap();

            let (view, _, directory, model) = tabs.opened.borrow()[0].clone();
            // The agents it starts branch off what it works on.
            let checkout =
                cx.update(|cx| crate::orchestration::checkout_branch_of(view.entity_id(), cx));
            assert_eq!(checkout.as_deref(), Some("agent-nightly"));
            assert_ne!(directory, tabs.root);
            assert!(tabs.fs.is_dir(&directory).await, "{directory:?}");
            assert_eq!(model.describe().unwrap(), "model opus, effort high");
            let kept = last(&runner, cx);
            assert_eq!(kept.status, RunStatus::Started);
            assert_eq!(
                kept.worktree,
                Some(RunWorktree {
                    path: directory.clone(),
                    branch: "agent-nightly".into()
                })
            );
            assert!(kept.session.is_some() && kept.zode.is_some());
            assert_eq!(how(&kept), None);

            // The next one has a branch and a folder of its own.
            run_once(&tabs, &automation, &runner, cx).await.unwrap();
            let second = last(&runner, cx).worktree.unwrap();
            assert_eq!(second.branch, "agent-nightly-2");
            assert_ne!(second.path, directory);
        }

        #[gpui::test]
        async fn the_base_branch_is_looked_for_when_the_run_starts(cx: &mut TestAppContext) {
            let tabs = tabs(serde_json::json!({ ".git": {} }), cx).await;
            let dot_git = tabs.root.join(".git");
            tabs.fs.insert_branches(&dot_git, &["main", "release"]);
            tabs.fs
                .with_git_state(&dot_git, true, |state| {
                    state
                        .refs
                        .insert("refs/heads/release".into(), "c0ffee".into());
                })
                .unwrap();
            cx.run_until_parked();
            let mut automation = nightly(&tabs);
            automation.own_worktree = true;
            automation.base = Some("release".into());
            let runner = listed(&tabs, &automation, cx);
            run_once(&tabs, &automation, &runner, cx).await.unwrap();
            let started_from = tabs
                .fs
                .with_git_state(&dot_git, false, |state| {
                    state.refs.get("refs/heads/agent-nightly").cloned()
                })
                .unwrap();
            assert_eq!(started_from.as_deref(), Some("c0ffee"));

            automation.base = Some("nosuch".into());
            assert!(run_once(&tabs, &automation, &runner, cx).await.is_err());
            assert_eq!(tabs.opened.borrow().len(), 1);
            let kept = last(&runner, cx);
            assert!(
                matches!(
                    &kept.status,
                    RunStatus::Failed { reason } if reason.contains("no branch nosuch")
                ),
                "{:?}",
                kept.status
            );
            assert_eq!(kept.worktree, None);
        }

        #[gpui::test]
        async fn a_worktree_that_cannot_be_made_starts_no_agent(cx: &mut TestAppContext) {
            let tabs = tabs(serde_json::json!({ ".git": {} }), cx).await;
            tabs.fs
                .with_git_state(&tabs.root.join(".git"), true, |state| {
                    state.simulated_create_worktree_error = Some("disk full".into());
                })
                .unwrap();
            let mut automation = nightly(&tabs);
            automation.own_worktree = true;
            automation.trigger = new_issue();
            automation.last_number = Some(4);
            let runner = listed(&tabs, &automation, cx);
            let outcome = run(
                &tabs,
                &automation,
                vec![Job {
                    cause: Cause {
                        by_hand: true,
                        ..issue_job(5, "five").cause
                    },
                    prompt: "five".into(),
                }],
                &runner.downgrade(),
                &mut cx.to_async(),
            )
            .await;
            cx.run_until_parked();
            assert!(outcome.is_err());
            assert!(tabs.opened.borrow().is_empty());
            let kept = last(&runner, cx);
            assert!(
                matches!(
                    &kept.status,
                    RunStatus::Failed { reason } if reason.contains("disk full")
                ),
                "{:?}",
                kept.status
            );
            // Taken all the same, so that a check does not try it again.
            runner.read_with(cx, |runner, _| {
                assert_eq!(runner.saved.automations[0].last_number, Some(5));
            });
            assert_eq!(cx.update(|cx| on_their_way(cx)), 0);
        }

        #[gpui::test]
        async fn a_folder_in_no_repository_has_no_worktrees(cx: &mut TestAppContext) {
            let tabs = tabs(serde_json::json!({ "a": {} }), cx).await;
            let mut automation = nightly(&tabs);
            automation.own_worktree = true;
            let runner = listed(&tabs, &automation, cx);
            assert!(run_once(&tabs, &automation, &runner, cx).await.is_err());
            assert!(tabs.opened.borrow().is_empty());
            assert!(matches!(
                &last(&runner, cx).status,
                RunStatus::Failed { reason } if reason.contains("Git repository")
            ));
        }

        #[gpui::test]
        async fn a_model_the_cli_cannot_take_starts_no_agent_and_takes_nothing(
            cx: &mut TestAppContext,
        ) {
            let tabs = tabs(serde_json::json!({}), cx).await;
            let mut automation = nightly(&tabs);
            automation.effort = Some("enormous".into());
            automation.trigger = new_issue();
            automation.last_number = Some(4);
            let runner = listed(&tabs, &automation, cx);
            let outcome = run(
                &tabs,
                &automation,
                vec![issue_job(5, "five")],
                &runner.downgrade(),
                &mut cx.to_async(),
            )
            .await;
            cx.run_until_parked();
            assert!(outcome.is_err());
            assert!(tabs.opened.borrow().is_empty());
            assert!(matches!(
                &last(&runner, cx).status,
                RunStatus::Failed { reason } if reason.contains("not an effort")
            ));
            runner.read_with(cx, |runner, _| {
                assert_eq!(runner.saved.automations[0].last_number, Some(4));
            });
        }

        /// Takes a test tab past starting, as its CLI's terminal does.
        fn past_starting(tabs: &Tabs, view: &Entity<AgentView>, cx: &mut TestAppContext) {
            cx.update_window(tabs.window.into(), |_, window, cx| {
                let terminal = cx.new(|cx| {
                    ::terminal::TerminalBuilder::new_display_only(
                        ::terminal::terminal_settings::CursorShape::default(),
                        ::terminal::terminal_settings::AlternateScroll::On,
                        None,
                        0,
                        cx.background_executor(),
                        util::paths::PathStyle::local(),
                    )
                    .expect("a display-only terminal")
                    .subscribe(cx)
                });
                let project = view.read(cx).project().downgrade();
                let workspace = tabs.workspace.downgrade();
                let terminal = cx.new(|cx| {
                    terminal_view::TerminalView::new(terminal, workspace, None, project, window, cx)
                });
                view.update(cx, |view, cx| view.simulate_terminal(terminal, cx));
            })
            .unwrap();
        }

        fn moved_to(id: &str) -> agent_sessions::SessionSummary {
            agent_sessions::SessionSummary {
                id: id.into(),
                agent: agent_sessions::AgentKind::Claude,
                title: String::new(),
                preview: String::new(),
                preview_speaker: None,
                cwd: PathBuf::from("/moved"),
                branch: None,
                model: None,
                updated_at: std::time::UNIX_EPOCH,
                log_path: None,
                log_bytes: 0,
            }
        }

        #[gpui::test]
        async fn the_end_of_a_run_is_noted_from_its_tab(cx: &mut TestAppContext) {
            let tabs = tabs(serde_json::json!({}), cx).await;
            let automation = nightly(&tabs);
            let runner = listed(&tabs, &automation, cx);
            let mut views = Vec::new();
            for _ in 0..3 {
                run_once(&tabs, &automation, &runner, cx).await.unwrap();
                let view = tabs.opened.borrow().last().unwrap().0.clone();
                view.update(cx, |view, cx| view.simulate_cli_alive(true, cx));
                cx.run_until_parked();
                views.push(view);
            }
            let runs = |cx: &mut TestAppContext| -> Vec<Option<EndedHow>> {
                runner.read_with(cx, |runner, _| runner.saved.runs.iter().map(how).collect())
            };
            assert_eq!(runs(cx), [None, None, None]);

            views[0].update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Started, TurnEvent::Ended], cx)
            });
            // A tab restarting, as for another account, has no CLI for a while.
            views[1].update(cx, |view, cx| view.simulate_cli_alive(false, cx));
            cx.run_until_parked();
            assert_eq!(runs(cx)[1], None);
            past_starting(&tabs, &views[1], cx);
            // The session a CLI moves to is kept at once: Zode may quit before
            // the run ends, and it is all there is to open it with then.
            views[2].update(cx, |view, cx| {
                view.simulate_followed_session(moved_to("moved"), cx)
            });
            cx.run_until_parked();
            runner.read_with(cx, |runner, _| {
                assert_eq!(runner.saved.runs[2].session.as_deref(), Some("moved"));
                assert_eq!(runner.saved.runs[2].ended, None);
            });
            views[2].update(cx, |view, cx| {
                view.simulate_startup_failure();
                cx.notify();
            });
            cx.run_until_parked();
            let failed = EndedHow::Failed {
                reason: "Test startup failure".into(),
            };
            assert_eq!(
                runs(cx),
                [
                    Some(EndedHow::Finished),
                    Some(EndedHow::Closed),
                    Some(failed)
                ]
            );
            let written: Automations =
                automations::read(&tabs._folder.path().join("automations.json")).unwrap();
            assert!(
                written
                    .runs
                    .iter()
                    .all(|run| { run.ended.as_ref().is_some_and(|ended| ended.at.is_some()) })
            );
            // What came to an end stays as it did, and its tab can be shown.
            views[0].update(cx, |view, cx| view.simulate_cli_alive(false, cx));
            cx.run_until_parked();
            assert_eq!(runs(cx)[0], Some(EndedHow::Finished));
            let first = runner.read_with(cx, |runner, _| runner.saved.runs[0].clone());
            let shown = runner.read_with(cx, |runner, cx| runner.tab(&first, cx));
            assert_eq!(shown, Some(views[0].clone()));
        }

        #[gpui::test]
        async fn a_tab_that_is_closed_ends_its_run_and_quitting_does_not(cx: &mut TestAppContext) {
            let tabs = tabs(serde_json::json!({}), cx).await;
            let automation = nightly(&tabs);
            let runner = listed(&tabs, &automation, cx);
            for _ in 0..2 {
                run_once(&tabs, &automation, &runner, cx).await.unwrap();
            }
            let close = |cx: &mut TestAppContext| {
                let view = tabs.opened.borrow_mut().remove(0).0;
                let id = view.entity_id();
                drop(view);
                tabs.window
                    .update(cx, |_, window, cx| {
                        tabs.workspace.update(cx, |workspace, cx| {
                            workspace.active_pane().update(cx, |pane, cx| {
                                pane.remove_item(id, false, false, window, cx)
                            })
                        })
                    })
                    .unwrap();
                // Focus and the frame before hold on to it.
                for _ in 0..3 {
                    cx.run_until_parked();
                    // Not through the window's root, which drawing renders.
                    cx.update_window(tabs.window.into(), |_, window, cx| window.draw(cx).clear())
                        .unwrap();
                }
                cx.run_until_parked();
            };
            close(cx);
            let ends = |cx: &mut TestAppContext| -> Vec<Option<EndedHow>> {
                runner.read_with(cx, |runner, _| runner.saved.runs.iter().map(how).collect())
            };
            assert_eq!(ends(cx), [Some(EndedHow::Closed), None]);

            // Quitting takes the CLIs and the tabs with it.
            let left_open = tabs.opened.borrow()[0].0.clone();
            left_open.update(cx, |view, cx| view.simulate_cli_alive(true, cx));
            past_starting(&tabs, &left_open, cx);
            cx.run_until_parked();
            cx.update(|cx| cx.shutdown());
            left_open.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
            cx.run_until_parked();
            assert_eq!(ends(cx), [Some(EndedHow::Closed), None]);
        }

        #[gpui::test]
        async fn a_run_left_open_by_a_zode_that_quit_reads_as_ended_with_it(
            cx: &mut TestAppContext,
        ) {
            let tabs = tabs(serde_json::json!({}), cx).await;
            let automation = nightly(&tabs);
            let file = tabs._folder.path().join("automations.json");
            let first = listed(&tabs, &automation, cx);
            run_once(&tabs, &automation, &first, cx).await.unwrap();
            let second = cx.new(|cx| AutomationRunner::new(file.clone(), cx));
            cx.run_until_parked();
            assert_eq!(how(&last(&second, cx)), None, "the first still has it");

            drop(first);
            cx.update(|_| {});
            cx.executor().advance_clock(TICK);
            cx.run_until_parked();
            assert_eq!(how(&last(&second, cx)), Some(EndedHow::WithZode));
            assert_eq!(
                how(automations::read(&file).unwrap().runs.back().unwrap()),
                Some(EndedHow::WithZode)
            );
        }

        #[gpui::test]
        async fn a_failed_run_is_run_again_once_however_often_it_is_asked(cx: &mut TestAppContext) {
            let dir = tempfile::tempdir().unwrap();
            let mut automation = automation(every_minute(), &dir.path().join("gone"));
            automation.enabled = false;
            let runner = runner_with(dir.path().join("a.json"), vec![automation], cx);
            cx.run_until_parked();
            runner.update(cx, |runner, cx| runner.run_now("a", cx));
            cx.run_until_parked();
            let failed = last(&runner, cx);
            assert!(matches!(failed.status, RunStatus::Failed { .. }));

            runner.update(cx, |runner, cx| {
                runner.run_again(&failed, cx);
                runner.run_again(&failed, cx);
            });
            cx.run_until_parked();
            runner.read_with(cx, |runner, _| {
                // The same failure, and still a run of its own that was asked for.
                assert_eq!(runner.saved.runs.len(), 2);
                assert!(!runner.is_starting("a"));
                let again = &runner.saved.runs[1];
                assert_eq!(again.status, failed.status);
                assert!(again.cause.as_ref().is_some_and(|cause| cause.by_hand));
            });
        }
    }
}
