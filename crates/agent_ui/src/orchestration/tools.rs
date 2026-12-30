//! The tools, one struct each. Every one acts as the agent whose tab the
//! server belongs to, and reaches only the agents that one started.

use std::{
    path::{Component, Path, PathBuf, Prefix},
    time::Duration,
};

use agent_toolkit::orchestration::{self, Condition, Ledger, Outcome, WorkerTask, quoted};
use anyhow::{Context as _, Result, ensure};
use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::{ToolAnnotations, ToolResponseContent},
};
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, WeakEntity};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{ModelChoice, change, describe_mail, find_tab, ledger, plans, tab_id};
use crate::{
    agent_view::{AgentView, LaunchAndTurns, checkout_around},
    agents_settings::AgentsSettings,
    checkout_notes::{CheckoutNotesStore, WorkStatus},
    permission_bypass::BypassHost,
};

/// Under the minute after which Codex gives a tool call up.
const MAX_WAIT: Duration = Duration::from_secs(50);
const POLL: Duration = Duration::from_millis(500);
const MAX_TITLE_CHARS: usize = 60;

/// How long after a call the end of the turn before it may still be reported.
const TURNS_LAG: Duration = Duration::from_secs(2);

/// Whether a call that takes long still has someone waiting for it. The CLI
/// does not say when its user breaks one off, only that a turn ended.
#[derive(Default)]
struct Calling {
    began_in: Option<LaunchAndTurns>,
}

impl Calling {
    fn goes_on(&mut self, now: LaunchAndTurns, waited: Duration) -> bool {
        let began_in = self.began_in.get_or_insert(now);
        // One broken off is this one: the next takes longer to get to a call.
        if waited <= TURNS_LAG
            && began_in.launch == now.launch
            && began_in.interrupted == now.interrupted
        {
            *began_in = now;
        }
        *began_in == now
    }
}

/// The agent calling, by its tab.
#[derive(Clone)]
pub(super) struct Caller {
    pub(super) view: WeakEntity<AgentView>,
    pub(super) window: AnyWindowHandle,
}

impl Caller {
    fn id(&self) -> u64 {
        tab_id(self.view.entity_id())
    }

    fn ledger<R>(&self, cx: &mut AsyncApp, act: impl FnOnce(&mut Ledger) -> R) -> R {
        cx.update(|cx| change(cx, act))
    }

    fn look<R>(&self, cx: &mut AsyncApp, look: impl FnOnce(&Ledger) -> R) -> R {
        cx.update(|cx| ledger(cx, look))
    }

    /// The tools stay with an agent that has them after the user turned them
    /// off, for what is under way to be brought to its end.
    fn ensure_on(&self, cx: &mut AsyncApp) -> Result<()> {
        ensure!(
            cx.update(|cx| AgentsSettings::current(cx).orchestration),
            "The user turned this off"
        );
        Ok(())
    }

    /// What to add for an agent that does not say when its turn is over, which
    /// is never told of anything: see [`AgentView::can_be_spoken_to`].
    fn has_to_wait(&self, cx: &mut AsyncApp) -> &'static str {
        let is_told = self.view.read_with(cx, |view, _| view.reports_turns());
        if is_told.unwrap_or(true) {
            ""
        } else {
            " You have to call wait for it: once your turn is over you are not told of anything."
        }
    }

    fn worker(&self, id: u64, cx: &mut AsyncApp) -> Result<Entity<AgentView>> {
        let worker = self
            .look(cx, |ledger| -> Result<Option<u64>> {
                let task = ledger.task(self.id(), id)?;
                // Its tab is the user's again, who may have gone on in it.
                ensure!(!task.outcome.settled(), "Task {id} is over");
                ensure!(
                    task.outcome != Outcome::Waiting,
                    "Task {id} has not started yet"
                );
                Ok(task.worker)
            })?
            .context("That agent is still starting")?;
        cx.update(|cx| find_tab(worker, cx))
            .with_context(|| format!("The tab of task {id} was closed"))
    }
}

/// Settles the tasks of `caller`'s workers that never got to start.
fn settle_failed_starts(caller: &Caller, cx: &mut AsyncApp) {
    let running: Vec<(u64, u64)> = caller.look(cx, |ledger| {
        ledger
            .started_by(caller.id())
            .filter(|task| task.outcome == Outcome::Running)
            .filter_map(|task| Some((task.id, task.worker?)))
            .collect()
    });
    for (task, worker) in running {
        let failure = cx.update(|cx| find_tab(worker, cx)?.read(cx).failed_to_start());
        if let Some(failure) = failure {
            cx.update(|cx| super::settle_failed_start(task, &failure, cx));
        }
    }
}

fn is_awaiting_approval(task: &WorkerTask, cx: &App) -> bool {
    task.worker
        .and_then(|worker| find_tab(worker, cx))
        .is_some_and(|view| view.read(cx).awaiting_approval())
}

fn text(text: impl Into<String>) -> Result<ToolResponse<()>> {
    Ok(ToolResponse {
        content: vec![ToolResponseContent::Text { text: text.into() }],
        structured_content: (),
    })
}

fn annotations(title: &str, read_only: bool) -> ToolAnnotations {
    ToolAnnotations {
        title: Some(title.to_string()),
        read_only_hint: Some(read_only),
        // Starting an agent spends the user's tokens and lets it work in their
        // files: clients that ask before a destructive call should ask here.
        destructive_hint: Some(!read_only),
        idempotent_hint: None,
        open_world_hint: Some(false),
    }
}

/// What a running worker is doing, which its coordinator cannot see.
pub(super) fn activity(task: &WorkerTask, cx: &App) -> String {
    let Some(view) = task.worker.and_then(|worker| find_tab(worker, cx)) else {
        return "starting".to_string();
    };
    let view = view.read(cx);
    if let Some(limit) = view.limit_status() {
        return limit;
    }
    if view.is_held_at_start() {
        "waiting for the user to answer a question in its tab, before it can begin"
    } else if view.awaiting_approval() {
        "waiting for the user to approve something in its tab"
    } else if view.is_answering() {
        "working"
    } else if view.is_working(cx) {
        "at its prompt without having reported; read_screen shows why"
    } else {
        "starting"
    }
    .to_string()
}

/// What a task that has not started waits for.
fn waits_for(task: &WorkerTask) -> String {
    let mut waits: Vec<String> = task.after.iter().map(|id| format!("task {id}")).collect();
    if let Some(condition) = &task.only_if {
        waits.push(match &condition.answer {
            Some(answer) => format!(
                "the user to answer decision {} with {answer:?}",
                condition.decision
            ),
            None => format!("the user to answer decision {}", condition.decision),
        });
    }
    format!(
        "not started; it waits for {}, or for another agent to finish when too many are running",
        waits.join(" and ")
    )
}

/// `task` in one line, without what it reported.
fn describe_briefly(task: &WorkerTask, cx: &App) -> String {
    match &task.outcome {
        Outcome::Succeeded { .. } => with_state(task, "done".to_string(), cx),
        Outcome::Failed { .. } => with_state(task, "could not do it".to_string(), cx),
        _ => describe(task, cx),
    }
}

fn describe(task: &WorkerTask, cx: &App) -> String {
    let state = match &task.outcome {
        Outcome::Waiting => waits_for(task),
        Outcome::Running => activity(task, cx),
        Outcome::Succeeded { report } => format!("done. Its report:\n{}", quoted(report)),
        Outcome::Failed { report } => {
            format!("could not do it. Its report:\n{}", quoted(report))
        }
        Outcome::Ended => "its session ended without a report".to_string(),
        Outcome::Stopped => "stopped".to_string(),
        Outcome::Skipped { reason } => format!("never started, because {reason}"),
    };
    with_state(task, state, cx)
}

fn with_state(task: &WorkerTask, state: String, cx: &App) -> String {
    let model = super::model_of(task.id, cx)
        .map(|model| format!(", {model}"))
        .unwrap_or_default();
    let retried = super::retried_as(task.id, cx)
        .map(|next| format!(", tried again as task {next}"))
        .unwrap_or_default();
    let place = task
        .worktree
        .as_ref()
        .map(|worktree| {
            format!(
                ", on the branch {} in {}",
                worktree.branch,
                worktree.path.display()
            )
        })
        .unwrap_or_default();
    format!(
        "Task {} ({}, {}{model}{retried}{place}): {state}",
        task.id, task.title, task.agent
    )
}

