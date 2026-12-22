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
    fs::File,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use agent_toolkit::automations::{
    self, Automation, Automations, Due, RunStatus, Trigger, check_repo,
};
use anyhow::{Context as _, Result, bail, ensure};
use chrono::{DateTime, Local, Utc};
use collections::{HashMap, HashSet};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Task, WeakEntity,
};
use serde::Deserialize;
use util::ResultExt as _;
use workspace::{AppState, MultiWorkspace, OpenOptions, Workspace};

/// A minute is the finest a schedule gets.
const TICK: Duration = Duration::from_secs(20);
/// Between two looks at a repository, which count against the user's GitHub
/// rate limit.
const GITHUB_EVERY: chrono::Duration = chrono::Duration::minutes(5);
const GITHUB_TIMEOUT: Duration = Duration::from_secs(30);
const PRECHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// Agents nobody started by hand that may be open before no more are added.
/// Whoever can open an issue decides how many are asked for.
const MAX_UNATTENDED: usize = 16;

struct GlobalRunner(Entity<AutomationRunner>);

impl Global for GlobalRunner {}

pub(crate) struct AutomationRunner {
    saved: Automations,
    file: PathBuf,
    /// The list could not be read. Nothing runs and nothing is written, so
    /// that what is in the file is not lost.
    unreadable: Option<SharedString>,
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
    _ticks: Task<()>,
}

