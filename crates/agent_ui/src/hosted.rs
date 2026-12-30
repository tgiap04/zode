//! A tab whose agent the agent host runs, so that it goes on after the app is
//! quit. Off unless the user turned it on.

#[cfg(any(test, feature = "test-support"))]
use std::sync::{Arc, Mutex};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use agent_host::Hosted;
use anyhow::Result;
use gpui::{App, AppContext as _, Context, Task};
use i18n::mark;
use project::{AgentId, hosted_terminals::agent_host_directory};
use serde::{Deserialize, Serialize};

use crate::agent_view::AgentView;

/// What a tab has to know to find its agent again, and what it cannot learn
/// from the agent once it has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HostedTab {
    pub(crate) id: String,
    /// A tab that comes back must still say its agent asks for nothing.
    pub(crate) bypassed: bool,
    #[serde(default)]
    pub(crate) account_home: Option<PathBuf>,
    /// The session it runs, as [`session_key`] names it.
    #[serde(default)]
    pub(crate) session: Option<String>,
    #[serde(default)]
    pub(crate) agent: String,
    /// Whether its permission prompts are to stay, as [`AgentView`] keeps it.
    #[serde(default)]
    pub(crate) keeps_prompts: bool,
    /// When it was started. A session last written before that is not its own.
    #[serde(default)]
    pub(crate) started_at: Option<SystemTime>,
}

pub(crate) fn session_key(agent: &AgentId, session: &str) -> String {
    format!("{agent}:{session}")
}

/// How long an agent that was told to end may take before it is given up on.
const END_WITHIN: Duration = Duration::from_secs(5);

/// The agents the host runs, with what their tabs left with it. Blocking.
fn running() -> Result<Vec<(Hosted, Option<HostedTab>)>> {
    Ok(listed()?
        .into_iter()
        .map(|agent| {
            let tab = HostedTab::from_stored(&agent.note);
            (agent, tab)
        })
        .collect())
}

#[cfg(not(any(test, feature = "test-support")))]
fn listed() -> Result<Vec<Hosted>> {
    agent_host::list(&agent_host_directory())
}

/// A test never asks the real agent host, as a delete of sessions would here.
#[cfg(any(test, feature = "test-support"))]
fn listed() -> Result<Vec<Hosted>> {
    Ok(Vec::new())
}

/// What a tab that starts is about.
pub(crate) struct Wanted {
    /// The agent it showed when the app was last quit.
    pub(crate) remembered: Option<HostedTab>,
    pub(crate) session: Option<String>,
    pub(crate) agent: String,
    /// The folder of the session it is to go on with, and when that was last
    /// written. `None` when this tab ran it last: it knows who wrote it.
    pub(crate) resumes: Option<(PathBuf, SystemTime)>,
}