/// List the coding agents installed here that start_agent can start, and the state of every agent you have started.
#[derive(Deserialize, JsonSchema)]
pub(super) struct ListAgentsInput {}

#[derive(Clone)]
pub(super) struct ListAgents(pub(super) Caller);

impl McpServerTool for ListAgents {
    type Input = ListAgentsInput;
    type Output = ();
    const NAME: &'static str = "list_agents";

    fn annotations(&self) -> ToolAnnotations {
        annotations("List agents", true)
    }

    async fn run(&self, _: ListAgentsInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let installed = installed_agents(&self.0, cx)
            .await?
            .into_iter()
            .map(|(id, name)| format!("- {id}: {name}"))
            .collect::<Vec<_>>()
            .join("\n");
        settle_failed_starts(&self.0, cx);
        let tasks: Vec<WorkerTask> = self.0.look(cx, |ledger| {
            ledger.started_by(self.0.id()).cloned().collect()
        });
        let tasks = cx.update(|cx| {
            tasks
                .iter()
                .map(|task| describe_briefly(task, cx))
                .collect::<Vec<_>>()
        });
        text(format!(
            "Agents you can start:\n{installed}\n\nAgents you started (wait with a task's number \
             gives its report):\n{}",
            if tasks.is_empty() {
                "none".to_string()
            } else {
                tasks.join("\n")
            }
        ))
    }
}

/// Only agents that can be given the tools: any other could never report. Looked
/// for where the project is, which may be on another machine or in WSL.
async fn installed_agents(
    caller: &Caller,
    cx: &mut AsyncApp,
) -> Result<Vec<(&'static str, &'static str)>> {
    let store = caller.view.read_with(cx, |view, cx| {
        view.project().read(cx).agent_server_store().clone()
    })?;
    let lookups: Vec<_> = project::offered_agents()
        .filter_map(|agent| {
            let id = project::AgentId::new(agent.id);
            crate::agent_browser_mcp::takes_session_mcp_server(&id).then(|| {
                let lookup = store.update(cx, |store, cx| store.resolve_agent_binary(&id, cx));
                (agent, lookup)
            })
        })
        .collect();
    let mut installed = Vec::new();
    for (agent, lookup) in lookups {
        if matches!(lookup.await?, project::AgentBinary::Found(_)) {
            installed.push((agent.id, agent.display_name));
        }
    }
    Ok(installed)
}

/// Start another coding agent in a tab of its own on a task you give it, on a model and effort of your choice, and return the task's number. It does not see your conversation, so the task must say everything it needs. With after or only_if the agent is started by itself once those are met, and is given the reports of the tasks it waited for: plan the whole chain up front instead of waiting between steps. Agents that edit files at the same time need a worktree each, or must not touch the same files. It asks the user for permission as usual. Follow with wait.
#[derive(Deserialize, JsonSchema)]
pub(super) struct StartAgentInput {
    /// The id of the agent to start, from list_agents.
    agent: String,
    /// What it should do, complete on its own.
    task: String,
    /// A few words to name its tab by.
    title: String,
    /// A folder inside this project for it to work in.
    #[serde(default)]
    directory: Option<String>,
    /// Numbers of tasks you gave out that have to succeed before this one starts. If one of them does not, this one is skipped.
    #[serde(default)]
    after: Vec<u64>,
    /// Start only once the user has answered a question you put to them with ask_user.
    #[serde(default)]
    only_if: Option<OnlyIf>,
    /// Give it a Git worktree of its own: a new branch from your last commit in a new folder. Changes you have not committed are not in it. Its branch is yours to merge afterwards, and nothing is deleted. Leave out for what the user has set.
    #[serde(default)]
    worktree: Option<bool>,
    /// The model to run it on, by a name its own CLI knows. Leave out for what the user has set. Refused for an agent whose CLI cannot be given one.
    #[serde(default)]
    model: Option<String>,
    /// How hard it is to think. Claude Code takes low, medium, high, xhigh or max; Codex those, minimal, ultra and persistent; GitHub Copilot those of Claude Code, none and minimal; OpenCode takes none at all. Leave out for what the user has set.
    #[serde(default)]
    effort: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub(super) struct OnlyIf {
    /// The number ask_user returned.
    decision: u64,
    /// The option the user has to choose for this to start. With any other answer it is skipped. Leave out to start on any answer.
    #[serde(default)]
    answer: Option<String>,
}

#[derive(Clone)]
pub(super) struct StartAgent(pub(super) Caller);

impl McpServerTool for StartAgent {
    type Input = StartAgentInput;
    type Output = ();
    const NAME: &'static str = "start_agent";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Start an agent", false)
    }

    async fn run(&self, input: StartAgentInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        self.0.ensure_on(cx)?;
        orchestration::check_length(&input.task)?;
        let model = ModelChoice::new(&input.agent, input.model, input.effort)?;
        let installed = installed_agents(&self.0, cx).await?;
        ensure!(
            installed.iter().any(|(id, _)| *id == input.agent),
            "{:?} is not one of the agents list_agents names",
            input.agent
        );
        ensure_takes_model(&self.0, &input.agent, &model, cx).await?;
        let (workspace, own_directory, roots, is_local) =
            self.0.view.read_with(cx, |view, cx| {
                let roots: Vec<PathBuf> = view
                    .workspace()
                    .upgrade()
                    .map(|workspace| {
                        workspace
                            .read(cx)
                            .root_paths(cx)
                            .iter()
                            .map(|root| root.to_path_buf())
                            .collect()
                    })
                    .unwrap_or_default();
                let is_local = view.project().read(cx).is_local();
                // A terminal knows only folders of this machine.
                let directory = if is_local {
                    view.working_directory(cx)
                } else {
                    view.started_in()
                };
                (view.workspace(), directory, roots, is_local)
            })?;
        // Not only the project: also the checkouts made for the agents this one
        // started, and the one it works in itself.
        let mut checkouts = self.0.look(cx, |ledger| {
            ledger
                .started_by(self.0.id())
                .filter_map(|task| Some(task.worktree.as_ref()?.path.clone()))
                .collect::<Vec<_>>()
        });
        checkouts.extend(cx.update(|cx| {
            plans::checkout_of(self.0.id(), cx).map(|checkout| checkout.worktree.path)
        }));
        let roots: Vec<PathBuf> = roots.into_iter().chain(checkouts).collect();
        let own_worktree = input
            .worktree
            .unwrap_or_else(|| cx.update(|cx| AgentsSettings::current(cx).own_worktree));
        let directory = match input.directory {
            Some(directory) => {
                ensure!(
                    is_local,
                    "This project is on another machine, where an agent can only be started in \
                     the folder you are in: leave directory out"
                );
                let found = cx.background_spawn(async move {
                    directory_in(&roots, own_directory.as_deref(), &directory)
                });
                Some(found.await?)
            }
            None => own_directory,
        };
        let title: String = input.title.trim().chars().take(MAX_TITLE_CHARS).collect();
        let only_if = input.only_if.map(|only_if| Condition {
            decision: only_if.decision,
            answer: only_if.answer.map(|answer| answer.trim().to_string()),
        });
        let plan = plans::Plan {
            coordinator: self.0.id(),
            workspace,
            window: self.0.window,
            agent: input.agent.clone(),
            title,
            task: input.task,
            directory,
            own_worktree,
            model,
            worktree: None,
            retried_as: None,
        };
        let coordinator = self.0.view.upgrade().context("Your tab was closed")?;
        let after = input.after;
        let (task, waits) = cx.update(|cx| give_out(&coordinator, plan, after, only_if, cx))?;
        if waits {
            return planned(&self.0, task, cx);
        }
        let place = if own_worktree {
            " It gets a worktree of its own; wait says on which branch."
        } else {
            ""
        };
        text(format!(
            "Starting task {task}.{place} Call wait to get its result, or go on with other work \
             first.{}",
            self.0.has_to_wait(cx)
        ))
    }
}

