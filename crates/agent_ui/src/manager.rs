//! The window for what agents share: accounts, agents to install, MCP servers,
//! skills, what was spent, automations, and agents left running.

mod accounts_page;
mod agents_page;
mod automations_page;
mod background_page;
mod mcp_page;
mod parts;
mod skills_page;
mod tasks_page;
mod usage_page;

use gpui::{
    AnyView, App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, Render, WeakEntity,
    Window,
};
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use workspace::{ModalView, Workspace};

use accounts_page::AccountsPage;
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
            // The action asks for a page, so one that is open turns to it.
            match workspace.active_modal::<AgentManager>(cx) {
                Some(manager) => {
                    manager.update(cx, |manager, cx| manager.turn_to(Page::Tasks, window, cx))
                }
                None => open(workspace, Page::Tasks, window, cx),
            }
        },
    );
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
}

impl Page {
    const ALL: [Self; 8] = [
        Self::Accounts,
        Self::Agents,
        Self::Mcp,
        Self::Skills,
        Self::Usage,
        Self::Tasks,
        Self::Automations,
        Self::Background,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Accounts => "Accounts",
            Self::Agents => "Agents",
            Self::Mcp => "MCP Servers",
            Self::Skills => "Skills",
            Self::Usage => "Tokens & Cost",
            Self::Tasks => "Team Work",
            Self::Automations => "Automations",
            Self::Background => "Background",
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
        let viewport = window.viewport_size();
        let rem = window.rem_size();
        let height = (viewport.height * 0.8).min(rems(46.).to_pixels(rem));
        let width = (viewport.width * 0.9).min(rems(64.).to_pixels(rem));
        let questions = crate::orchestration::open_decisions(cx).len();
        h_flex()
            .key_context("AgentManager")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .relative()
            .items_start()
            .w(width)
            .h(height)
            .elevation_3(cx)
            .overflow_hidden()
            .child(
                v_flex()
                    .h_full()
                    .w(rems(12.5))
                    .flex_none()
                    .px_2()
                    .py_4()
                    .gap_0p5()
                    .rounded_l_lg()
                    .border_r_1()
                    .border_color(cx.theme().colors().border_variant)
                    .bg(cx.theme().colors().panel_background)
                    .child(
                        div().px_2().pb_2().child(
                            Label::new("Manage Agents")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .children(Page::ALL.map(|page| {
                        let selected = self.page == page;
                        ListItem::new(page.title())
                            .spacing(ListItemSpacing::Sparse)
                            .rounded()
                            .toggle_state(selected)
                            .start_slot(Icon::new(page.icon()).size(IconSize::Small).color(
                                if selected {
                                    Color::Default
                                } else {
                                    Color::Muted
                                },
                            ))
                            .child(Label::new(page.title()).color(if selected {
                                Color::Default
                            } else {
                                Color::Muted
                            }))
                            .when(page == Page::Tasks && questions > 0, |item| {
                                item.end_slot(ui::CountBadge::new(questions))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.turn_to(page, window, cx)
                            }))
                    })),
            )
            .child(div().h_full().flex_1().min_w_0().child(self.view.clone()))
            .child(
                div().absolute().top_4().right_4().child(
                    IconButton::new("close-agent-manager", IconName::Close)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Close"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                ),
            )
    }
}
