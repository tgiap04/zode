use collections::HashSet;
use gpui::{Context, Entity, Render, SharedString, WeakEntity, Window};
use ui::prelude::*;
use ui_input::InputField;
use workspace::Workspace;

use super::parts::{Fallible, agent_glyph, card, empty, muted, page, redraw_on_edit, row, section};

/// Every agent Zode can open, with a way to install the ones that are missing.
pub(super) struct AgentsPage {
    workspace: WeakEntity<Workspace>,
    /// `None` until the `PATH` has been searched.
    installed: Option<HashSet<&'static str>>,
    filter: Entity<InputField>,
    problem: Option<SharedString>,
}

impl Fallible for AgentsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl AgentsPage {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            InputField::new(window, cx, "Filter agents").start_icon(IconName::MagnifyingGlass)
        });
        redraw_on_edit(&filter, window, cx);
        let mut page = Self {
            workspace,
            installed: None,
            filter,
            problem: None,
        };
        page.search(cx);
        page
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.installed = None;
        Self::work(
            cx,
            || {
                // The menus read the same search.
                project::refresh_installed_agents();
                Ok(project::known_agents()
                    .filter(|agent| which::which(agent.binary).is_ok())
                    .map(|agent| agent.id)
                    .collect())
            },
            |this, installed, _| this.installed = Some(installed),
        );
    }
}

impl Render for AgentsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = page(
            "Agents",
            "Every agent Zode can open. Install… types the vendor's command into a terminal \
             and leaves running it to you.",
            self.problem.as_ref(),
        )
        .action(
            Button::new("search-again", "Look Again")
                .start_icon(Icon::new(IconName::RotateCw).size(IconSize::Small))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.search(cx);
                    cx.notify();
                })),
        );
        let Some(installed) = &self.installed else {
            return body.when(self.problem.is_none(), |body| {
                body.child(muted("Looking for agents…"))
            });
        };
        let wanted = self.filter.read(cx).text(cx).trim().to_lowercase();
        let (here, missing): (Vec<_>, Vec<_>) = project::known_agents()
            .filter(|agent| agent.display_name.to_lowercase().contains(&wanted))
            .partition(|agent| installed.contains(agent.id));
        let here: Vec<_> = here
            .into_iter()
            .map(|agent| {
                let id = agent.id;
                row(
                    agent_glyph(id),
                    Label::new(agent.display_name),
                    None,
                    Button::new(SharedString::from(format!("open-{id}")), "Open")
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.workspace
                                .update(cx, |workspace, cx| {
                                    workspace.hide_modal(window, cx);
                                    crate::AgentView::open(workspace, id, None, window, cx);
                                })
                                .ok();
                        })),
                )
            })
            .collect();
        let missing: Vec<_> = missing
            .into_iter()
            .map(|agent| {
                let id = agent.id;
                let command = agent.install_command();
                let docs = agent.docs_url;
                row(
                    agent_glyph(id),
                    Label::new(agent.display_name),
                    Some(command.into()),
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new(SharedString::from(format!("docs-{id}")), "Docs")
                                .on_click(move |_, _, cx| cx.open_url(docs)),
                        )
                        .child(
                            Button::new(SharedString::from(format!("install-{id}")), "Install…")
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.workspace
                                        .update(cx, |workspace, cx| {
                                            workspace.hide_modal(window, cx);
                                            crate::missing_binary::open_install_terminal(
                                                workspace, command, window, cx,
                                            );
                                        })
                                        .ok();
                                })),
                        ),
                )
            })
            .collect();
        body.child(self.filter.clone())
            .when(here.is_empty() && missing.is_empty(), |body| {
                body.child(empty(
                    IconName::MagnifyingGlass,
                    "No agent by that name",
                    "Change the filter to see the others",
                    cx,
                ))
            })
            .when(!here.is_empty(), |body| {
                body.child(section(format!("Installed ({})", here.len())).child(card(here, cx)))
            })
            .when(!missing.is_empty(), |body| {
                body.child(
                    section(format!("Not installed ({})", missing.len())).child(card(missing, cx)),
                )
            })
    }
}