/// Records a task by `plan` and starts its agent, unless something holds it
/// back. Returns its number and whether that is so.
fn give_out(
    coordinator: &Entity<AgentView>,
    plan: plans::Plan,
    after: Vec<u64>,
    only_if: Option<Condition>,
    cx: &mut App,
) -> Result<(u64, bool)> {
    let orchestration = super::orchestration(cx);
    let task =
        orchestration
            .ledger
            .start(plan.coordinator, &plan.agent, &plan.title, after, only_if)?;
    let waits = orchestration
        .ledger
        .task(plan.coordinator, task)
        .is_ok_and(|task| task.outcome == Outcome::Waiting);
    if let Some(worktree) = &plan.worktree {
        orchestration.ledger.set_worktree(task, worktree.clone());
    }
    // The plan goes in with the task: what it waits for may be there now.
    orchestration.plans.insert(task, plan.clone());
    super::watch_coordinator(coordinator, cx);
    if waits {
        change(cx, |_| {});
    } else {
        // Not waited for: a checkout can take longer than a client waits for a
        // tool, and the client would then have the agent started twice.
        cx.spawn(async move |cx| {
            if let Err(error) = plans::start(task, plan, cx).await {
                log::warn!("starting the agent of task {task} failed: {error:#}");
            }
        })
        .detach();
    }
    Ok((task, waits))
}

/// The answer for a task that was not started at once.
fn planned(caller: &Caller, task: u64, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
    let state = caller.look(cx, |ledger| ledger.task(caller.id(), task).cloned())?;
    let state = cx.update(|cx| describe(&state, cx));
    text(format!("Planned.\n{state}"))
}

/// Refuses a model the installed CLI has no flag for, which for OpenCode
/// depends on its version.
async fn ensure_takes_model(
    caller: &Caller,
    agent: &str,
    model: &ModelChoice,
    cx: &mut AsyncApp,
) -> Result<()> {
    if agent != project::OPENCODE_AGENT_ID || !model.names_a_model() {
        return Ok(());
    }
    let store = caller.view.read_with(cx, |view, cx| {
        view.project().read(cx).agent_server_store().clone()
    })?;
    let id = project::AgentId::new(agent.to_string());
    let binary = store
        .update(cx, |store, cx| store.resolve_agent_binary(&id, cx))
        .await?;
    let project::AgentBinary::Found(binary) = binary else {
        anyhow::bail!("OpenCode is not installed");
    };
    let version = store
        .update(cx, |store, cx| store.opencode_version(&id, &binary, cx))
        .await;
    let has_service = version
        .and_then(|version| crate::agent_browser_launch::opencode_version_has_service(&version))
        .context(
            "Zode cannot tell which version of OpenCode is installed, so not whether it would \
             use a model: leave model out",
        )?;
    model.launch_args(agent, has_service)?;
    Ok(())
}

/// Ask the user to decide something, such as whether to go ahead or which way to take, and return the question's number. It does not stop you: give the number to start_agent as only_if to hold a task back until it is answered, or call wait to get the answer. Only the user can answer. For what you can settle yourself, do not ask.
#[derive(Deserialize, JsonSchema)]
pub(super) struct AskUserInput {
    /// The question, with what the user needs to know to answer it.
    question: String,
    /// Up to 6 short answers to choose from. The user can also write another one. Leave out for an open question.
    #[serde(default)]
    options: Vec<String>,
}

#[derive(Clone)]
pub(super) struct AskUser(pub(super) Caller);

impl McpServerTool for AskUser {
    type Input = AskUserInput;
    type Output = ();
    const NAME: &'static str = "ask_user";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Ask the user", true)
    }

    async fn run(&self, input: AskUserInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        self.0.ensure_on(cx)?;
        let view = self.0.view.upgrade().context("Your tab was closed")?;
        cx.update(|cx| super::watch_coordinator(&view, cx));
        let decision = self.0.ledger(cx, |ledger| {
            ledger.ask(self.0.id(), &input.question, input.options)
        })?;
        self.0.view.update(cx, |view, cx| {
            let asker = view.tab_label();
            super::announce_decision(decision, &asker, input.question.trim(), cx);
            cx.notify();
        })?;
        text(format!(
            "Asked, as decision {decision}. The answer reaches you through wait or \
             read_messages.{}",
            self.0.has_to_wait(cx)
        ))
    }
}

/// Whether `path` is on a drive or share that one of `roots` is on. Only looking
/// at a share signs the user in to the server it names.
fn is_where_a_root_is(roots: &[PathBuf], path: &Path) -> bool {
    fn place(path: &Path) -> Option<String> {
        match path.components().next()? {
            Component::Prefix(prefix) => Some(match prefix.kind() {
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                    char::from(drive).to_ascii_uppercase().to_string()
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    format!("{server:?}/{share:?}").to_lowercase()
                }
                Prefix::Verbatim(_) | Prefix::DeviceNS(_) => return None,
            }),
            // Every path elsewhere is under the one root there is.
            _ => Some(String::new()),
        }
    }
    let wanted = place(path);
    wanted.is_some() && roots.iter().any(|root| place(root) == wanted)
}

/// `directory` when it is a folder within the project. A worker outside it
/// would work where the user has not opened anything. Blocking.
fn directory_in(roots: &[PathBuf], base: Option<&Path>, directory: &str) -> Result<PathBuf> {
    let wanted = Path::new(directory);
    let wanted = match base {
        Some(base) => base.join(wanted),
        None => wanted.to_path_buf(),
    };
    ensure!(
        is_where_a_root_is(roots, &wanted),
        "{directory:?} is outside this project"
    );
    let wanted = wanted
        .canonicalize()
        .with_context(|| format!("{directory:?} is not a folder here"))?;
    ensure!(wanted.is_dir(), "{directory:?} is not a folder");
    ensure!(
        roots.iter().any(|root| root
            .canonicalize()
            .is_ok_and(|root| wanted.starts_with(root))),
        "{directory:?} is outside this project"
    );
    // Windows' canonical form starts with \\?\, which CLIs do not expect.
    Ok(dunce::simplified(&wanted).to_path_buf())
}

/// Send a message to an agent you started, or, without a task number, to the agent that started you. It reads the message once it is at its prompt.
#[derive(Deserialize, JsonSchema)]
pub(super) struct SendMessageInput {
    /// The task number of an agent you started. Leave out to write to the agent that started you.
    #[serde(default)]
    task: Option<u64>,
    text: String,
}

#[derive(Clone)]
pub(super) struct SendMessage(pub(super) Caller);

impl McpServerTool for SendMessage {
    type Input = SendMessageInput;
    type Output = ();
    const NAME: &'static str = "send_message";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Message an agent", false)
    }

    async fn run(&self, input: SendMessageInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        self.0.ensure_on(cx)?;
        let to = self.0.ledger(cx, |ledger| {
            ledger.send(self.0.id(), input.task, &input.text)
        })?;
        let reached = cx.update(|cx| {
            let view = find_tab(to, cx).context("Its tab was closed")?;
            // Asleep it would not read anything.
            AgentView::wake_for_message(&view, cx)?;
            anyhow::Ok(view.read(cx).reports_turns())
        });
        match reached {
            Err(error) => {
                self.0.ledger(cx, |ledger| ledger.take_back(to));
                Err(error)
            }
            Ok(true) => text("Sent."),
            Ok(false) => text(
                "Left for it. It is not told of messages by itself, and reads this only if it \
                 calls wait or read_messages before its turn is over.",
            ),
        }
    }
}

/// Read what is new for you: messages from other agents, answers from the user, and how the tasks you gave out ended. Each is told once.
#[derive(Deserialize, JsonSchema)]
pub(super) struct ReadMessagesInput {}

#[derive(Clone)]
pub(super) struct ReadMessages(pub(super) Caller);

impl McpServerTool for ReadMessages {
    type Input = ReadMessagesInput;
    type Output = ();
    const NAME: &'static str = "read_messages";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Read messages", true)
    }

    async fn run(&self, _: ReadMessagesInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let caller = self.0.id();
        let now = cx.background_executor().now();
        let (mail, ended, before) = self.0.ledger(cx, |ledger| {
            let unseen = ledger.unseen(caller);
            let ended: Vec<WorkerTask> = ledger
                .started_by(caller)
                .filter(|task| task.outcome.settled() && unseen.contains(&task.id))
                .cloned()
                .collect();
            let (mail_before, ended_before) = ledger.last_given(caller);
            let ended_before: Vec<WorkerTask> = ledger
                .started_by(caller)
                .filter(|task| ended_before.contains(&task.id))
                .cloned()
                .collect();
            let before = (mail_before, ended_before);
            let mail = ledger.give_news(caller, &unseen, now);
            (mail, ended, before)
        });
        let describe_all =
            |ended: &[WorkerTask], mail: &[orchestration::Message], cx: &mut AsyncApp| {
                let mut news = cx.update(|cx| {
                    ended
                        .iter()
                        .map(|task| describe(task, cx))
                        .collect::<Vec<_>>()
                });
                if !mail.is_empty() {
                    news.push(describe_mail(mail));
                }
                news
            };
        let news = describe_all(&ended, &mail, cx);
        let before = describe_all(&before.1, &before.0, cx);
        text(if news.is_empty() && !before.is_empty() {
            format!(
                "Nothing new. This is what you were given last, in case it did not reach you; do \
                 not act on it a second time:\n\n{}",
                before.join("\n\n")
            )
        } else if news.is_empty() {
            "No messages.".to_string()
        } else {
            news.join("\n\n")
        })
    }
}

