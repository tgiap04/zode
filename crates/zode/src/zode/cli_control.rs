//! Answers what `zode <subcommand>` asks of the running app.
//!
//! Whoever can ask can run commands as the user, so nothing is done until the
//! user's own settings allow it, and nothing here presses Enter at an agent.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use agent_ui::cli_control as agent_tabs;
use anyhow::{Context as _, Result, ensure};
use cli::{CliResponse, CliResponseSink, ControlCommand, ControlRequest};
use fs::Fs;
use futures::{FutureExt as _, select_biased};
use gpui::{App, AsyncApp, Entity, Task, WindowHandle};
use serde_json::{Value, json};
use settings::{RegisterSetting, Settings, SettingsContent};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

#[path = "cli_control_terminals.rs"]
mod terminals;
#[path = "cli_control_worktrees.rs"]
mod worktrees;

/// Well within what the command waits for.
const PING_EVERY: Duration = Duration::from_secs(2);

const TURNED_OFF: &str = "Controlling Zode from the command line is off. To allow it, open your \
                          settings (`zode: open settings file`) and add \
                          \"cli\": { \"allow_control\": true }";

/// Read from the user's settings alone: a project's are parsed as
/// `ProjectSettingsContent`, which has no `cli`.
#[derive(RegisterSetting)]
struct CliSettings {
    allow_control: bool,
}

impl Settings for CliSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        Self {
            allow_control: content
                .cli
                .as_ref()
                .and_then(|cli| cli.allow_control)
                .unwrap_or(false),
        }
    }
}

/// What a command prints, in both forms.
struct Answer {
    json: Value,
    text: String,
    /// Said beside the text; the JSON has a field for whatever this tells.
    note: Option<String>,
}

impl Answer {
    fn new(json: Value, text: impl Into<String>) -> Self {
        Self {
            json,
            text: text.into(),
            note: None,
        }
    }
}

/// `fields` as one line: a title or a name can be anything a program set.
fn line(fields: &[&str]) -> String {
    let fields: Vec<String> = fields
        .iter()
        .map(|field| field.replace(char::is_control, " "))
        .collect();
    fields.join("\t")
}

pub(super) async fn handle(request: &str, responses: &dyn CliResponseSink, cx: &mut AsyncApp) {
    let status = match answer(request, responses, cx).await {
        Ok((output, note)) => {
            if let Some(message) = note {
                responses.send(CliResponse::Stderr { message }).log_err();
            }
            if !output.is_empty() {
                responses
                    .send(CliResponse::Stdout { message: output })
                    .log_err();
            }
            0
        }
        Err(error) => {
            let message = format!("{error:#}");
            responses.send(CliResponse::Stderr { message }).log_err();
            1
        }
    };
    responses.send(CliResponse::Exit { status }).log_err();
}

async fn answer(
    request: &str,
    responses: &dyn CliResponseSink,
    cx: &mut AsyncApp,
) -> Result<(String, Option<String>)> {
    let request: ControlRequest = serde_json::from_str(request)
        .context("This Zode does not know that command; update Zode to use it")?;
    ensure!(
        cx.update(|cx| CliSettings::get_global(cx).allow_control),
        TURNED_OFF
    );
    let command = request.command;
    let work = cx.spawn(async move |cx| perform(command, cx).await);
    let answer = while_pinging(work, responses, cx).await?;
    Ok(if request.json {
        (serde_json::to_string_pretty(&answer.json)?, None)
    } else {
        (answer.text, answer.note)
    })
}

/// Awaits `work`, saying meanwhile that it goes on: the command gives up on an
/// app that says nothing.
async fn while_pinging<T: 'static>(
    work: Task<T>,
    responses: &dyn CliResponseSink,
    cx: &mut AsyncApp,
) -> T {
    let mut work = std::pin::pin!(work.fuse());
    loop {
        let mut tick = cx.background_executor().timer(PING_EVERY).fuse();
        select_biased! {
            done = work => return done,
            () = tick => {
                responses.send(CliResponse::Ping).log_err();
            }
        }
    }
}

async fn perform(command: ControlCommand, cx: &mut AsyncApp) -> Result<Answer> {
    match command {
        ControlCommand::WorktreeList { repository } => {
            worktrees::list(Path::new(&repository), cx).await
        }
        ControlCommand::WorktreeCreate {
            repository,
            branch,
            base,
        } => worktrees::create(Path::new(&repository), branch, base, cx).await,
        ControlCommand::TerminalList => Ok(cx.update(|cx| terminals::list(cx))),
        ControlCommand::TerminalOpen { directory } => {
            terminals::open(PathBuf::from(directory), cx).await
        }
        ControlCommand::TerminalRead { id, lines } => {
            cx.update(|cx| terminals::read(id, lines, cx))
        }
        ControlCommand::TerminalSend { id, text, enter } => {
            terminals::send(id, text, enter, cx).await
        }
        ControlCommand::AgentList => Ok(cx.update(|cx| list_agents(cx))),
        ControlCommand::AgentStart {
            agent,
            directory,
            prompt,
        } => {
            let directory = PathBuf::from(directory);
            let (_, workspace) = workspace_for(&directory, cx).await?;
            let id = cx
                .update(|cx| agent_tabs::start_agent_tab(&workspace, &agent, directory, prompt, cx))
                .await?;
            Ok(Answer::new(json!({ "id": id }), id.to_string()))
        }
        ControlCommand::AgentSend { id, text } => {
            cx.update(|cx| agent_tabs::send_to_agent_tab(id, &text, cx))?;
            Ok(Answer {
                note: Some("It is at the agent's input; send it from its tab".to_string()),
                ..Answer::new(json!({ "id": id, "submitted": false }), "")
            })
        }
        ControlCommand::AgentRead { id, lines } => cx.update(|cx| {
            let terminal = agent_tabs::agent_tab_terminal(id, cx)?;
            Ok(terminals::read_terminal(id, &terminal, lines, cx))
        }),
        ControlCommand::AutomationList => cx.update(|cx| list_automations(cx)),
        ControlCommand::AutomationRun { id } => {
            let status = cx.update(|cx| agent_tabs::run_automation(&id, cx)).await?;
            let status = serde_json::to_value(status)?["status"].clone();
            let text = status.as_str().unwrap_or_default().to_string();
            Ok(Answer::new(json!({ "id": id, "status": status }), text))
        }
    }
}