pub(crate) enum LeftRunning {
    Nothing,
    /// It runs and no tab shows it.
    Found(HostedTab),
    /// Starting another could have two CLIs write one transcript, and this one
    /// is not to be had. Says why.
    Taken(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
enum Match {
    Nothing,
    Free(usize),
    InATab,
    Ending(usize),
    /// One that never said which session it runs, in a tab or not.
    MayBe {
        in_a_tab: bool,
    },
}

fn find(agents: &[(Hosted, Option<HostedTab>)], wanted: &Wanted) -> Match {
    for (index, (agent, tab)) in agents.iter().enumerate() {
        let remembered = wanted.remembered.as_ref().map(|tab| &tab.id) == Some(&agent.id);
        let session = tab.as_ref().and_then(|tab| tab.session.as_ref());
        if !remembered && (session.is_none() || session != wanted.session.as_ref()) {
            continue;
        }
        return if agent.ending {
            Match::Ending(index)
        } else if agent.attached {
            Match::InATab
        } else {
            Match::Free(index)
        };
    }
    let may_be = |(agent, tab): &(Hosted, Option<HostedTab>)| {
        let (Some((folder, written)), Some(tab)) = (&wanted.resumes, tab) else {
            return false;
        };
        let runs_in = agent.working_directory.as_deref().map(dunce::simplified);
        !agent.ending
            && tab.session.is_none()
            && tab.agent == wanted.agent
            && runs_in == Some(dunce::simplified(folder))
            && tab.started_at.is_none_or(|started| *written >= started)
    };
    match agents.iter().find(|agent| may_be(agent)) {
        Some((agent, _)) => Match::MayBe {
            in_a_tab: agent.attached,
        },
        None => Match::Nothing,
    }
}

/// How long a tab that was just closed may take to let go of its agent.
const LET_GO_WITHIN: Duration = Duration::from_secs(2);

/// The agent that already runs what a tab is about, as when its project was not
/// reopened. Blocking.
pub(crate) fn left_running(wanted: Wanted) -> Result<LeftRunning> {
    let asked = Instant::now();
    loop {
        let mut agents = running()?;
        match find(&agents, &wanted) {
            Match::Nothing => return Ok(LeftRunning::Nothing),
            Match::Free(index) => {
                let (_, tab) = agents.swap_remove(index);
                return Ok(tab
                    .or(wanted.remembered)
                    .map_or(LeftRunning::Nothing, LeftRunning::Found));
            }
            Match::Ending(index) => {
                anyhow::ensure!(
                    end_and_wait(&agents[index].0.id)?,
                    mark("the agent that had this session was stopped and has not ended yet")
                );
                return Ok(LeftRunning::Nothing);
            }
            Match::InATab if asked.elapsed() < LET_GO_WITHIN => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Match::InATab => {
                return Ok(LeftRunning::Taken(mark(
                    "Another tab is showing the agent of this session. Go on there, or close \
                     that tab and try again.",
                )));
            }
            Match::MayBe { in_a_tab: true } => {
                return Ok(LeftRunning::Taken(mark(
                    "An agent in another tab may be on this session: it runs in the same folder, \
                     and has been running since before the session was last written. Go on there, \
                     or close that tab and try again.",
                )));
            }
            Match::MayBe { in_a_tab: false } => {
                return Ok(LeftRunning::Taken(mark(
                    "An agent running in the background in this folder may be on this session. \
                     Look at the Background page under Manage Agents, and stop it there first.",
                )));
            }
        }
    }
}

/// Whether any agent, in a tab or not, runs under the account at `home`.
/// Blocking.
pub(crate) fn any_under_account(home: &Path) -> Result<bool> {
    Ok(running()?
        .iter()
        .filter_map(|(_, tab)| tab.as_ref())
        .any(|tab| tab.account_home.as_deref() == Some(home)))
}

/// Ends an agent and waits until it has: true once it is gone. Blocking.
pub(crate) fn end_and_wait(id: &str) -> Result<bool> {
    end_and_wait_in(id, || agent_host::list(&agent_host_directory()))
}

/// [`end_and_wait`] for an ordinary terminal that is kept running. Blocking.
pub(crate) fn end_terminal_and_wait(id: &str) -> Result<bool> {
    end_and_wait_in(id, || {
        Ok(agent_host::list_terminals(&agent_host_directory())?.unwrap_or_default())
    })
}

fn end_and_wait_in(id: &str, running: impl Fn() -> Result<Vec<Hosted>>) -> Result<bool> {
    agent_host::kill(&agent_host_directory(), id.to_string())?;
    let asked = Instant::now();
    loop {
        if running()?.iter().all(|hosted| hosted.id != id) {
            return Ok(true);
        }
        if asked.elapsed() > END_WITHIN {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The agents the host runs in one checkout of this machine, in a tab or not,
/// and none of those in a checkout nested in it.
#[derive(Clone)]
pub struct BackgroundAgents {
    folder: PathBuf,
    other_checkouts: Vec<PathBuf>,
}

impl BackgroundAgents {
    pub fn in_checkout(folder: PathBuf, other_checkouts: &[PathBuf]) -> Self {
        Self {
            folder,
            other_checkouts: other_checkouts.to_vec(),
        }
    }

    /// One value for each, true when a tab shows it.
    pub fn attached(&self, cx: &App) -> Task<Result<Vec<bool>>> {
        let (this, host) = (self.clone(), AgentHost::current(cx));
        cx.background_spawn(async move {
            Ok(this
                .running(&host)?
                .iter()
                .map(|agent| agent.attached)
                .collect())
        })
    }

    /// Ends them all: true once every one is gone.
    pub fn end(&self, cx: &App) -> Task<Result<bool>> {
        let (this, host) = (self.clone(), AgentHost::current(cx));
        cx.background_spawn(async move {
            let mut ended = true;
            for agent in this.running(&host)? {
                ended &= host.end(&agent.id)?;
            }
            Ok(ended)
        })
    }

    /// Puts agents that no tab shows in the place of the agent host: each one's
    /// folder, and whether it ends when told to. Returns those still running.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stand_in(
        agents: Vec<(PathBuf, bool)>,
        cx: &mut App,
    ) -> Arc<Mutex<Vec<(PathBuf, bool)>>> {
        let agents = Arc::new(Mutex::new(agents));
        cx.set_global(StandInAgents(agents.clone()));
        agents
    }

    fn running(&self, host: &AgentHost) -> Result<Vec<Hosted>> {
        Ok(in_folder(
            host.agents()?,
            &self.folder,
            &self.other_checkouts,
        ))
    }
}

fn in_folder(agents: Vec<Hosted>, folder: &Path, other_checkouts: &[PathBuf]) -> Vec<Hosted> {
    // One that holds `folder`, as the main checkout may, takes nothing from it.
    let nested: Vec<&PathBuf> = other_checkouts
        .iter()
        .filter(|other| is_inside(other, folder) && !is_inside(folder, other))
        .collect();
    agents
        .into_iter()
        .filter(|agent| {
            agent.working_directory.as_deref().is_some_and(|directory| {
                is_inside(directory, folder)
                    && !nested.iter().any(|other| is_inside(directory, other))
            })
        })
        .collect()
}

/// Whether `directory` is `folder` or under it. Windows takes either case for
/// the same folder, and a process keeps the one it was given.
pub fn is_inside(directory: &Path, folder: &Path) -> bool {
    let plain = |path: &Path| {
        let path = dunce::simplified(path);
        if cfg!(windows) {
            PathBuf::from(path.to_string_lossy().to_lowercase())
        } else {
            path.to_path_buf()
        }
    };
    plain(directory).starts_with(plain(folder))
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
struct StandInAgents(Arc<Mutex<Vec<(PathBuf, bool)>>>);

#[cfg(any(test, feature = "test-support"))]
impl gpui::Global for StandInAgents {}

/// Where [`BackgroundAgents`] asks: the agent host, or what a test puts in its
/// place. A test build has no way to the real one.
enum AgentHost {
    #[cfg(not(any(test, feature = "test-support")))]
    Process,
    #[cfg(any(test, feature = "test-support"))]
    StandIn(StandInAgents),
}

impl AgentHost {
    #[cfg(not(any(test, feature = "test-support")))]
    fn current(_: &App) -> Self {
        Self::Process
    }

    /// With no stand-in set, one that runs nothing.
    #[cfg(any(test, feature = "test-support"))]
    fn current(cx: &App) -> Self {
        Self::StandIn(
            cx.try_global::<StandInAgents>()
                .cloned()
                .unwrap_or_default(),
        )
    }

    /// Blocking.
    fn agents(&self) -> Result<Vec<Hosted>> {
        match self {
            #[cfg(not(any(test, feature = "test-support")))]
            Self::Process => agent_host::list(&agent_host_directory()),
            #[cfg(any(test, feature = "test-support"))]
            Self::StandIn(StandInAgents(agents)) => Ok(agents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(folder, _)| Hosted {
                    id: folder.to_string_lossy().into_owned(),
                    label: String::new(),
                    working_directory: Some(folder.clone()),
                    pid: 0,
                    attached: false,
                    ending: false,
                    note: String::new(),
                    foreground: None,
                })
                .collect()),
        }
    }

    /// True once the agent is gone. Blocking.
    fn end(&self, id: &str) -> Result<bool> {
        match self {
            #[cfg(not(any(test, feature = "test-support")))]
            Self::Process => end_and_wait(id),
            #[cfg(any(test, feature = "test-support"))]
            Self::StandIn(StandInAgents(agents)) => {
                let mut agents = agents
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let before = agents.len();
                agents.retain(|(folder, ends)| !(*ends && folder.to_string_lossy() == id));
                Ok(agents.len() < before)
            }
        }
    }
}

/// What running agents mean for the deletion of a session.
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    None,
    /// It runs the session, and has to end first.
    Runs,
    /// It has no tab and never said which session it runs. It may be this one.
    MayRun,
}

fn hold_on(sessions: &[(AgentId, String)], attached: bool, tab: Option<&HostedTab>) -> Hold {
    let Some(tab) = tab else {
        return Hold::None;
    };
    match &tab.session {
        Some(session) if sessions.iter().any(|(_, key)| key == session) => Hold::Runs,
        None if !attached
            && sessions
                .iter()
                .any(|(agent, _)| agent.as_ref() == tab.agent) =>
        {
            Hold::MayRun
        }
        _ => Hold::None,
    }
}

/// Ends the agents that run any of `sessions`: true once none can be. Blocking.
pub(crate) fn end_sessions(sessions: &[(AgentId, String)]) -> Result<bool> {
    let mut ended = true;
    for (agent, tab) in running()? {
        match hold_on(sessions, agent.attached, tab.as_ref()) {
            Hold::None => {}
            Hold::Runs => ended &= end_and_wait(&agent.id)?,
            Hold::MayRun => ended = false,
        }
    }
    Ok(ended)
}

/// Tells the host what a tab's agent is about now.
pub(crate) fn note(tab: &HostedTab, cx: &App) {
    let Some(note) = tab.to_stored() else { return };
    let id = tab.id.clone();
    cx.background_spawn(async move { agent_host::set_note(&agent_host_directory(), id, note) })
        .detach_and_log_err(cx);
}

impl HostedTab {
    pub(crate) fn from_stored(stored: &str) -> Option<Self> {
        serde_json::from_str(stored)
            .inspect_err(|error| log::warn!("a tab's background agent: {error}"))
            .ok()
    }

    pub(crate) fn to_stored(&self) -> Option<String> {
        serde_json::to_string(self)
            .inspect_err(|error| log::error!("a tab's background agent: {error}"))
            .ok()
    }
}

/// The id to run a new agent under, when it is to outlive the app.
pub(crate) fn id_for_launch(is_local: bool, cx: &App) -> Option<String> {
    (is_local && crate::agents_settings::AgentsSettings::current(cx).keep_running)
        .then(|| uuid::Uuid::new_v4().to_string())
}

/// [`end_and_wait`] off the main thread. What fails is only logged: the agent
/// is still listed on the manager's Background page.
pub(crate) fn end(id: String, cx: &App) -> Task<()> {
    cx.background_spawn(async move {
        match end_and_wait(&id) {
            Ok(true) => {}
            Ok(false) => log::warn!("the background agent {id} has not ended"),
            Err(error) => log::warn!("ending the background agent {id}: {error:#}"),
        }
    })
}

/// Ends the agent of a tab the user closed. A window that closes, or an app
/// that quits, drops its tabs without closing them, and their agents go on.
pub(crate) fn end_when_closed(cx: &mut Context<AgentView>) {
    cx.on_release(|view, cx| {
        if view.closed_by_user.get() {
            view.end_hosted(cx).detach();
            view.end_unreached(cx);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_tab_reads_back_and_a_broken_one_is_none() {
        let tab = HostedTab {
            id: "a".into(),
            bypassed: true,
            account_home: Some("/accounts/work".into()),
            session: Some("claude-acp:1".into()),
            agent: "claude-acp".into(),
            keeps_prompts: true,
            started_at: Some(SystemTime::now()),
        };
        assert_eq!(HostedTab::from_stored(&tab.to_stored().unwrap()), Some(tab));
        assert_eq!(HostedTab::from_stored("{}"), None);
        assert_eq!(HostedTab::from_stored(""), None);
    }

    #[test]
    fn a_session_an_agent_has_is_never_started_a_second_time() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let agent = |id: &str, attached, ending| Hosted {
            id: id.into(),
            label: String::new(),
            working_directory: Some("/work".into()),
            pid: 1,
            attached,
            ending,
            note: String::new(),
            foreground: None,
        };
        let tab = |id: &str, session: Option<&str>| {
            Some(HostedTab {
                id: id.into(),
                bypassed: false,
                account_home: None,
                session: session.map(str::to_string),
                agent: "codex-acp".into(),
                keeps_prompts: false,
                started_at: Some(at(10)),
            })
        };
        let wanted = |remembered: Option<&str>, session: &str, folder: Option<&str>| Wanted {
            remembered: remembered.and_then(|id| tab(id, None)),
            session: Some(session.into()),
            agent: "codex-acp".into(),
            resumes: folder.map(|folder| (PathBuf::from(folder), at(20))),
        };
        let one = |attached, ending| [(agent("a", attached, ending), tab("a", Some("s")))];
        let s = wanted(None, "s", None);
        assert_eq!(find(&one(false, false), &s), Match::Free(0));
        assert_eq!(find(&one(true, false), &s), Match::InATab);
        assert_eq!(find(&one(true, true), &s), Match::Ending(0));
        assert_eq!(
            find(&one(false, false), &wanted(None, "t", Some("/work"))),
            Match::Nothing
        );
        assert_eq!(
            find(&one(true, false), &wanted(Some("a"), "t", None)),
            Match::InATab,
            "a restored tab does not take it from another"
        );

        let silent = |attached| [(agent("a", attached, false), tab("a", None))];
        let resumed = wanted(None, "s", Some("/work"));
        for in_a_tab in [true, false] {
            assert_eq!(find(&silent(in_a_tab), &resumed), Match::MayBe { in_a_tab });
            let older = Wanted {
                resumes: Some(("/work".into(), at(5))),
                ..wanted(None, "s", None)
            };
            assert_eq!(
                find(&silent(in_a_tab), &older),
                Match::Nothing,
                "not written since that agent started"
            );
        }
        for other in [wanted(None, "s", None), wanted(None, "s", Some("/else"))] {
            assert_eq!(find(&silent(false), &other), Match::Nothing);
        }
        assert_eq!(
            find(&silent(false), &wanted(Some("a"), "s", None)),
            Match::Free(0)
        );
    }

    fn working_in(id: &str, folder: Option<&str>) -> Hosted {
        Hosted {
            id: id.into(),
            label: String::new(),
            working_directory: folder.map(PathBuf::from),
            pid: 1,
            attached: false,
            ending: false,
            note: String::new(),
            foreground: None,
        }
    }

    fn found(agents: Vec<Hosted>, folder: &str, other_checkouts: &[&str]) -> Vec<String> {
        let other_checkouts: Vec<PathBuf> = other_checkouts.iter().map(PathBuf::from).collect();
        in_folder(agents, Path::new(folder), &other_checkouts)
            .into_iter()
            .map(|agent| agent.id)
            .collect()
    }

    #[test]
    fn an_agent_is_in_a_checkout_by_the_folder_it_works_in() {
        let agents = vec![
            working_in("root", Some("/work/wt")),
            working_in("below", Some("/work/wt/src")),
            working_in("nested", Some("/work/wt/inner/src")),
            working_in("beside", Some("/work/wt-2")),
            working_in("above", Some("/work")),
            working_in("nowhere", None),
        ];
        // The main checkout holds this one, which takes nothing from it.
        assert_eq!(
            found(agents, "/work/wt", &["/work", "/work/wt/inner"]),
            ["root", "below"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_folder_is_the_same_folder_however_it_is_written() {
        let agents = vec![
            working_in("cased", Some(r"C:\Work\WT\src")),
            working_in("verbatim", Some(r"\\?\C:\work\wt")),
            working_in("elsewhere", Some(r"D:\work\wt")),
        ];
        assert_eq!(found(agents, "c:/work/wt", &[]), ["cased", "verbatim"]);
    }

    #[gpui::test]
    fn a_test_that_puts_no_stand_in_asks_no_agent_host(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| assert!(matches!(AgentHost::current(cx), AgentHost::StandIn(_))));
    }

    #[test]
    fn a_session_is_held_by_its_agent_and_by_one_that_may_be_its() {
        let claude = AgentId::new("claude-acp");
        let deleted = [(claude.clone(), session_key(&claude, "1"))];
        let tab = |agent: &str, session: Option<&str>| HostedTab {
            id: "a".into(),
            bypassed: false,
            account_home: None,
            session: session.map(|id| session_key(&AgentId::new(agent.to_string()), id)),
            agent: agent.into(),
            keeps_prompts: false,
            started_at: None,
        };
        let hold = |attached, tab: HostedTab| hold_on(&deleted, attached, Some(&tab));
        assert_eq!(hold(true, tab("claude-acp", Some("1"))), Hold::Runs);
        assert_eq!(hold(false, tab("claude-acp", Some("2"))), Hold::None);
        assert_eq!(hold(false, tab("codex-acp", Some("1"))), Hold::None);
        assert_eq!(hold(false, tab("claude-acp", None)), Hold::MayRun);
        assert_eq!(hold(true, tab("claude-acp", None)), Hold::None);
        assert_eq!(hold(false, tab("codex-acp", None)), Hold::None);
    }
}