pub(crate) fn init(cx: &mut App) {
    let runner = cx.new(|cx| AutomationRunner::new(automations::file(), cx));
    cx.set_global(GlobalRunner(runner));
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
            _ticks: ticks,
        }
    }

    /// Reads the list again and starts what is due, if that falls to this Zode.
    /// Fails once the runner is gone.
    async fn look(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (file, claimed, changes, saving) = this.read_with(cx, |this, _| {
            (
                this.file.clone(),
                this.claim.is_some(),
                this.changes,
                this.saving > 0,
            )
        })?;
        let (claim, read) = cx
            .background_spawn(async move {
                let claim = (!claimed).then(|| automations::claim(&file));
                // After the claim, so that the last the other Zode did is in it.
                (claim, automations::read(&file))
            })
            .await;
        this.update(cx, |this, cx| {
            match claim {
                None => {}
                Some(Ok(Some(claim))) => {
                    this.claim = Some(claim);
                    this.idle = None;
                }
                Some(Ok(None)) => {
                    this.idle = Some(
                        "Another Zode that is open runs these. This one takes over when that one \
                         is quit."
                            .into(),
                    );
                }
                Some(Err(error)) => {
                    let why = format!(
                        "These do not run: whether another Zode does cannot be told ({error:#})"
                    );
                    if this.idle.as_ref().is_none_or(|known| *known != why) {
                        log::error!("{why}");
                    }
                    this.idle = Some(why.into());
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
                    let why = format!("{error:#}");
                    if this.unreadable.as_ref().is_none_or(|known| *known != why) {
                        log::error!("the list of automations: {why}");
                    }
                    this.loaded = false;
                    this.unreadable = Some(why.into());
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

    pub(crate) fn unreadable(&self) -> Option<SharedString> {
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
        ensure!(self.loaded, "The list of automations has not been read");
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
                        Some(format!("The automations could not be saved: {error:#}").into())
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
        let prompt = automation.prompt.clone();
        self.start(automation, vec![(None, prompt)], cx);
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
                    saved.record(&id, slot, RunStatus::Missed);
                }
            },
            cx,
        )
        .log_err();
        if !missed {
            let prompt = automation.prompt.clone();
            self.start(automation, vec![(None, prompt)], cx);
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
                        this.record_failure(&automation.id, &error, cx);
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
                    .map(|listed| {
                        let prompt = automation.prompt_for(listed.number, &listed.url);
                        (Some(listed.number), prompt)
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
    fn start(
        &mut self,
        automation: Automation,
        runs: Vec<(Option<u64>, String)>,
        cx: &mut Context<Self>,
    ) {
        if !self.starting.insert(automation.id.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = run(&InTabs, &automation, runs, &this, cx).await;
            this.update(cx, |this, cx| {
                this.starting.remove(&automation.id);
                match outcome {
                    Ok(status) => {
                        this.record(&automation.id, status, cx);
                    }
                    Err(error) => {
                        log::warn!("automation {:?}: {error:#}", automation.name);
                        this.record_failure(&automation.id, &error, cx);
                    }
                }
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

    fn record(&mut self, id: &str, status: RunStatus, cx: &mut Context<Self>) {
        let (id, at) = (id.to_string(), Utc::now());
        self.change(move |saved| saved.record(&id, at, status.clone()), cx)
            .log_err();
    }

    /// Records a failure once however often it repeats, as being offline does
    /// at every look.
    fn record_failure(&mut self, id: &str, error: &anyhow::Error, cx: &mut Context<Self>) {
        let status = RunStatus::Failed {
            reason: format!("{error:#}"),
        };
        if self
            .saved
            .last_run(id)
            .is_some_and(|last| last.status == status)
        {
            cx.notify();
            return;
        }
        self.record(id, status, cx);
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
    async fn agent(
        &self,
        project: &Self::Project,
        automation: &Automation,
        prompt: String,
        cx: &mut AsyncApp,
    ) -> Result<()>;
}

struct InTabs;

impl Opens for InTabs {
    type Project = (gpui::WindowHandle<MultiWorkspace>, WeakEntity<Workspace>);

    fn unattended(&self, cx: &App) -> usize {
        crate::all_agent_tabs(cx)
            .iter()
            .filter(|tab| tab.read(cx).runs_unattended(cx))
            .count()
    }

    async fn project(&self, path: &Path, cx: &mut AsyncApp) -> Result<Self::Project> {
        open_project(path, cx).await
    }

    async fn agent(
        &self,
        (window, workspace): &Self::Project,
        automation: &Automation,
        prompt: String,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let workspace = workspace.clone();
        let automation = automation.clone();
        window
            .update(cx, |_, window, cx| {
                window.spawn(cx, async move |cx| {
                    crate::first_prompt::open_with_prompt(
                        &workspace,
                        &automation.agent,
                        &automation.name,
                        Some(automation.project),
                        prompt,
                        cx,
                    )
                    .await
                })
            })?
            .await?;
        Ok(())
    }
}

async fn run<O: Opens>(
    opens: &O,
    automation: &Automation,
    runs: Vec<(Option<u64>, String)>,
    runner: &WeakEntity<AutomationRunner>,
    cx: &mut AsyncApp,
) -> Result<RunStatus> {
    let project = automation.project.clone();
    let executor = cx.background_executor().clone();
    let passed = cx
        .background_spawn({
            let precheck = automation.precheck.clone();
            async move {
                ensure!(project.is_dir(), "{} is not there", project.display());
                match precheck.filter(|command| !command.trim().is_empty()) {
                    Some(command) => {
                        precheck_passes(&command, &project, PRECHECK_TIMEOUT, &executor).await
                    }
                    None => Ok(true),
                }
            }
        })
        .await?;
    if !passed {
        for number in runs.iter().filter_map(|(number, _)| *number) {
            runner.update(cx, |runner, cx| runner.saw(automation, number, cx))?;
        }
        return Ok(RunStatus::SkippedByPrecheck);
    }
    let project = opens.project(&automation.project, cx).await?;
    for (number, prompt) in runs {
        let open = cx.update(|cx| opens.unattended(cx));
        // Changed or switched off since it was looked for.
        if number.is_some() && !runner.read_with(cx, |runner, _| runner.still_wants(automation))? {
            break;
        }
        ensure!(
            open < MAX_UNATTENDED,
            "{open} agents started by automations or other agents are still open; close some first"
        );
        // Before it opens: one that opens and then fails would otherwise be
        // opened again at every look.
        if let Some(number) = number {
            runner.update(cx, |runner, cx| runner.saw(automation, number, cx))?;
        }
        opens.agent(&project, automation, prompt, cx).await?;
    }
    Ok(RunStatus::Started)
}

/// The window that has the project open, or one opened for it without taking
/// the keyboard from whatever the user is doing.
async fn open_project(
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
        .with_context(|| format!("opening {}", project.display()))?;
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
            bail!("{what} took over {} seconds", limit.as_secs())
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
        .context("running the check before it")?;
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
    bail!("The check before it took over {} seconds", limit.as_secs())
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
        Trigger::Schedule { .. } => bail!("a schedule watches no repository"),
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
    let gh = which::which("gh").context("GitHub's `gh` command is not installed")?;
    let output = util::command::new_command(gh)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "gh: {}",
        String::from_utf8_lossy(&output.stderr).trim()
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
            "gh gave no address for {}",
            listed.number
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

        async fn agent(
            &self,
            _: &(),
            _: &Automation,
            prompt: String,
            cx: &mut AsyncApp,
        ) -> Result<()> {
            let seen = self.runner.update(cx, |runner, cx| {
                if self.switches_off {
                    runner
                        .change(|saved| saved.automations[0].enabled = false, cx)
                        .unwrap();
                }
                runner.saved.automations[0].last_number
            });
            self.opened.borrow_mut().push((prompt, seen));
            ensure!(!self.fails, "it did not open");
            Ok(())
        }
    }

    /// What a run for issues 5 and 6 came to, what it opened, and the last
    /// issue marked as seen afterwards.
    async fn run_for_issues(
        precheck: Option<&str>,
        set_up: impl FnOnce(&mut Noted),
        cx: &mut TestAppContext,
    ) -> (Result<RunStatus>, Vec<(String, Option<u64>)>, Option<u64>) {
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
        let runs = vec![(Some(5), "five".to_string()), (Some(6), "six".to_string())];
        let outcome = run(
            &opens,
            &watching,
            runs,
            &runner.downgrade(),
            &mut cx.to_async(),
        )
        .await;
        let seen = runner.read_with(cx, |runner, _| runner.saved.automations[0].last_number);
        cx.run_until_parked();
        (outcome, opens.opened.into_inner(), seen)
    }

    #[gpui::test]
    async fn an_issue_is_marked_as_seen_before_its_agent_opens(cx: &mut TestAppContext) {
        let (outcome, opened, seen) = run_for_issues(None, |_| (), cx).await;
        assert_eq!(outcome.unwrap(), RunStatus::Started);
        assert_eq!(
            opened,
            [("five".to_string(), Some(5)), ("six".to_string(), Some(6))]
        );
        assert_eq!(seen, Some(6));

        // One that fails to open is not opened again at every look, and those
        // after it are there at the next.
        let (outcome, opened, seen) = run_for_issues(None, |opens| opens.fails = true, cx).await;
        assert!(outcome.is_err());
        assert_eq!(opened.len(), 1);
        assert_eq!(seen, Some(5));
    }

    #[gpui::test]
    async fn a_failing_check_opens_nothing_and_passes_the_issues_over(cx: &mut TestAppContext) {
        let (outcome, opened, seen) = run_for_issues(Some("exit 3"), |_| (), cx).await;
        assert_eq!(outcome.unwrap(), RunStatus::SkippedByPrecheck);
        assert!(opened.is_empty());
        assert_eq!(seen, Some(6));
    }

    #[gpui::test]
    async fn issues_wait_while_too_many_agents_are_open(cx: &mut TestAppContext) {
        let full = |opens: &mut Noted| opens.unattended = MAX_UNATTENDED;
        let (outcome, opened, seen) = run_for_issues(None, full, cx).await;
        assert!(outcome.unwrap_err().to_string().contains("still open"));
        assert!(opened.is_empty());
        assert_eq!(seen, Some(4), "there at the next look");

        let nearly = |opens: &mut Noted| opens.unattended = MAX_UNATTENDED - 1;
        let (outcome, opened, seen) = run_for_issues(None, nearly, cx).await;
        assert!(outcome.is_err());
        assert_eq!((opened.len(), seen), (1, Some(5)));
    }

    #[gpui::test]
    async fn one_switched_off_opens_no_more(cx: &mut TestAppContext) {
        let off = |opens: &mut Noted| opens.switches_off = true;
        let (outcome, opened, seen) = run_for_issues(None, off, cx).await;
        assert_eq!(outcome.unwrap(), RunStatus::Started);
        assert_eq!((opened.len(), seen), (1, Some(5)));
    }
}