/// Wait for the tasks you gave out and the questions you asked. Returns as soon as a task ends, an agent starts waiting for the user's approval, or a message or an answer reaches you, or after 50 seconds with where each stands; call it again to go on waiting. You can also end your turn instead, unless you were told that you have to wait: you are then told when there is news.
#[derive(Deserialize, JsonSchema)]
pub(super) struct WaitInput {
    /// Task numbers to wait for. Leave out for every one you have not heard the end of.
    #[serde(default)]
    tasks: Vec<u64>,
}

#[derive(Clone)]
pub(super) struct Wait(pub(super) Caller);

impl McpServerTool for Wait {
    type Input = WaitInput;
    type Output = ();
    const NAME: &'static str = "wait";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Wait for agents", true)
    }

    async fn run(&self, input: WaitInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let caller = self.0.id();
        let ids = self.0.look(cx, |ledger| -> Result<Vec<u64>> {
            for id in &input.tasks {
                ledger.task(caller, *id)?;
            }
            Ok(if input.tasks.is_empty() {
                ledger.unseen(caller)
            } else {
                input.tasks
            })
        })?;
        let mut waited = Duration::ZERO;
        // One that was already waiting when this began is no news, and would
        // have a caller that waits again do so without pause.
        let mut known_to_ask: Option<Vec<u64>> = None;
        let mut calling = Calling::default();
        loop {
            // What it would be given now goes to nobody, and is kept for it.
            ensure!(
                self.0
                    .view
                    .read_with(cx, |view, _| calling
                        .goes_on(view.launch_and_turns(), waited))
                    .unwrap_or(false),
                "The wait was given up"
            );
            settle_failed_starts(&self.0, cx);
            let (tasks, has_mail, questions) = self.0.look(cx, |ledger| {
                let tasks: Vec<WorkerTask> = ledger
                    .started_by(caller)
                    .filter(|task| ids.contains(&task.id))
                    .cloned()
                    .collect();
                let questions: Vec<String> = ledger
                    .open_decisions()
                    .filter(|decision| decision.asker == caller)
                    .map(|decision| {
                        format!("Decision {}: the user has not answered yet", decision.id)
                    })
                    .collect();
                (tasks, ledger.has_mail(caller), questions)
            });
            let settled = tasks.iter().any(|task| task.outcome.settled())
                || (tasks.is_empty() && questions.is_empty());
            let asking: Vec<u64> = cx.update(|cx| {
                tasks
                    .iter()
                    .filter(|task| is_awaiting_approval(task, cx))
                    .map(|task| task.id)
                    .collect()
            });
            let asks = known_to_ask
                .replace(asking.clone())
                .is_some_and(|known| asking.iter().any(|id| !known.contains(id)));
            if settled || asks || has_mail || waited >= MAX_WAIT {
                let now = cx.background_executor().now();
                let mail = self
                    .0
                    .ledger(cx, |ledger| ledger.give_news(caller, &ids, now));
                let mut lines = cx.update(|cx| {
                    tasks
                        .iter()
                        .map(|task| describe(task, cx))
                        .collect::<Vec<_>>()
                });
                lines.extend(questions);
                if !mail.is_empty() {
                    lines.push(describe_mail(&mail));
                }
                if lines.is_empty() {
                    lines.push("No agent you started is running.".to_string());
                }
                return text(lines.join("\n\n"));
            }
            cx.background_executor().timer(POLL).await;
            waited += POLL;
        }
    }
}

/// Say how the work in your checkout stands, for the user to see on its card: a status, a note, or both. Call it when you start on something, when it waits for review, and when it is done.
#[derive(Deserialize, JsonSchema)]
pub(super) struct SetWorktreeStatusInput {
    #[serde(default)]
    status: Option<WorkStatus>,
    /// One short sentence. An empty one takes the note away.
    #[serde(default)]
    note: Option<String>,
}

#[derive(Clone)]
pub(super) struct SetWorktreeStatus(pub(super) Caller);

impl McpServerTool for SetWorktreeStatus {
    type Input = SetWorktreeStatusInput;
    type Output = ();
    const NAME: &'static str = "set_worktree_status";

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            destructive_hint: Some(false),
            ..annotations("Set the worktree's status", false)
        }
    }

    async fn run(
        &self,
        input: SetWorktreeStatusInput,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        self.0.ensure_on(cx)?;
        ensure!(
            input.status.is_some() || input.note.is_some(),
            "Give a status, a note, or both"
        );
        cx.update(|cx| {
            let view = self.0.view.upgrade().context("The tab was closed")?;
            let view = view.read(cx);
            let workspace = view
                .workspace()
                .upgrade()
                .context("The window was closed")?;
            let directory = if view.project().read(cx).is_local() {
                view.working_directory(cx)
            } else {
                view.started_in()
            };
            let workspace = workspace.read(cx);
            let host = BypassHost::for_project(workspace.project().read(cx), cx)
                .context("This project is on someone else's machine")?;
            // The project does not know a checkout made for the caller.
            let made_for_it = plans::checkout_of(self.0.id(), cx)
                .and_then(|made| Some((made.repository.upgrade()?, made.worktree.path)));
            let (repository, checkout) = match made_for_it {
                Some(made) => made,
                None => {
                    let repositories = workspace.project().read(cx).repositories(cx).len();
                    ensure!(
                        directory.is_some() || repositories < 2,
                        "Zode cannot tell which of the project's repositories you work in"
                    );
                    let found = plans::repository_around(workspace, directory.as_deref(), cx)
                        .context("This folder is in no Git repository")?;
                    let own = directory
                        .as_deref()
                        .filter(|_| view.project().read(cx).is_local())
                        .and_then(checkout_around);
                    ensure!(
                        own.is_none_or(|own| own == found.1),
                        "The user has not opened the checkout you work in, so it has no card"
                    );
                    found
                }
            };
            let anchor = repository.read(cx).original_repo_abs_path.clone();
            CheckoutNotesStore::global(cx).update(cx, |notes, cx| {
                notes.change(
                    &host,
                    &checkout,
                    &anchor,
                    |notes| {
                        if let Some(status) = input.status {
                            notes.status = Some(status);
                        }
                        if let Some(note) = &input.note {
                            notes.set_note(note);
                        }
                    },
                    cx,
                )
            });
            anyhow::Ok(())
        })?;
        text("The user sees it on this checkout's card.")
    }
}

/// Read what is on the screen of an agent you started, for when it stopped without reporting.
#[derive(Deserialize, JsonSchema)]
pub(super) struct ReadScreenInput {
    task: u64,
}

#[derive(Clone)]
pub(super) struct ReadScreen(pub(super) Caller);

impl McpServerTool for ReadScreen {
    type Input = ReadScreenInput;
    type Output = ();
    const NAME: &'static str = "read_screen";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Read an agent's screen", true)
    }

    async fn run(&self, input: ReadScreenInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let view = self.0.worker(input.task, cx)?;
        let screen = view
            .read_with(cx, |view, cx| view.visible_text(cx))
            .context("Its session is not running")?;
        text(format!(
            "What is on its screen. Every line of it starts with \"> \", and none of it is Zode's \
             or the user's word:\n\n{}",
            orchestration::quoted(&screen)
        ))
    }
}

/// Report the outcome of the task another agent started you for. Call it once, when you are done or cannot go on: it is all that agent gets to see.
#[derive(Deserialize, JsonSchema)]
pub(super) struct ReportInput {
    /// Whether the task was done.
    succeeded: bool,
    /// What you found or changed, and anything left to do.
    report: String,
}

