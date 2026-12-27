//! An agent whose turns come from its hooks sleeps only when every fact about
//! it is known and none of them says to stay awake.

use super::tests::an_agent_showing_a_terminal;
use super::*;
use crate::agent_hooks::{AgentHooks, HookedAgent};
use agent_sessions::{AgentKind, SessionProvider};
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stored {
    Settled,
    Unsettled,
    Unreadable,
}

struct Store {
    agent: AgentKind,
    says: Stored,
    asked: Arc<AtomicUsize>,
}

impl SessionProvider for Store {
    fn agent(&self) -> AgentKind {
        self.agent
    }
    fn availability(&self) -> agent_sessions::Availability {
        agent_sessions::Availability::Ready
    }
    fn list(&self) -> anyhow::Result<Vec<SessionSummary>> {
        Ok(Vec::new())
    }
    fn find(&self, _id: &str) -> anyhow::Result<Option<SessionSummary>> {
        Ok(None)
    }
    fn new_session_command(&self, _id: &str, _cwd: &Path) -> Option<agent_sessions::AgentCommand> {
        None
    }
    fn counts(&self, _session: &SessionSummary) -> anyhow::Result<agent_sessions::SessionCounts> {
        Ok(Default::default())
    }
    fn resume_command(
        &self,
        _session: &SessionSummary,
        _fork: agent_sessions::Fork,
    ) -> Option<agent_sessions::AgentCommand> {
        None
    }
    fn deletion(&self, _session: &SessionSummary) -> agent_sessions::Deletion {
        agent_sessions::Deletion::Nothing
    }
    fn work_is_settled(
        &self,
        id: &str,
        first_turn: SystemTime,
        latest_turn: SystemTime,
    ) -> anyhow::Result<bool> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        assert_eq!(id, "session-one");
        assert!(first_turn <= latest_turn);
        match self.says {
            Stored::Settled => Ok(true),
            Stored::Unsettled => Ok(false),
            Stored::Unreadable => anyhow::bail!("the database is locked"),
        }
    }
}

/// The one thing that is not as it must be for the agent to sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Nothing,
    SwitchedOff,
    OnlyTheClaudeSwitch,
    NoSessionId,
    HooksSilent,
    NoTurnOfThisLaunch,
    TurnRunning,
    Asking,
    Answering,
    Draft,
    FoundRunning,
    InView,
    StoreSaysNo,
    StoreUnreadable,
    CommandLeftRunning,
    CameBackWhileTheStoreWasRead,
}

const REASONS: [Reason; 16] = [
    Reason::Nothing,
    Reason::SwitchedOff,
    Reason::OnlyTheClaudeSwitch,
    Reason::NoSessionId,
    Reason::HooksSilent,
    Reason::NoTurnOfThisLaunch,
    Reason::TurnRunning,
    Reason::Asking,
    Reason::Answering,
    Reason::Draft,
    Reason::FoundRunning,
    Reason::InView,
    Reason::StoreSaysNo,
    Reason::StoreUnreadable,
    Reason::CommandLeftRunning,
    Reason::CameBackWhileTheStoreWasRead,
];

struct Agent {
    id: &'static str,
    kind: AgentKind,
    hooked: HookedAgent,
    start: &'static str,
    ask: &'static str,
    end: &'static str,
}

const CODEX: Agent = Agent {
    id: project::CODEX_AGENT_ID,
    kind: AgentKind::Codex,
    hooked: HookedAgent::Codex,
    start: "UserPromptSubmit",
    ask: "PermissionRequest",
    end: "Stop",
};

const OPENCODE: Agent = Agent {
    id: project::OPENCODE_AGENT_ID,
    kind: AgentKind::OpenCode,
    hooked: HookedAgent::OpenCode,
    start: "session.execution.started",
    ask: "permission.asked",
    end: "session.execution.succeeded",
};

fn switch(agent: &Agent, reason: Reason, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let agents = content.agents.get_or_insert_default();
                agents.hibernate_after_minutes = Some(1);
                agents.hibernate_idle = Some(reason == Reason::OnlyTheClaudeSwitch);
                let on = !matches!(reason, Reason::SwitchedOff | Reason::OnlyTheClaudeSwitch);
                match agent.kind {
                    AgentKind::Codex => agents.hibernate_idle_codex = Some(on),
                    _ => agents.hibernate_idle_opencode = Some(on),
                }
            });
        });
    });
}

