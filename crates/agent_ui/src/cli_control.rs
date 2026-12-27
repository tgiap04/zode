//! What the `zode` command may ask of agent tabs. Nothing here presses Enter or
//! answers what an agent asks.

use std::{cell::Cell, path::PathBuf, rc::Rc, time::Duration};

use agent_toolkit::automations::{Automation, Run, RunStatus};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{AnyWeakEntity, AnyWindowHandle, App, AsyncWindowContext, Entity, Global, Task};
use i18n::{t, tr};
use project::agent_server_store::{AgentId, BuiltinAgent};
use terminal::Terminal;
use workspace::{MultiWorkspace, Toast, Workspace, notifications::NotificationId};
use zode_actions::agent::PermissionPrompts;

use crate::{
    AgentView,
    agent_view::SessionOrigin,
    automations::{self, MAX_UNATTENDED},
    first_prompt,
    orchestration::ModelChoice,
    prompt_to_agent::not_at_its_prompt,
};

/// How long a new tab is waited for before it is reported as still starting.
const STARTING_WITHIN: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(200);

/// How many tabs opened from the command line may be open before no more are
/// added: a script that goes wrong would otherwise start programs without end.
pub const MAX_OPENED: usize = 32;

#[derive(Default)]
struct OpenedTabs {
    open: Vec<AnyWeakEntity>,
    opening: Rc<Cell<usize>>,
}

impl Global for OpenedTabs {}

/// Room for one more tab opened from the command line, taken for as long as
/// this is held and then by the tab it was [given to](Self::give_to).
pub struct RoomForTab(Rc<Cell<usize>>);

impl RoomForTab {
    pub fn take(cx: &mut App) -> Result<Self> {
        let tabs = cx.default_global::<OpenedTabs>();
        tabs.open.retain(|tab| tab.is_upgradable());
        let count = tabs.open.len() + tabs.opening.get();
        ensure!(
            count < MAX_OPENED,
            "{count} tabs opened from the command line are still open; close some first"
        );
        tabs.opening.set(tabs.opening.get() + 1);
        Ok(Self(tabs.opening.clone()))
    }

    pub fn give_to<T: 'static>(self, tab: &Entity<T>, cx: &mut App) {
        let tab = tab.downgrade();
        cx.default_global::<OpenedTabs>().open.push(tab.into());
    }
}

impl Drop for RoomForTab {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// An agent tab as `zode agent list` tells of it.
#[derive(Debug, PartialEq, Eq)]
pub struct AgentTabInfo {
    /// The tab's own, never given to another while the app runs.
    pub id: u64,
    pub agent: String,
    pub title: String,
    /// Where its CLI works, on the machine its project is on.
    pub directory: Option<PathBuf>,
    pub project: Option<PathBuf>,
    /// `starting`, `idle`, `working`, `asking`, `asleep`, `exited` or `failed`.
    pub status: &'static str,
}

pub fn list_agent_tabs(cx: &App) -> Vec<AgentTabInfo> {
    crate::all_agent_tabs(cx)
        .into_iter()
        .map(|tab| {
            let view = tab.read(cx);
            let project = view
                .project()
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
            AgentTabInfo {
                id: tab.entity_id().as_u64(),
                agent: view.agent_id().to_string(),
                title: view.tab_label().to_string(),
                directory: view
                    .working_directory(cx)
                    .or_else(|| view.started_in())
                    .or_else(|| project.clone()),
                project,
                status: status(view, cx),
            }
        })
        .collect()
}

fn status(view: &AgentView, cx: &App) -> &'static str {
    if view.is_hibernated() {
        "asleep"
    } else if view.is_starting() {
        "starting"
    } else if !view.is_working(cx) {
        if view.failed_to_start().is_some() {
            "failed"
        } else {
            "exited"
        }
    } else if view.awaiting_approval() || view.shows_menu(cx) {
        "asking"
    } else if view.is_answering() {
        "working"
    } else {
        "idle"
    }
}

fn agent_tab(id: u64, cx: &App) -> Result<Entity<AgentView>> {
    crate::all_agent_tabs(cx)
        .into_iter()
        .find(|tab| tab.entity_id().as_u64() == id)
        .with_context(|| format!("There is no agent tab with id {id}"))
}