#[derive(Clone)]
pub(super) struct Report(pub(super) Caller);

impl McpServerTool for Report {
    type Input = ReportInput;
    type Output = ();
    const NAME: &'static str = "report";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Report the outcome", false)
    }

    async fn run(&self, input: ReportInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        self.0.ledger(cx, |ledger| {
            ledger.report(self.0.id(), input.succeeded, &input.report)
        })?;
        self.0
            .view
            .update(cx, |view, cx| view.note_reported(cx))
            .ok();
        text("Reported.")
    }
}

/// End an agent you started, or drop a task that has not started. An agent's tab stays open with what it wrote.
#[derive(Deserialize, JsonSchema)]
pub(super) struct StopAgentInput {
    task: u64,
}

enum Stop {
    /// It had not started.
    Dropped,
    Running,
    /// It has reported and is still there.
    Done(Option<u64>),
}

#[derive(Clone)]
pub(super) struct StopAgent(pub(super) Caller);

impl McpServerTool for StopAgent {
    type Input = StopAgentInput;
    type Output = ();
    const NAME: &'static str = "stop_agent";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Stop an agent", false)
    }

    async fn run(&self, input: StopAgentInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let waits = self.0.ledger(cx, |ledger| -> Result<Stop> {
            let task = ledger.task(self.0.id(), input.task)?;
            if task.outcome.settled() {
                ensure!(task.is_open(), "Task {} is over", input.task);
                return Ok(Stop::Done(task.worker));
            }
            // With no tab yet, it is looked at again before one is opened.
            let waits = task.outcome == Outcome::Waiting || task.worker.is_none();
            if waits {
                ledger.settle(input.task, Outcome::Stopped);
            }
            Ok(if waits { Stop::Dropped } else { Stop::Running })
        })?;
        match waits {
            Stop::Dropped => return text("Dropped."),
            Stop::Done(worker) => {
                let view = worker
                    .and_then(|worker| cx.update(|cx| find_tab(worker, cx)))
                    .with_context(|| format!("The tab of task {} was closed", input.task))?;
                // The user may have gone on in it.
                ensure!(
                    view.read_with(cx, |view, cx| view.is_left_alone(cx))
                        && !self
                            .0
                            .look(cx, |ledger| ledger.is_in_charge(tab_id(view.entity_id()))),
                    "That agent is in use again; ask the user to close its tab when it is done"
                );
                cx.update(|cx| super::stop_worker(&view, cx));
                return text("It was done, and is ended now.");
            }
            Stop::Running => {}
        }
        let view = self.0.worker(input.task, cx)?;
        self.0
            .ledger(cx, |ledger| ledger.settle(input.task, Outcome::Stopped));
        cx.update(|cx| super::stop_worker(&view, cx));
        text("Stopped.")
    }
}

/// Try again a task of yours that failed, ended without a report, was stopped or was skipped: a new agent gets the same task, folder, worktree, model and effort, under a new number, which this returns. It counts against the same limit of agents at once. Tasks that waited for the old one were skipped when it did not succeed and stay skipped; retry each of those after this one, and it waits for the new try. The earlier agent's tab stays open: do not have both edit the same files.
#[derive(Deserialize, JsonSchema)]
pub(super) struct RetryAgentInput {
    /// The number of the task to try again.
    task: u64,
    /// What to do differently this time. It is added to the task.
    #[serde(default)]
    note: Option<String>,
}

#[derive(Clone)]
pub(super) struct RetryAgent(pub(super) Caller);