fn list_agents(cx: &App) -> Answer {
    let tabs = agent_tabs::list_agent_tabs(cx);
    let text: Vec<String> = tabs
        .iter()
        .map(|tab| {
            let directory = tab.directory.as_deref().unwrap_or(Path::new(""));
            line(&[
                &tab.id.to_string(),
                tab.status,
                &tab.agent,
                &tab.title,
                &directory.to_string_lossy(),
            ])
        })
        .collect();
    let json = tabs
        .iter()
        .map(|tab| {
            json!({
                "id": tab.id,
                "agent": tab.agent,
                "title": tab.title,
                "directory": tab.directory,
                "project": tab.project,
                "status": tab.status,
            })
        })
        .collect();
    Answer::new(Value::Array(json), text.join("\n"))
}

fn list_automations(cx: &App) -> Result<Answer> {
    let mut json = Vec::new();
    let mut text = Vec::new();
    for (automation, last_run) in agent_tabs::list_automations(cx)? {
        let last_run = match last_run {
            Some(run) => {
                let mut last = serde_json::to_value(&run.status)?;
                last["at"] = json!(run.at);
                last
            }
            None => Value::Null,
        };
        text.push(line(&[
            &automation.id,
            &automation.name,
            if automation.enabled {
                "enabled"
            } else {
                "disabled"
            },
            last_run["status"].as_str().unwrap_or("never run"),
        ]));
        json.push(json!({
            "id": automation.id,
            "name": automation.name,
            "agent": automation.agent,
            "project": automation.project,
            "enabled": automation.enabled,
            "trigger": automation.trigger,
            "last_run": last_run,
        }));
    }
    Ok(Answer::new(Value::Array(json), text.join("\n")))
}

/// Every open project: the window the user is in first, and in each the project
/// it shows.
fn open_workspaces(cx: &App) -> Vec<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let front = super::window_for_web_urls(None, cx);
    let others = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .filter(|window| Some(*window) != front);
    let mut found = Vec::new();
    for window in front.into_iter().chain(others) {
        let Some(multi_workspace) = window.read(cx).log_err() else {
            continue;
        };
        let shown = multi_workspace.workspace();
        found.push((window, shown.clone()));
        found.extend(
            multi_workspace
                .workspaces()
                .filter(|workspace| *workspace != shown)
                .map(|workspace| (window, workspace.clone())),
        );
    }
    found
}

/// What a folder may be in: of the open projects that hold its path, the one
/// that does most closely, here and on another machine.
struct Holders<T> {
    here: Option<(usize, T)>,
    remote: Option<(usize, T)>,
}

impl<T> Holders<T> {
    fn new() -> Self {
        Self {
            here: None,
            remote: None,
        }
    }

    /// Of two as deep the first added is kept.
    fn add(&mut self, is_local: bool, depth: usize, holder: T) {
        let kept = if is_local {
            &mut self.here
        } else {
            &mut self.remote
        };
        if kept.as_ref().is_none_or(|(deepest, _)| depth > *deepest) {
            *kept = Some((depth, holder));
        }
    }

    /// `is_here` tells whether this machine has the folder: whoever names one
    /// that is on both means the one in front of them.
    fn choose(self, is_here: bool) -> Option<T> {
        let chosen = if is_here {
            self.here.or(self.remote)
        } else {
            self.remote.or(self.here)
        };
        chosen.map(|(_, holder)| holder)
    }
}

/// The project `directory` is in. Failing that, the local project the user is
/// in.
async fn workspace_for(
    directory: &Path,
    cx: &mut AsyncApp,
) -> Result<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let (holders, front, fs) = cx.update(|cx| {
        let workspaces = open_workspaces(cx);
        let mut holders = Holders::new();
        for (window, workspace) in &workspaces {
            let project = workspace.read(cx).project().read(cx);
            let depth = project
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).abs_path())
                .filter(|root| directory.starts_with(root))
                .map(|root| root.components().count())
                .max();
            if let Some(depth) = depth {
                holders.add(project.is_local(), depth, (*window, workspace.clone()));
            }
        }
        let front = workspaces
            .iter()
            .find(|(_, workspace)| workspace.read(cx).project().read(cx).is_local())
            .cloned();
        (holders, front, <dyn Fs>::global(cx))
    });
    let is_here = fs.is_dir(directory).await;
    // What is on a remote machine cannot be looked for from here.
    ensure!(
        is_here || holders.remote.is_some(),
        "There is no folder {directory:?}"
    );
    holders
        .choose(is_here)
        .or(front)
        .context("Zode has no window with a project on this machine; open one first")
}

#[cfg(test)]
#[path = "cli_control_tests.rs"]
mod tests;
