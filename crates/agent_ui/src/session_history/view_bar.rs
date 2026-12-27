//! The line under the search box: the switch for every project's sessions, and
//! the menu that groups and filters what is listed.

use agent_sessions::AgentKind;
use gpui::{Anchor, Context, WeakEntity};
use i18n::t;
use ui::design_metrics::panel;
use ui::{ContextMenu, IconName, IconPosition, PopoverMenu, Switch, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::session_history::{
    panel::AgentHistoryPanel,
    view::{Age, Filters, Grouping, Listing, Scope},
};

impl AgentHistoryPanel {
    pub(crate) fn render_view_bar(
        &self,
        listing: &Listing,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let every_project = listing.scope.every_project;
        h_flex()
            .flex_none()
            .w_full()
            .px(rems_from_px(panel::SEARCH_PADDING))
            .pb(rems_from_px(panel::SEARCH_PADDING))
            .justify_between()
            .child(div().children(self.offers_every_project(cx).then(|| {
                div()
                    .debug_selector(|| "agent-history-every-project".into())
                    .child(
                        Switch::new("agent-history-every-project", every_project.into())
                            .label(t("All projects"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                let mut scope = this.scope;
                                scope.every_project = !scope.every_project;
                                this.set_scope(scope, cx);
                            })),
                    )
            })))
            .child(
                div()
                    .debug_selector(|| "agent-history-filter".into())
                    .child(filter_menu(
                        listing,
                        cx.weak_entity(),
                        self.agents_listed(cx),
                    )),
            )
    }

    /// The agents that have a session in the index, in the order they are
    /// declared: only those are worth offering as a filter.
    fn agents_listed(&self, cx: &gpui::App) -> Vec<AgentKind> {
        let listed: collections::HashSet<AgentKind> = self
            .sessions(cx)
            .iter()
            .map(|session| session.agent)
            .collect();
        AgentKind::ALL
            .into_iter()
            .filter(|agent| listed.contains(agent))
            .collect()
    }
}

fn filter_menu(
    listing: &Listing,
    panel: WeakEntity<AgentHistoryPanel>,
    agents: Vec<AgentKind>,
) -> impl IntoElement {
    let scope = listing.scope;
    let filters = listing.filters;
    PopoverMenu::new("agent-history-filter-menu")
        .menu(move |window, cx| {
            let panel = panel.clone();
            let agents = agents.clone();
            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                if scope.every_project {
                    menu = menu.header(t("Group by"));
                    for (grouping, label) in
                        [(Grouping::Project, t("Project")), (Grouping::Day, t("Day"))]
                    {
                        let panel = panel.clone();
                        let chosen = Scope { grouping, ..scope };
                        menu = menu.toggleable_entry(
                            label,
                            scope == chosen,
                            IconPosition::End,
                            None,
                            move |_, cx| {
                                panel
                                    .update(cx, |panel, cx| panel.set_scope(chosen, cx))
                                    .log_err();
                            },
                        );
                    }
                    menu = menu.separator();
                }
                let choose = |menu: ContextMenu, label: &'static str, chosen: Filters| {
                    let panel = panel.clone();
                    menu.toggleable_entry(
                        label,
                        filters == chosen,
                        IconPosition::End,
                        None,
                        move |_, cx| {
                            panel
                                .update(cx, |panel, cx| panel.set_filters(chosen, cx))
                                .log_err();
                        },
                    )
                };
                menu = menu.header(t("Agent"));
                menu = choose(
                    menu,
                    t("Any Agent"),
                    Filters {
                        agent: None,
                        ..filters
                    },
                );
                for agent in agents.iter().copied() {
                    menu = choose(
                        menu,
                        agent.label(),
                        Filters {
                            agent: Some(agent),
                            ..filters
                        },
                    );
                }
                menu = menu.separator().header(t("Last Active"));
                menu = choose(
                    menu,
                    t("Any Time"),
                    Filters {
                        age: None,
                        ..filters
                    },
                );
                for age in Age::ALL {
                    menu = choose(
                        menu,
                        age.label(),
                        Filters {
                            age: Some(age),
                            ..filters
                        },
                    );
                }
                menu = menu.separator().header(t("Tabs"));
                for (label, in_a_tab) in [
                    (t("Open or Not"), None),
                    (t("Open in a Tab"), Some(true)),
                    (t("Not Open"), Some(false)),
                ] {
                    menu = choose(
                        menu,
                        label,
                        Filters {
                            in_a_tab,
                            ..filters
                        },
                    );
                }
                menu
            }))
        })
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .trigger(
            IconButton::new("agent-history-filter", IconName::Sliders)
                .icon_size(IconSize::Small)
                .toggle_state(!filters.is_empty())
                .tooltip(Tooltip::text(t("Filter"))),
        )
}