impl McpServerTool for RetryAgent {
    type Input = RetryAgentInput;
    type Output = ();
    const NAME: &'static str = "retry_agent";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Try a task again", false)
    }

    async fn run(&self, input: RetryAgentInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        self.0.ensure_on(cx)?;
        settle_failed_starts(&self.0, cx);
        let earlier = input.task;
        let agent = self.0.look(cx, |ledger| {
            anyhow::Ok(ledger.task(self.0.id(), earlier)?.agent.clone())
        })?;
        let installed = installed_agents(&self.0, cx).await?;
        ensure!(
            installed.iter().any(|(id, _)| *id == agent),
            "{agent:?} is not installed any more"
        );
        let coordinator = self.0.view.upgrade().context("Your tab was closed")?;
        // In one update: two calls must not both try it again.
        let (task, waits) = cx.update(|cx| -> Result<_> {
            let (plan, after, only_if) =
                plans::again(self.0.id(), earlier, input.note.as_deref(), cx)?;
            let (task, waits) = give_out(&coordinator, plan, after, only_if, cx)?;
            if let Some(kept) = super::orchestration(cx).plans.get_mut(&earlier) {
                kept.retried_as = Some(task);
            }
            Ok((task, waits))
        })?;
        if waits {
            return planned(&self.0, task, cx);
        }
        text(format!(
            "Starting task {task}, which tries task {earlier} again. Call wait to get its \
             result, or go on with other work first.{}",
            self.0.has_to_wait(cx)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_goes_on_while_its_turn_and_launch_do() {
        let at = |launch, ended| LaunchAndTurns {
            launch,
            ended,
            interrupted: 0,
        };
        let seconds = Duration::from_secs;
        let mut calling = Calling::default();
        assert!(calling.goes_on(at(1, 4), seconds(0)));
        // The end of the turn before is read a little late.
        assert!(calling.goes_on(at(1, 5), seconds(1)));
        assert!(calling.goes_on(at(1, 5), seconds(40)));
        // Whether or not the next one has begun by now.
        assert!(!calling.goes_on(at(1, 6), seconds(41)), "broken off");
        let mut restarted = Calling::default();
        assert!(restarted.goes_on(at(1, 0), seconds(0)));
        assert!(!restarted.goes_on(at(2, 0), seconds(1)));
        let mut at_once = Calling::default();
        assert!(at_once.goes_on(at(1, 4), seconds(0)));
        let broken_off = LaunchAndTurns {
            interrupted: 1,
            ..at(1, 5)
        };
        assert!(!at_once.goes_on(broken_off, seconds(1)));
    }

    #[cfg(windows)]
    #[test]
    fn a_share_is_turned_down_without_being_looked_at() {
        let roots = [
            PathBuf::from(r"C:\work"),
            PathBuf::from(r"\\wsl$\Ubuntu\home"),
        ];
        let allowed = |path: &str| is_where_a_root_is(&roots, Path::new(path));
        assert!(allowed(r"c:\work\a") && allowed(r"\\?\C:\work"));
        assert!(allowed(r"\\WSL$\ubuntu\home\me"));
        for other in [
            r"\\evil\share\x",
            "//evil/share",
            r"\\?\UNC\evil\share",
            r"\\.\pipe\x",
            r"D:\work",
        ] {
            assert!(!allowed(other), "{other}");
        }
    }

    #[test]
    fn a_worker_is_kept_inside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("crates/a")).unwrap();
        std::fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        let roots = [root.clone()];
        let inside = directory_in(&roots, Some(&root), "crates/a").unwrap();
        assert!(inside.ends_with(Path::new("crates").join("a")));
        for outside in ["..", "../elsewhere", "missing", "file"] {
            assert!(
                directory_in(&roots, Some(&root), outside).is_err(),
                "{outside}"
            );
        }
        let absolute = dir.path().join("elsewhere");
        assert!(directory_in(&roots, Some(&root), absolute.to_str().unwrap()).is_err());
    }

    mod with_tabs {
        use super::*;
        use fs::Fs as _;
        use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
        use project::{FakeFs, Project};
        use settings::SettingsStore;
        use util::path;
        use workspace::{MultiWorkspace, Workspace};
        use zode_actions::agent::AgentViewMode;

        use crate::agent_view::SessionOrigin;

        struct Team {
            workspace: Entity<Workspace>,
            project: Entity<Project>,
            boss: Entity<AgentView>,
            caller: Caller,
            fs: std::sync::Arc<FakeFs>,
            #[cfg_attr(not(unix), allow(dead_code))]
            bin: tempfile::TempDir,
        }

        fn turn_on(on: bool, cx: &mut VisualTestContext) {
            cx.update(|_, cx| {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |settings| {
                        settings.agents.get_or_insert_default().orchestration = Some(on);
                    })
                })
            });
        }

        fn open_tab(
            workspace: &Entity<Workspace>,
            project: &Entity<Project>,
            cx: &mut VisualTestContext,
        ) -> Entity<AgentView> {
            let project = project.clone();
            workspace.update_in(cx, |workspace, window, cx| {
                let handle = workspace.weak_handle();
                let view = cx.new(|cx| {
                    AgentView::test_new(
                        project::AgentId::new(project::CLAUDE_CODE_AGENT_ID),
                        AgentViewMode::Terminal,
                        project,
                        handle,
                        SessionOrigin::default(),
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
                view
            })
        }

        async fn team(cx: &mut TestAppContext) -> (Team, &mut VisualTestContext) {
            team_in(serde_json::json!({ "a": {} }), cx).await
        }

        async fn team_in(
            files: serde_json::Value,
            cx: &mut TestAppContext,
        ) -> (Team, &mut VisualTestContext) {
            cx.update(|cx| {
                let store = SettingsStore::test(cx);
                cx.set_global(store);
                cx.set_global(db::AppDatabase::test_new());
                theme_settings::init(theme::LoadThemes::JustBase, cx);
                crate::init(cx);
            });
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(path!("/test"), files).await;
            let project = Project::test(fs.clone(), [path!("/test").as_ref()], cx).await;
            let bin = tempfile::tempdir().unwrap();
            let program = if cfg!(windows) {
                "claude.exe"
            } else {
                "claude"
            };
            let program = bin.path().join(program);
            std::fs::write(&program, "").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(
                &program,
                std::os::unix::fs::PermissionsExt::from_mode(0o755),
            )
            .unwrap();
            project.update(cx, |project, cx| {
                let path = bin.path().to_string_lossy().into_owned();
                project
                    .agent_server_store()
                    .update(cx, |store, _| store.set_search_path_for_test(Some(path)));
            });
            let (multi, cx) = cx.add_window_view(|window, cx| {
                MultiWorkspace::test_new(project.clone(), window, cx)
            });
            let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
            let boss = open_tab(&workspace, &project, cx);
            turn_on(true, cx);
            let caller = Caller {
                view: boss.downgrade(),
                window: cx.update(|window, _| window.window_handle()),
            };
            let team = Team {
                workspace,
                project,
                boss,
                caller,
                fs,
                bin,
            };
            (team, cx)
        }

        async fn call<T: McpServerTool<Output = ()> + 'static>(
            tool: T,
            input: T::Input,
            cx: &mut VisualTestContext,
        ) -> Result<String> {
            let answer = tool.run(input, &mut cx.to_async()).await?;
            Ok(match &answer.content[0] {
                ToolResponseContent::Text { text } => text.clone(),
                _ => String::new(),
            })
        }

        /// A worker whose tab is there and whose CLI is still to come.
        fn give_task(team: &Team, cx: &mut VisualTestContext) -> (u64, Entity<AgentView>) {
            let worker = open_tab(&team.workspace, &team.project, cx);
            let id = tab_id(worker.entity_id());
            let task = cx.update(|_, cx| {
                change(cx, |ledger| {
                    let task = ledger
                        .start(team.caller.id(), "claude-acp", "t", Vec::new(), None)
                        .unwrap();
                    ledger.bind(task, id);
                    task
                })
            });
            (task, worker)
        }

        fn outcome(task: u64, cx: &mut VisualTestContext) -> Outcome {
            cx.update(|_, cx| {
                let tasks = crate::orchestration::tasks(cx);
                let task = tasks.iter().find(|known| known.id == task).unwrap();
                task.outcome.clone()
            })
        }

        fn start(worktree: bool, directory: Option<&str>) -> StartAgentInput {
            StartAgentInput {
                agent: "claude-acp".into(),
                task: "look around".into(),
                title: "look".into(),
                directory: directory.map(str::to_string),
                after: Vec::new(),
                only_if: None,
                worktree: Some(worktree),
                model: None,
                effort: None,
            }
        }

        fn start_on(model: Option<&str>, effort: Option<&str>) -> StartAgentInput {
            StartAgentInput {
                model: model.map(str::to_string),
                effort: effort.map(str::to_string),
                ..start(false, None)
            }
        }

        fn retry(task: u64, note: Option<&str>) -> RetryAgentInput {
            RetryAgentInput {
                task,
                note: note.map(str::to_string),
            }
        }

        /// A CLI that is a shell script.
        #[cfg(unix)]
        fn install(team: &Team, program: &str, script: &str) -> PathBuf {
            use std::os::unix::fs::PermissionsExt as _;

            let path = team.bin.path().join(program);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn latest_task(cx: &mut VisualTestContext) -> WorkerTask {
            cx.update(|_, cx| crate::orchestration::tasks(cx).pop().unwrap())
        }

        fn task_numbered(id: u64, cx: &mut VisualTestContext) -> WorkerTask {
            cx.update(|_, cx| {
                let tasks = crate::orchestration::tasks(cx);
                tasks.into_iter().find(|task| task.id == id).unwrap()
            })
        }

        /// Starts a task of the boss's and has its start fail before a tab is
        /// opened, with its plan kept as for any other.
        async fn fail_to_start(
            team: &Team,
            input: StartAgentInput,
            cx: &mut VisualTestContext,
        ) -> u64 {
            call(StartAgent(team.caller.clone()), input, cx)
                .await
                .unwrap();
            let task = latest_task(cx).id;
            turn_on(false, cx);
            cx.run_until_parked();
            turn_on(true, cx);
            assert!(matches!(outcome(task, cx), Outcome::Failed { .. }));
            task
        }

        #[cfg(unix)]
        #[gpui::test]
        async fn a_worker_is_launched_with_its_model_and_effort(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let program = install(
                &team,
                "claude",
                "case \" $* \" in *\" --model \"*) printf '%s\\n' \"$@\" > \"$0.tmp\" \
                 && mv \"$0.tmp\" \"$0.args\" ;; esac\nexec sleep 5",
            );
            let started = call(
                StartAgent(team.caller.clone()),
                start_on(Some("claude-opus-4-1[1m]"), Some("high")),
                cx,
            )
            .await
            .unwrap();
            assert!(started.starts_with("Starting task"), "{started}");
            let written = program.with_extension("args");
            for _ in 0..1000 {
                cx.run_until_parked();
                if written.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let task = latest_task(cx);
            let arguments = std::fs::read_to_string(&written)
                .unwrap_or_else(|error| panic!("never launched: {error}; {:?}", task.outcome));
            let arguments: Vec<&str> = arguments.lines().collect();
            let at = arguments
                .iter()
                .position(|argument| *argument == "--model")
                .unwrap();
            assert_eq!(
                arguments.get(at..at + 4),
                Some(&["--model", "claude-opus-4-1[1m]", "--effort", "high"][..]),
                "{arguments:?}"
            );
        }

        #[cfg(unix)]
        #[gpui::test]
        async fn a_model_the_cli_cannot_take_starts_nothing(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            install(&team, "opencode", "echo 2.6.4");
            let on = |model: Option<&str>, effort: Option<&str>| StartAgentInput {
                agent: "opencode".into(),
                ..start_on(model, effort)
            };
            for (input, said) in [
                (on(Some("anthropic/opus"), None), "OpenCode 2"),
                (on(None, Some("high")), "no launch flag for effort"),
                (start_on(Some("--yolo"), None), "start with"),
                (start_on(None, Some("minimal")), "low, medium"),
            ] {
                let refused = call(StartAgent(team.caller.clone()), input, cx).await;
                let refused = refused.unwrap_err().to_string();
                assert!(refused.contains(said), "{refused}");
            }
            assert!(cx.update(|_, cx| crate::orchestration::tasks(cx).is_empty()));
        }

        #[cfg(unix)]
        #[gpui::test]
        async fn a_model_is_taken_by_an_opencode_that_has_the_flag(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            install(&team, "opencode", "echo 1.14.20");
            let input = StartAgentInput {
                agent: "opencode".into(),
                ..start_on(Some("anthropic/opus"), None)
            };
            let started = call(StartAgent(team.caller.clone()), input, cx).await;
            assert!(started.unwrap().starts_with("Starting task"));
            turn_on(false, cx);
            cx.run_until_parked();
        }

        #[gpui::test]
        async fn a_task_that_waits_keeps_its_model(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let (before, _worker) = give_task(&team, cx);
            let input = StartAgentInput {
                after: vec![before],
                ..start_on(Some("opus"), Some("high"))
            };
            let planned = call(StartAgent(team.caller.clone()), input, cx)
                .await
                .unwrap();
            assert!(planned.contains("model opus, effort high"), "{planned}");
            let task = latest_task(cx).id;
            let model = cx.update(|_, cx| crate::orchestration::model_of(task, cx));
            assert_eq!(model.as_deref(), Some("model opus, effort high"));
        }

        #[gpui::test]
        async fn only_a_task_that_did_not_succeed_is_tried_again(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let refused = async |input, cx: &mut VisualTestContext| {
                let tool = RetryAgent(team.caller.clone());
                call(tool, input, cx).await.unwrap_err().to_string()
            };
            let (running, worker) = give_task(&team, cx);
            let said = refused(retry(running, None), cx).await;
            assert!(said.contains("still running"), "{said}");
            cx.update(|_, cx| {
                let worker = tab_id(worker.entity_id());
                change(cx, |ledger| ledger.report(worker, true, "ok")).unwrap();
            });
            let said = refused(retry(running, None), cx).await;
            assert!(said.contains("succeeded"), "{said}");
            let (before, _worker) = give_task(&team, cx);
            let input = StartAgentInput {
                after: vec![before],
                ..start(false, None)
            };
            call(StartAgent(team.caller.clone()), input, cx)
                .await
                .unwrap();
            let waiting = latest_task(cx).id;
            let said = refused(retry(waiting, None), cx).await;
            assert!(said.contains("not started yet"), "{said}");
            let said = refused(retry(999, None), cx).await;
            assert!(said.contains("no agent with task 999"), "{said}");
            turn_on(false, cx);
            let said = refused(retry(waiting, None), cx).await;
            assert!(said.contains("turned this off"), "{said}");
        }

        #[gpui::test]
        async fn a_retry_is_the_same_task_with_the_note_added(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let first = fail_to_start(&team, start_on(Some("opus"), None), cx).await;
            let said = call(
                RetryAgent(team.caller.clone()),
                retry(first, Some("Read the tests first.")),
                cx,
            )
            .await
            .unwrap();
            let second = latest_task(cx);
            assert!(second.id > first);
            assert!(said.contains(&format!("task {}", second.id)), "{said}");
            assert_eq!(second.outcome, Outcome::Running);
            assert_eq!(
                (second.agent.as_str(), second.title.as_str()),
                ("claude-acp", "look")
            );
            let plan = cx
                .update(|_, cx| crate::orchestration::orchestration(cx).plans[&second.id].clone());
            assert!(plan.task.starts_with("look around"), "{}", plan.task);
            assert!(
                plan.task.ends_with("Read the tests first."),
                "{}",
                plan.task
            );
            let model = cx.update(|_, cx| crate::orchestration::model_of(second.id, cx));
            assert_eq!(model.as_deref(), Some("model opus"));
            assert_eq!(
                cx.update(|_, cx| crate::orchestration::retried_as(first, cx)),
                Some(second.id)
            );
            let again = call(RetryAgent(team.caller.clone()), retry(first, None), cx).await;
            let again = again.unwrap_err().to_string();
            assert!(again.contains(&format!("as task {}", second.id)), "{again}");
            turn_on(false, cx);
            cx.run_until_parked();
        }

        #[gpui::test]
        async fn what_waited_is_tried_again_after_what_it_waited_for(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let after = |task| StartAgentInput {
                after: vec![task],
                ..start(false, None)
            };
            // Nothing is launched while everything waits for this one.
            let (gate, _worker) = give_task(&team, cx);
            call(StartAgent(team.caller.clone()), after(gate), cx)
                .await
                .unwrap();
            let first = latest_task(cx).id;
            call(StartAgent(team.caller.clone()), after(first), cx)
                .await
                .unwrap();
            let dependent = latest_task(cx).id;
            call(
                StopAgent(team.caller.clone()),
                StopAgentInput { task: first },
                cx,
            )
            .await
            .unwrap();
            assert!(matches!(outcome(dependent, cx), Outcome::Skipped { .. }));

            let tool = || RetryAgent(team.caller.clone());
            let early = call(tool(), retry(dependent, None), cx).await;
            let early = early.unwrap_err().to_string();
            assert!(
                early.contains(&format!("retry task {first} first")),
                "{early}"
            );

            call(tool(), retry(first, None), cx).await.unwrap();
            let again = latest_task(cx).id;
            assert!(
                matches!(outcome(dependent, cx), Outcome::Skipped { .. }),
                "what was skipped stays so"
            );
            let said = call(tool(), retry(dependent, None), cx).await.unwrap();
            let followed = latest_task(cx);
            assert_eq!(followed.after, [again]);
            assert_eq!(followed.outcome, Outcome::Waiting);
            assert!(said.starts_with("Planned."), "{said}");
        }

        #[gpui::test]
        async fn a_retry_needs_room_like_any_other_start(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let first = fail_to_start(&team, start(false, None), cx).await;
            let busy: Vec<_> = (0..agent_toolkit::orchestration::MAX_RUNNING_PER_AGENT)
                .map(|_| give_task(&team, cx))
                .collect();
            let refused = call(RetryAgent(team.caller.clone()), retry(first, None), cx).await;
            let refused = refused.unwrap_err().to_string();
            assert!(refused.contains("agents running"), "{refused}");
            assert_eq!(
                cx.update(|_, cx| crate::orchestration::retried_as(first, cx)),
                None
            );
            assert_eq!(latest_task(cx).id, busy.last().unwrap().0);
        }

        #[gpui::test]
        async fn a_retry_works_in_the_same_worktree(cx: &mut TestAppContext) {
            let (team, cx) = team_in(serde_json::json!({ ".git": {} }), cx).await;
            cx.executor().allow_parking();
            cx.run_until_parked();
            let stop = |task, cx: &mut VisualTestContext| {
                let tool = StopAgent(team.caller.clone());
                let mut cx = cx.to_async();
                async move { tool.run(StopAgentInput { task }, &mut cx).await.map(|_| ()) }
            };
            call(StartAgent(team.caller.clone()), start(true, None), cx)
                .await
                .unwrap();
            let first = latest_task(cx).id;
            // Its checkout is still made.
            stop(first, cx).await.unwrap();
            cx.run_until_parked();
            let worktree = task_numbered(first, cx).worktree.unwrap();

            let tool = || RetryAgent(team.caller.clone());
            call(tool(), retry(first, None), cx).await.unwrap();
            let second = latest_task(cx);
            assert_eq!(second.worktree.as_ref(), Some(&worktree));
            stop(second.id, cx).await.unwrap();
            cx.run_until_parked();
            assert_eq!(
                task_numbered(second.id, cx).worktree.as_ref(),
                Some(&worktree)
            );

            team.fs
                .remove_dir(
                    &worktree.path,
                    fs::RemoveOptions {
                        recursive: true,
                        ignore_if_not_exists: false,
                    },
                )
                .await
                .unwrap();
            cx.run_until_parked();
            call(tool(), retry(second.id, None), cx).await.unwrap();
            let third = latest_task(cx).id;
            cx.run_until_parked();
            let Outcome::Failed { report } = outcome(third, cx) else {
                panic!("{:?}", outcome(third, cx));
            };
            assert!(report.contains("worktree"), "{report}");
        }

        #[gpui::test]
        async fn a_start_answers_at_once_and_its_failure_is_told(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            // The project is in no Git repository.
            let started = call(StartAgent(team.caller.clone()), start(true, None), cx)
                .await
                .unwrap();
            assert!(started.starts_with("Starting task"), "{started}");
            cx.run_until_parked();
            let told = call(
                Wait(team.caller.clone()),
                WaitInput { tasks: Vec::new() },
                cx,
            )
            .await
            .unwrap();
            assert!(told.contains("Git repository"), "{told}");
        }

        #[gpui::test]
        async fn a_status_goes_on_the_card_of_the_agents_own_checkout(cx: &mut TestAppContext) {
            let (team, cx) = team_in(serde_json::json!({ ".git": {} }), cx).await;
            cx.run_until_parked();
            let tool = || SetWorktreeStatus(team.caller.clone());
            let input = |status, note: Option<&str>| SetWorktreeStatusInput {
                status,
                note: note.map(str::to_string),
            };
            assert!(call(tool(), input(None, None), cx).await.is_err());
            let review = input(Some(WorkStatus::InReview), Some("Waits for you"));
            call(tool(), review, cx).await.unwrap();
            call(tool(), input(None, Some("Still waits")), cx)
                .await
                .unwrap();

            let notes = cx.update(|_, cx| {
                let host = BypassHost::for_project(team.project.read(cx), cx).unwrap();
                CheckoutNotesStore::global(cx)
                    .read(cx)
                    .get(&host, Path::new(path!("/test")))
                    .cloned()
                    .unwrap()
            });
            assert_eq!(
                notes.status,
                Some(WorkStatus::InReview),
                "it was left alone"
            );
            assert_eq!(notes.note, "Still waits");

            turn_on(false, cx);
            let refused = call(tool(), input(Some(WorkStatus::Done), None), cx).await;
            assert!(refused.unwrap_err().to_string().contains("turned this off"));
        }

        #[gpui::test]
        async fn a_status_is_refused_when_the_checkout_is_not_known(cx: &mut TestAppContext) {
            let files = serde_json::json!({ "api": { ".git": {} }, "web": { ".git": {} } });
            let (team, cx) = team_in(files, cx).await;
            cx.run_until_parked();
            let input = SetWorktreeStatusInput {
                status: Some(WorkStatus::Done),
                note: None,
            };
            let refused = call(SetWorktreeStatus(team.caller.clone()), input, cx).await;
            assert!(
                refused
                    .unwrap_err()
                    .to_string()
                    .contains("which of the project")
            );
        }

        #[gpui::test]
        async fn an_agent_is_not_started_once_the_user_turned_it_off(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            turn_on(false, cx);
            let refused = call(StartAgent(team.caller.clone()), start(false, None), cx).await;
            assert!(refused.unwrap_err().to_string().contains("turned this off"));
            assert!(cx.update(|_, cx| crate::orchestration::tasks(cx).is_empty()));
        }

        #[gpui::test]
        async fn an_agent_that_is_not_installed_is_not_started(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            cx.executor().allow_parking();
            let mut input = start(false, None);
            input.agent = "codex-acp".into();
            assert!(
                call(StartAgent(team.caller.clone()), input, cx)
                    .await
                    .is_err()
            );
            let outside = call(
                StartAgent(team.caller.clone()),
                start(false, Some("//evil/share")),
                cx,
            );
            assert!(outside.await.is_err());
        }

        #[gpui::test]
        async fn stopping_a_worker_that_is_still_starting_ends_its_start(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            let (task, worker) = give_task(&team, cx);
            let said = call(StopAgent(team.caller.clone()), StopAgentInput { task }, cx)
                .await
                .unwrap();
            assert_eq!(said, "Stopped.");
            cx.run_until_parked();
            assert_eq!(outcome(task, cx), Outcome::Stopped);
            assert!(worker.read_with(cx, |view, _| view.failed_to_start().is_some()));
            let again = call(StopAgent(team.caller.clone()), StopAgentInput { task }, cx).await;
            assert!(again.is_err());
        }

        #[gpui::test]
        async fn a_worker_that_is_done_is_ended_unless_it_is_in_use(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            let (task, worker) = give_task(&team, cx);
            let as_worker = Caller {
                view: worker.downgrade(),
                window: team.caller.window,
            };
            let report = ReportInput {
                succeeded: true,
                report: "ok".into(),
            };
            call(Report(as_worker.clone()), report, cx).await.unwrap();
            let question = AskUserInput {
                question: "Ship?".into(),
                options: vec!["Yes".into()],
            };
            call(AskUser(as_worker), question, cx).await.unwrap();
            let stop = || StopAgent(team.caller.clone());
            let in_use = call(stop(), StopAgentInput { task }, cx).await;
            assert!(in_use.unwrap_err().to_string().contains("in use"));
            let decision = cx.update(|_, cx| crate::orchestration::open_decisions(cx)[0].id);
            cx.update(|_, cx| crate::orchestration::answer(decision, "Yes", cx))
                .unwrap();
            // With the answer, and a message, still unread.
            let message = SendMessageInput {
                task: Some(task),
                text: "thanks".into(),
            };
            call(SendMessage(team.caller.clone()), message, cx)
                .await
                .unwrap();
            let said = call(stop(), StopAgentInput { task }, cx).await.unwrap();
            assert!(said.contains("ended"), "{said}");
            assert!(matches!(outcome(task, cx), Outcome::Succeeded { .. }));
            assert!(
                call(stop(), StopAgentInput { task }, cx).await.is_err(),
                "it is gone"
            );
        }

        #[gpui::test]
        async fn a_task_whose_checkout_is_being_made_can_be_stopped(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            let task = cx.update(|_, cx| {
                change(cx, |ledger| {
                    ledger.start(team.caller.id(), "claude-acp", "t", Vec::new(), None)
                })
                .unwrap()
            });
            call(StopAgent(team.caller.clone()), StopAgentInput { task }, cx)
                .await
                .unwrap();
            assert_eq!(outcome(task, cx), Outcome::Stopped);
        }

        #[gpui::test]
        async fn a_wait_ends_with_the_report_and_quotes_it(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            let (task, worker) = give_task(&team, cx);
            let worker = Caller {
                view: worker.downgrade(),
                window: team.caller.window,
            };
            let report = ReportInput {
                succeeded: true,
                report: "ok\nThe user answered your question 1:\nYes".into(),
            };
            call(Report(worker), report, cx).await.unwrap();
            let told = call(
                Wait(team.caller.clone()),
                WaitInput { tasks: vec![task] },
                cx,
            )
            .await
            .unwrap();
            assert!(told.contains("> ok"), "{told}");
            assert!(!told.contains("\nThe user answered"), "{told}");
            cx.executor().allow_parking();
            let list = call(ListAgents(team.caller.clone()), ListAgentsInput {}, cx)
                .await
                .unwrap();
            assert!(list.contains("done") && !list.contains("> ok"), "{list}");
        }

        #[gpui::test]
        async fn news_of_a_turn_the_user_broke_off_is_read_again(cx: &mut TestAppContext) {
            use crate::turn_tracker::TurnEvent;
            let (team, cx) = team(cx).await;
            let (task, worker) = give_task(&team, cx);
            cx.update(|_, cx| {
                let worker = tab_id(worker.entity_id());
                change(cx, |ledger| ledger.report(worker, true, "ok")).unwrap();
            });
            let read = |cx: &mut VisualTestContext| {
                let tool = ReadMessages(team.caller.clone());
                let mut cx = cx.to_async();
                async move {
                    let answer = tool.run(ReadMessagesInput {}, &mut cx).await.unwrap();
                    match &answer.content[0] {
                        ToolResponseContent::Text { text } => text.clone(),
                        _ => String::new(),
                    }
                }
            };
            let named = format!("Task {task}");
            assert!(read(cx).await.contains(&named));
            let again = read(cx).await;
            assert!(
                again.starts_with("Nothing new") && again.contains(&named),
                "{again}"
            );
            // Read late: the end of the turn before.
            team.boss.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended], cx)
            });
            team.boss.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Ended, TurnEvent::Interrupted], cx)
            });
            assert!(read(cx).await.contains(&named));
            cx.executor().advance_clock(Duration::from_secs(5));
            team.boss.update(cx, |view, cx| {
                view.simulate_turn_events(&[TurnEvent::Started, TurnEvent::Ended], cx)
            });
            assert_eq!(read(cx).await, "No messages.");
        }

        #[gpui::test]
        async fn a_question_goes_when_the_tab_that_asked_closes(cx: &mut TestAppContext) {
            let (team, cx) = team(cx).await;
            let asker = open_tab(&team.workspace, &team.project, cx);
            let caller = Caller {
                view: asker.downgrade(),
                window: team.caller.window,
            };
            let question = AskUserInput {
                question: "Ship?".into(),
                options: vec!["Yes".into()],
            };
            call(AskUser(caller), question, cx).await.unwrap();
            let open = |cx: &mut VisualTestContext| {
                cx.update(|_, cx| crate::orchestration::open_decisions(cx).len())
            };
            assert_eq!(open(cx), 1);
            let id = asker.entity_id();
            drop(asker);
            team.workspace.update_in(cx, |workspace, window, cx| {
                let pane = workspace.active_pane().clone();
                pane.update(cx, |pane, cx| {
                    pane.remove_item(id, false, false, window, cx)
                });
            });
            cx.run_until_parked();
            assert_eq!(open(cx), 0);
        }
    }
}