pub fn is_agent_tab(id: u64, cx: &App) -> bool {
    agent_tab(id, cx).is_ok()
}

/// The terminal the agent's CLI in tab `id` runs in, for reading.
pub fn agent_tab_terminal(id: u64, cx: &App) -> Result<Entity<Terminal>> {
    let tab = agent_tab(id, cx)?;
    let view = tab.read(cx).terminal().with_context(|| {
        format!("Tab {id} has no agent running in it, so there is nothing to read")
    })?;
    Ok(view.read(cx).terminal().clone())
}

/// Puts `text` at the input of the agent in tab `id`, for the user to send. They
/// are told so, but stay where they are: this comes at any moment, and what they
/// are typing would go to the agent if its tab were brought to the front.
pub fn send_to_agent_tab(id: u64, text: &str, cx: &mut App) -> Result<()> {
    ensure!(!text.trim().is_empty(), "There is nothing to send");
    let tab = agent_tab(id, cx)?;
    let view = tab.read(cx);
    ensure!(
        !view.is_hibernated(),
        "The agent is asleep; show its tab to wake it, then send this again"
    );
    if let Some(why) = not_at_its_prompt(view, cx) {
        bail!(why);
    }
    ensure!(
        !view.has_unsent_input(cx),
        "The agent's input holds a draft; send or clear it, then send this again"
    );
    let workspace = view
        .workspace()
        .upgrade()
        .context("The agent's project is closed")?;
    ensure!(
        tab.update(cx, |tab, cx| tab.paste_prompt(text, cx)),
        "The agent's input could not take the text; it was not sent"
    );
    let message = tr!(
        "A command left text at the input of {tab_label}, for you to send",
        tab_label = tab.read(cx).tab_label()
    );
    let toast_id = NotificationId::composite::<TextLeftAtInput>(("agent-tab", tab.entity_id()));
    let tab = tab.downgrade();
    let toast = Toast::new(toast_id, message).on_click(t("Show Tab"), move |window, cx| {
        if let Some(tab) = tab.upgrade() {
            crate::go_to_tab(&tab, window, cx);
        }
    });
    // The one in front: a window can hold several projects.
    let shown = window_of(&workspace, cx)
        .and_then(|window| window.downcast::<MultiWorkspace>())
        .and_then(|window| Some(window.read(cx).ok()?.workspace().clone()))
        .unwrap_or(workspace);
    shown.update(cx, |workspace, cx| workspace.show_toast(toast, cx));
    Ok(())
}

struct TextLeftAtInput;

/// The agent `name` stands for, when it may be started on `prompt` now.
fn check_start(name: &str, prompt: Option<&str>, cx: &App) -> Result<&'static BuiltinAgent> {
    let agent = project::known_agents()
        .find(|agent| {
            [agent.id, agent.binary, agent.display_name]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
        })
        .with_context(|| {
            let names: Vec<_> = project::offered_agents()
                .map(|agent| agent.binary)
                .collect();
            format!(
                "There is no agent called {name:?}; the names are: {}",
                names.join(", ")
            )
        })?;
    if let Some(prompt) = prompt {
        ensure!(!prompt.trim().is_empty(), "The prompt is empty");
        // One sent a prompt works with nobody watching, as those that
        // automations and other agents start do; they share the limit.
        let unattended = automations::unattended_tabs(cx) + automations::on_their_way(cx);
        ensure!(
            unattended < MAX_UNATTENDED,
            "{unattended} agents started on a prompt are still open; close some first"
        );
    }
    Ok(agent)
}