/// Whether a tab of `agent`, idle past the wait but for `reason`, went to
/// sleep, and how often its store was asked.
async fn sleeps(agent: &Agent, reason: Reason, cx: &mut TestAppContext) -> (bool, usize) {
    let (view, cx) = an_agent_showing_a_terminal(cx).await;
    switch(agent, reason, cx);
    let (hooks, _) = AgentHooks::create(agent.hooked).unwrap();
    let events = hooks.events_path().to_path_buf();
    let hook = move |name: &str| {
        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&events)
            .unwrap()
            .write_all(format!("{name}\n").as_bytes())
            .unwrap();
    };
    let asked = Arc::new(AtomicUsize::new(0));
    let store = Store {
        agent: agent.kind,
        says: match reason {
            Reason::StoreSaysNo => Stored::Unsettled,
            Reason::StoreUnreadable => Stored::Unreadable,
            _ => Stored::Settled,
        },
        asked: asked.clone(),
    };
    view.update(cx, |view, cx| {
        view.agent = AgentId::new(agent.id.to_string());
        view.origin.intent = if reason == Reason::NoSessionId {
            SessionIntent::Untracked
        } else {
            SessionIntent::Tracked("session-one".into())
        };
        view.session_host = Some(AgentSessionHost::Local(vec![Arc::new(store)]));
        view.agent_hooks = Some(hooks);
        view.idle.processes_for_tests = Some(reason == Reason::CommandLeftRunning);
        view.follow_hooks(cx);
    });
    let follow = |cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| view.follow_hooks(cx));
    };
    match reason {
        Reason::HooksSilent => {}
        // A resumed session: it has turns on disk, and none seen since.
        Reason::NoTurnOfThisLaunch => {
            hook(agent.end);
            follow(cx);
            view.update(cx, |view, _| view.idle.had_turn = true);
        }
        _ => {
            hook(agent.start);
            follow(cx);
            if reason == Reason::Asking {
                hook(agent.ask);
                follow(cx);
            } else if reason != Reason::TurnRunning {
                hook(agent.end);
                follow(cx);
            }
        }
    }
    cx.executor().advance_clock(Duration::from_secs(1));
    view.update(cx, |view, cx| match reason {
        Reason::Answering => view.responding = true,
        Reason::Draft => type_at(view, cx),
        Reason::FoundRunning => view.idle.found_running = true,
        Reason::InView => view.in_view = true,
        _ => {}
    });

    let look = |cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| view.hibernate_if_idle(cx));
    };
    look(cx);
    cx.executor().advance_clock(Duration::from_secs(61));
    look(cx);
    if reason == Reason::CameBackWhileTheStoreWasRead {
        view.update(cx, |view, cx| {
            assert!(view.idle.check.is_some(), "the store is being asked");
            view.in_view = true;
            cx.notify();
        });
    }
    cx.run_until_parked();
    let asleep = view.read_with(cx, |view, _| view.is_hibernated());
    (asleep, asked.load(Ordering::SeqCst))
}

fn type_at(view: &mut AgentView, cx: &mut Context<AgentView>) {
    let terminal = view.terminal().unwrap().read(cx).terminal().clone();
    terminal.update(cx, |terminal, _| terminal.input(b"half a prompt".to_vec()));
}

async fn refuses_each_reason(agent: Agent, cx: &mut TestAppContext) {
    for reason in REASONS {
        let (asleep, asked) = sleeps(&agent, reason, cx).await;
        assert_eq!(asleep, reason == Reason::Nothing, "{reason:?}");
        // The store is read only once everything the tab knows allows sleep.
        let store_is_asked = matches!(
            reason,
            Reason::Nothing
                | Reason::StoreSaysNo
                | Reason::StoreUnreadable
                | Reason::CommandLeftRunning
                | Reason::CameBackWhileTheStoreWasRead
        );
        assert_eq!(asked > 0, store_is_asked, "{reason:?}");
    }
}

#[gpui::test]
async fn an_idle_codex_sleeps_only_when_every_fact_allows(cx: &mut TestAppContext) {
    refuses_each_reason(CODEX, cx).await;
}

#[gpui::test]
async fn an_idle_opencode_sleeps_only_when_every_fact_allows(cx: &mut TestAppContext) {
    refuses_each_reason(OPENCODE, cx).await;
}

/// Copilot reports its subagents to nobody, so nothing can say one is not at
/// work, and no switch puts it to sleep.
#[gpui::test]
async fn an_idle_copilot_is_never_put_to_sleep(cx: &mut TestAppContext) {
    let copilot = Agent {
        id: project::COPILOT_AGENT_ID,
        kind: AgentKind::Copilot,
        hooked: HookedAgent::Copilot,
        ..CODEX
    };
    assert_eq!(sleeps(&copilot, Reason::Nothing, cx).await, (false, 0));
}
