//! The window for what agents share: accounts, agents to install, MCP servers,
//! skills, what was spent, automations, and agents left running.

mod accounts_page;
mod activity_page;
mod agents_page;
mod automations_page;
mod background_page;
mod mcp_page;
mod parts;
mod quota_history;
mod skills_page;
mod tasks_page;
mod usage_page;
mod usage_sources;

use gpui::{
    AnyView, App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, Render, WeakEntity,
    Window,
};
use i18n::t;
use ui::prelude::*;
use ui_input::manager_parts::{ManagerEntry, manager_window};
use workspace::{ModalView, Workspace};

use accounts_page::AccountsPage;
use activity_page::ActivityPage;
use agents_page::AgentsPage;
use automations_page::AutomationsPage;
use background_page::BackgroundPage;
use mcp_page::McpPage;
use skills_page::SkillsPage;
use tasks_page::TasksPage;
use usage_page::UsagePage;

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &zode_actions::agent::ManageAgents, window, cx| {
            open(workspace, Page::Accounts, window, cx);
        },
    );
    workspace.register_action(
        |workspace, _: &zode_actions::agent::ReviewAgentTasks, window, cx| {
            show(workspace, Page::Tasks, window, cx);
        },
    );
    workspace.register_action(
        |workspace, _: &zode_actions::agent::ReviewAgentUsage, window, cx| {
            show(workspace, Page::Usage, window, cx);
        },
    );
}

/// For an action that asks for a page: a window that is open turns to it.
fn show(workspace: &mut Workspace, page: Page, window: &mut Window, cx: &mut Context<Workspace>) {
    match workspace.active_modal::<AgentManager>(cx) {
        Some(manager) => manager.update(cx, |manager, cx| manager.turn_to(page, window, cx)),
        None => open(workspace, page, window, cx),
    }
}

fn open(workspace: &mut Workspace, page: Page, window: &mut Window, cx: &mut Context<Workspace>) {
    let handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, |window, cx| {
        AgentManager::new(handle, page, window, cx)
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Accounts,
    Agents,
    Mcp,
    Skills,
    Usage,
    Tasks,
    Automations,
    Background,
    Activity,
}

impl Page {
    const ALL: [Self; 9] = [
        Self::Accounts,
        Self::Agents,
        Self::Mcp,
        Self::Skills,
        Self::Usage,
        Self::Tasks,
        Self::Automations,
        Self::Background,
        Self::Activity,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Accounts => t("Accounts"),
            Self::Agents => t("Agents"),
            Self::Mcp => t("MCP Servers"),
            Self::Skills => t("Skills"),
            Self::Usage => t("Tokens & Cost"),
            Self::Tasks => t("Team Work"),
            Self::Automations => t("Automations"),
            Self::Background => t("Background"),
            Self::Activity => t("Activity"),
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Accounts => IconName::Person,
            Self::Agents => IconName::Sparkle,
            Self::Mcp => IconName::Server,
            Self::Skills => IconName::Book,
            Self::Usage => IconName::HistoryRerun,
            Self::Tasks => IconName::ListTree,
            Self::Automations => IconName::Clock,
            Self::Background => IconName::Terminal,
            Self::Activity => IconName::BoltOutlined,
        }
    }

    fn open(self, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) -> AnyView {
        match self {
            Self::Accounts => cx.new(|cx| AccountsPage::new(workspace, window, cx)).into(),
            Self::Agents => cx.new(|cx| AgentsPage::new(workspace, window, cx)).into(),
            Self::Mcp => cx.new(|cx| McpPage::new(window, cx)).into(),
            Self::Skills => cx.new(|cx| SkillsPage::new(window, cx)).into(),
            Self::Usage => cx.new(UsagePage::new).into(),
            Self::Tasks => cx.new(TasksPage::new).into(),
            Self::Automations => cx
                .new(|cx| AutomationsPage::new(workspace, window, cx))
                .into(),
            Self::Background => cx.new(BackgroundPage::new).into(),
            Self::Activity => cx.new(ActivityPage::new).into(),
        }
    }
}

pub(crate) struct AgentManager {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    page: Page,
    view: AnyView,
}

impl AgentManager {
    fn new(
        workspace: WeakEntity<Workspace>,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The number of open questions is on the list of pages.
        cx.observe_global::<crate::orchestration::Orchestration>(|_, cx| cx.notify())
            .detach();
        Self {
            view: page.open(workspace.clone(), window, cx),
            workspace,
            focus_handle: cx.focus_handle(),
            page,
        }
    }

    fn turn_to(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        self.page = page;
        // The field that had the focus goes with its page, and Escape is heard
        // only where the focus is.
        window.focus(&self.focus_handle, cx);
        self.view = page.open(self.workspace.clone(), window, cx);
        cx.notify();
    }
}

impl Focusable for AgentManager {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for AgentManager {}
impl ModalView for AgentManager {
    fn has_own_close_button(&self) -> bool {
        true
    }
}

impl Render for AgentManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let questions = crate::orchestration::open_decisions(cx).len();
        let entries = Page::ALL.map(|page| ManagerEntry {
            title: page.title(),
            icon: page.icon(),
            selected: self.page == page,
            count: if page == Page::Tasks { questions } else { 0 },
            on_click: Box::new(
                cx.listener(move |this, _, window, cx| this.turn_to(page, window, cx)),
            ),
        });
        manager_window(
            t("Manage Agents"),
            entries,
            self.view.clone(),
            cx.listener(|_, _, _, cx| cx.emit(DismissEvent)),
            window,
            cx,
        )
        .key_context("AgentManager")
        .track_focus(&self.focus_handle)
        .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
    }
}