/// Opens a tab of `agent` in `directory`, a folder of `workspace`'s project,
/// behind the active one, and returns its id once it has started. A `prompt`
/// is sent to it, and it then keeps its CLI's permission prompts.
pub fn start_agent_tab(
    workspace: &Entity<Workspace>,
    agent: &str,
    directory: PathBuf,
    prompt: Option<String>,
    cx: &mut App,
) -> Task<Result<u64>> {
    let prepare = |cx: &mut App| -> Result<_> {
        let room = RoomForTab::take(cx)?;
        let agent = check_start(agent, prompt.as_deref(), cx)?;
        let window = window_of(workspace, cx).context("The project's window is closed")?;
        let on_its_way = prompt.is_some().then(|| automations::OnItsWay::note(cx));
        Ok((agent, window, room, on_its_way))
    };
    let (agent, window, room, on_its_way) = match prepare(cx) {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    let workspace = workspace.clone();
    let opened = window.update(cx, |_, window, cx| {
        window.spawn(cx, async move |cx| {
            let view = open(&workspace, agent, directory, prompt, cx).await?;
            drop(on_its_way);
            cx.update(|_, cx| room.give_to(&view, cx))?;
            wait_until_started(&view, cx).await?;
            Ok(view.entity_id().as_u64())
        })
    });
    opened.unwrap_or_else(|error| Task::ready(Err(error)))
}

async fn open(
    workspace: &Entity<Workspace>,
    agent: &'static BuiltinAgent,
    directory: PathBuf,
    prompt: Option<String>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<AgentView>> {
    if let Some(prompt) = prompt {
        return first_prompt::open_with_prompt(
            &workspace.downgrade(),
            agent.id,
            "",
            Some(directory),
            prompt,
            ModelChoice::default(),
            cx,
        )
        .await;
    }
    let opened = workspace.update_in(cx, |workspace, window, cx| {
        let origin =
            SessionOrigin::for_new_tab(&AgentId::new(agent.id.to_string())).starting_in(directory);
        AgentView::open_tracked_view(
            workspace,
            agent.id,
            origin,
            PermissionPrompts::AsConfigured,
            false,
            window,
            cx,
        )
    })?;
    opened.await.context("The agent's tab could not be opened")
}

async fn wait_until_started(view: &Entity<AgentView>, cx: &mut AsyncWindowContext) -> Result<()> {
    let view = view.downgrade();
    let mut waited = Duration::ZERO;
    loop {
        let (starting, failed) =
            view.read_with(cx, |view, _| (view.is_starting(), view.failed_to_start()))?;
        if let Some(reason) = failed {
            bail!("The agent could not be started: {reason}");
        }
        if !starting || waited >= STARTING_WITHIN {
            return Ok(());
        }
        cx.background_executor().timer(POLL).await;
        waited += POLL;
    }
}

fn window_of(workspace: &Entity<Workspace>, cx: &App) -> Option<AnyWindowHandle> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .find(|window| {
            window
                .read(cx)
                .is_ok_and(|multi_workspace| multi_workspace.workspaces().any(|w| w == workspace))
        })
        .map(Into::into)
}

/// Whether `screen`, a terminal's, shows a question that Enter would answer.
pub fn screen_asks_something(screen: &str) -> bool {
    crate::agent_view::is_menu(screen)
}

/// Each automation with its last run.
pub fn list_automations(cx: &App) -> Result<Vec<(Automation, Option<Run>)>> {
    let runner = automations::runner(cx).context(NO_AUTOMATIONS)?;
    let runner = runner.read(cx);
    if let Some(why) = runner.unreadable() {
        bail!("{why}");
    }
    let saved = runner.saved();
    Ok(saved
        .automations
        .iter()
        .map(|automation| (automation.clone(), saved.last_run(&automation.id).cloned()))
        .collect())
}

/// Runs the automation `id` now, and answers how that went once its agent has
/// been started or could not be.
pub fn run_automation(id: &str, cx: &mut App) -> Task<Result<RunStatus>> {
    let id = id.to_string();
    let prepared = || -> Result<_> {
        let runner = automations::runner(cx).context(NO_AUTOMATIONS)?;
        let state = runner.read(cx);
        if let Some(why) = state.unreadable() {
            bail!("{why}");
        }
        let saved = state.saved();
        ensure!(
            saved
                .automations
                .iter()
                .any(|automation| automation.id == id),
            "There is no automation with id {id:?}"
        );
        ensure!(!state.is_starting(&id), "It is already starting");
        let before = saved.last_run(&id).cloned();
        Ok((runner, before))
    };
    let (runner, before) = match prepared() {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    runner.update(cx, |runner, cx| runner.run_now(&id, cx));
    cx.spawn(async move |cx| {
        while runner.read_with(cx, |runner, _| runner.is_starting(&id)) {
            cx.background_executor().timer(POLL).await;
        }
        let after = runner.read_with(cx, |runner, _| runner.saved().last_run(&id).cloned());
        match after.filter(|after| Some(after) != before.as_ref()) {
            Some(Run {
                status: RunStatus::Failed { reason },
                ..
            }) => bail!(reason),
            Some(run) => Ok(run.status),
            None => bail!("It did not run; the Automations page or Zode's log says why"),
        }
    })
}

const NO_AUTOMATIONS: &str = "Automations are not running in this Zode";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_handoff::tests::{running_agent, typed_into};
    use gpui::{AppContext as _, Focusable as _, TestAppContext, VisualTestContext};

    fn show(tab: &Entity<AgentView>, screen: &str, cx: &mut VisualTestContext) {
        let terminal = tab.read_with(cx, |tab, cx| {
            tab.terminal().unwrap().read(cx).terminal().clone()
        });
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(format!("\x1b[2J\x1b[H{screen}").as_bytes(), cx)
        });
        cx.run_until_parked();
    }

    const MENU: &str = "\x1b[?2004hTrust this folder?\n\u{276f} 1. Yes\n  2. No";

    #[gpui::test]
    async fn an_agent_tab_is_listed_with_what_it_is_doing(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        let id = tab.entity_id().as_u64();
        let listed = |cx: &mut VisualTestContext| {
            let mut tabs = cx.update(|_, cx| list_agent_tabs(cx));
            assert_eq!(tabs.len(), 1);
            tabs.remove(0)
        };

        let info = listed(cx);
        assert_eq!((info.id, info.agent.as_str()), (id, "claude-acp"));
        assert_eq!(info.status, "idle");
        assert_eq!(info.project, Some(PathBuf::from(util::path!("/w"))));
        assert!(!info.title.is_empty());
        cx.update(|_, cx| {
            assert!(is_agent_tab(id, cx));
            assert!(!is_agent_tab(id + 1, cx));
        });

        show(&tab, MENU, cx);
        assert_eq!(listed(cx).status, "asking");
        show(&tab, "> ", cx);
        tab.update(cx, |tab, cx| tab.simulate_approval(true, cx));
        assert_eq!(listed(cx).status, "asking");
        tab.update(cx, |tab, cx| tab.simulate_approval(false, cx));
        tab.update(cx, |tab, cx| tab.simulate_answering(true, cx));
        assert_eq!(listed(cx).status, "working");
        tab.update(cx, |tab, cx| tab.simulate_cli_alive(false, cx));
        assert_eq!(listed(cx).status, "exited");
        tab.update(cx, |tab, _| tab.simulate_startup_failure());
        assert_eq!(listed(cx).status, "failed");
    }

    #[gpui::test]
    async fn text_is_left_at_the_input_of_an_agent_that_is_at_its_prompt(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(false, cx).await;
        let id = tab.entity_id().as_u64();
        let refused = |text: &str, cx: &mut VisualTestContext| {
            let outcome = cx.cx.update(|cx| send_to_agent_tab(id, text, cx));
            cx.run_until_parked();
            let error = outcome.expect_err("refused").to_string();
            assert!(
                typed_into(&tab, cx).is_empty(),
                "nothing was typed: {error}"
            );
            error
        };

        assert!(refused("hello", cx).contains("not at its prompt"));
        show(&tab, MENU, cx);
        assert!(refused("1", cx).contains("asking something"));
        show(&tab, "> ", cx);
        tab.update(cx, |tab, cx| tab.simulate_approval(true, cx));
        assert!(refused("y", cx).contains("permission"));
        tab.update(cx, |tab, cx| tab.simulate_approval(false, cx));
        assert!(refused("  \n", cx).contains("nothing to send"));

        cx.cx
            .update(|cx| send_to_agent_tab(id, "first\nsecond\x1b]0;x\x07\r", cx))
            .expect("taken");
        cx.run_until_parked();
        let typed = typed_into(&tab, cx).concat();
        let typed = String::from_utf8_lossy(&typed);
        assert!(typed.contains("first\nsecond"), "{typed:?}");
        assert!(!typed.contains('\r'), "Enter is the user's: {typed:?}");
        assert!(!typed.contains('\x07'), "{typed:?}");

        assert!(refused("more", cx).contains("draft"));
        cx.cx.update(|cx| {
            let error = send_to_agent_tab(id + 1, "hello", cx).expect_err("no such tab");
            assert!(error.to_string().contains("no agent tab"), "{error}");
        });
    }

    #[gpui::test]
    async fn sending_leaves_the_user_where_they_are(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        let id = tab.entity_id().as_u64();
        let workspace = tab.read_with(cx, |tab, _| tab.workspace().upgrade().unwrap());
        let edited = cx.new(|cx| workspace::item::test::TestItem::new(cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
            workspace.add_item_to_active_pane(Box::new(edited.clone()), None, true, window, cx);
        });
        cx.run_until_parked();
        let in_front = |cx: &mut VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                let front = workspace.active_item(cx).unwrap().item_id();
                (front, tab.focus_handle(cx).contains_focused(window, cx))
            })
        };
        assert_eq!(in_front(cx), (edited.entity_id(), false));

        cx.cx
            .update(|cx| send_to_agent_tab(id, "look at this", cx))
            .expect("taken");
        cx.run_until_parked();
        assert_eq!(typed_into(&tab, cx).len(), 1);
        assert_eq!(
            in_front(cx),
            (edited.entity_id(), false),
            "keys pressed now still go to what was in front"
        );
        let told = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(told, 1, "the user is told that something waits there");
    }

    #[gpui::test]
    async fn an_agents_terminal_is_given_for_reading(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        let id = tab.entity_id().as_u64();
        show(&tab, "what the agent said", cx);
        cx.update(|_, cx| {
            let terminal = agent_tab_terminal(id, cx).expect("its terminal");
            assert!(
                terminal
                    .read(cx)
                    .get_content()
                    .contains("what the agent said")
            );
            assert!(agent_tab_terminal(id + 1, cx).is_err());
        });
    }

    #[gpui::test]
    async fn an_agent_is_named_as_a_person_would_and_checked(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        let checked = |name: &str, prompt: Option<&str>, cx: &App| {
            check_start(name, prompt, cx)
                .map(|agent| agent.id)
                .map_err(|error| error.to_string())
        };
        cx.update(|_, cx| {
            for name in ["claude", "Claude", "claude-acp"] {
                assert_eq!(checked(name, None, cx), Ok("claude-acp"), "{name}");
            }
            assert_eq!(checked("codex", Some("go"), cx), Ok("codex-acp"));
            let error = checked("hal", None, cx).expect_err("unknown");
            assert!(
                error.contains("no agent called") && error.contains("claude"),
                "{error}"
            );
            let error = checked("claude", Some(" "), cx).expect_err("empty");
            assert!(error.contains("prompt"), "{error}");
        });

        // As many are on their way to a tab as may be open.
        let mut on_their_way: Vec<_> = cx.update(|_, cx| {
            (0..MAX_UNATTENDED)
                .map(|_| automations::OnItsWay::note(cx))
                .collect()
        });
        cx.update(|_, cx| {
            let error = checked("claude", Some("go"), cx).expect_err("too many");
            assert!(error.contains("still open"), "{error}");
            on_their_way.pop();
            assert_eq!(checked("claude", Some("go"), cx), Ok("claude-acp"));
        });
        drop(on_their_way);

        // As many unattended agents as automations may open already are.
        let (project, workspace) =
            tab.read_with(cx, |tab, _| (tab.project().clone(), tab.workspace()));
        let mut unattended = Vec::new();
        for _ in 0..MAX_UNATTENDED {
            let view = cx.new(|cx| {
                AgentView::test_new(
                    AgentId::new("claude-acp".to_string()),
                    zode_actions::agent::AgentViewMode::Terminal,
                    project.clone(),
                    workspace.clone(),
                    SessionOrigin::default().starting_on("work".to_string()),
                    cx,
                )
            });
            view.update(cx, |view, cx| view.simulate_cli_alive(true, cx));
            unattended.push(view);
        }
        cx.run_until_parked();
        cx.update(|_, cx| {
            let error = checked("claude", Some("go"), cx).expect_err("too many");
            assert!(error.contains("still open"), "{error}");
            assert_eq!(
                checked("claude", None, cx),
                Ok("claude-acp"),
                "one the user drives is not counted"
            );
        });
    }

    #[gpui::test]
    async fn only_so_many_tabs_are_opened(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        let workspace = tab.read_with(cx, |tab, _| tab.workspace().upgrade().unwrap());
        // It names no agent, so that nothing here can start a CLI.
        let start = |cx: &mut VisualTestContext| {
            let folder = PathBuf::from(util::path!("/w"));
            cx.update(|_, cx| start_agent_tab(&workspace, "hal", folder, None, cx))
        };
        let mut rooms: Vec<_> = cx.update(|_, cx| {
            (0..MAX_OPENED)
                .map(|_| RoomForTab::take(cx).expect("there is room"))
                .collect()
        });
        let error = start(cx).await.expect_err("full").to_string();
        assert!(error.contains("from the command line"), "{error}");

        // Taken by the tab for as long as that is open.
        let opened = cx.new(|_| ());
        let room = rooms.pop().expect("one");
        cx.update(|_, cx| room.give_to(&opened, cx));
        let error = start(cx).await.expect_err("still full").to_string();
        assert!(error.contains("from the command line"), "{error}");
        drop(opened);
        cx.run_until_parked();
        for _ in 0..2 {
            let error = start(cx).await.expect_err("no such agent").to_string();
            assert!(error.contains("no agent called"), "{error}");
        }
    }

    #[gpui::test]
    async fn a_tab_that_fails_to_start_is_an_error(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        tab.update(cx, |tab, _| tab.simulate_startup_failure());
        let view = tab.clone();
        let waited = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| wait_until_started(&view, cx).await)
        });
        let error = waited.await.expect_err("it never ran").to_string();
        assert!(error.contains("Test startup failure"), "{error}");
    }

    #[test]
    fn a_menu_is_a_question_and_a_prompt_is_not() {
        assert!(screen_asks_something(
            "Run this command?\n\u{276f} 1. Yes\n  2. No"
        ));
        assert!(!screen_asks_something("~/project \u{276f} ls\nsrc  docs"));
        assert!(!screen_asks_something("$ echo 1. first\n1. first"));
    }

    #[gpui::test]
    async fn automations_are_listed_and_run_by_id(cx: &mut TestAppContext) {
        use agent_toolkit::automations::{Automations, Trigger};

        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            let not_running = list_automations(cx).expect_err("none runs them");
            assert!(
                not_running.to_string().contains("not running"),
                "{not_running}"
            );
        });
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("automations.json");
        let automation = Automation {
            id: "nightly".into(),
            name: "Nightly".into(),
            agent: "no-such-agent".into(),
            project: folder.path().join("gone"),
            prompt: "look around".into(),
            trigger: Trigger::NewIssue {
                repo: "owner/name".into(),
            },
            own_worktree: false,
            base: None,
            model: None,
            effort: None,
            precheck: None,
            enabled: false,
            grace_minutes: 60,
            created_at: chrono::Utc::now(),
            last_slot: None,
            last_number: None,
        };
        cx.executor().allow_parking();
        agent_toolkit::store::save(
            &file,
            &Automations {
                automations: vec![automation.clone()],
                runs: Default::default(),
            },
        )
        .unwrap();
        cx.update(|cx| {
            automations::init_for_test(file.clone(), cx);
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let listed = list_automations(cx).expect("they are read");
            assert_eq!(listed, [(automation.clone(), None)]);
        });
        let unknown = cx.update(|cx| run_automation("other", cx)).await;
        let error = unknown.expect_err("no such one").to_string();
        assert!(error.contains("no automation with id"), "{error}");

        // Its project is gone, so nothing is started.
        let outcome = cx.update(|cx| run_automation("nightly", cx)).await;
        let error = outcome.expect_err("it could not run").to_string();
        assert!(!error.is_empty());
        cx.update(|cx| {
            let listed = list_automations(cx).expect("they are read");
            let last = listed[0].1.as_ref().expect("the run is kept");
            assert!(
                matches!(&last.status, RunStatus::Failed { reason } if *reason == error),
                "{:?} and {error:?}",
                last.status
            );
        });
    }
}
