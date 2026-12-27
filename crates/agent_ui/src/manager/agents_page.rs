use collections::{HashMap, HashSet};
use gpui::{Context, Entity, Render, SharedString, Task, WeakEntity, Window};
use i18n::{t, tr};
use ui::prelude::*;
use ui_input::InputField;
use util::ResultExt as _;
use workspace::Workspace;

use super::parts::{Fallible, agent_glyph, card, empty, muted, page, redraw_on_edit, row, section};
use crate::cli_versions::{self, Checked};

/// Every agent Zode can open, with a way to install the ones that are missing.
pub(super) struct AgentsPage {
    workspace: WeakEntity<Workspace>,
    /// `None` until the `PATH` has been searched.
    installed: Option<HashSet<&'static str>>,
    filter: Entity<InputField>,
    problem: Option<SharedString>,
    /// What was last asked of each installed CLI; `None` while it is asked.
    versions: HashMap<&'static str, Option<Checked>>,
    /// The questions still out, dropped with the page.
    checks: Vec<Task<()>>,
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
            InputField::new(window, cx, t("Filter agents")).start_icon(IconName::MagnifyingGlass)
        });
        redraw_on_edit(&filter, window, cx);
        let mut page = Self {
            workspace,
            installed: None,
            filter,
            problem: None,
            versions: HashMap::default(),
            checks: Vec::new(),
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

impl AgentsPage {
    /// Asks every installed CLI its version, and its registry, where one is
    /// known, for the newest.
    fn check_versions(&mut self, cx: &mut Context<Self>) {
        let Some(installed) = &self.installed else {
            return;
        };
        self.versions.clear();
        self.checks.clear();
        for agent in project::known_agents().filter(|agent| installed.contains(agent.id)) {
            let (id, binary) = (agent.id, agent.binary);
            self.versions.insert(id, None);
            let http = cx.http_client();
            let executor = cx.background_executor().clone();
            let asked = cx.background_spawn(async move {
                let installed = async {
                    let path = which::which(binary)?;
                    crate::agent_hooks_launch::ask_version(&path, &executor).await
                };
                let latest = async {
                    let package = cli_versions::npm_package(id)?;
                    cli_versions::latest_version(http, package, &executor)
                        .await
                        .log_err()
                };
                let (installed, latest) = futures::join!(installed, latest);
                Checked {
                    installed: installed.log_err(),
                    latest,
                }
            });
            self.checks.push(cx.spawn(async move |this, cx| {
                let checked = asked.await;
                this.update(cx, |this, cx| {
                    this.versions.insert(id, Some(checked));
                    cx.notify();
                })
                .log_err();
            }));
        }
        cx.notify();
    }

    /// Types `command` into a new terminal and leaves running it to the user.
    fn type_in_terminal(
        &mut self,
        command: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.hide_modal(window, cx);
                crate::missing_binary::open_install_terminal(workspace, command, window, cx);
            })
            .log_err();
    }
}

impl Render for AgentsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = page(
            t("Agents"),
            t(
                "Every agent Zode can open. Install… and Update… type the vendor's command into a \
             terminal and leave running it to you.",
            ),
            self.problem.as_ref(),
        )
        .action(
            Button::new("check-versions", t("Check Versions"))
                .disabled(self.installed.is_none())
                .on_click(cx.listener(|this, _, _, cx| this.check_versions(cx))),
        )
        .action(
            Button::new("search-again", t("Look Again"))
                .start_icon(Icon::new(IconName::RotateCw).size(IconSize::Small))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.search(cx);
                    cx.notify();
                })),
        );
        let Some(installed) = &self.installed else {
            return body.when(self.problem.is_none(), |body| {
                body.child(muted(t("Looking for agents…")))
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
                let checked = self.versions.get(id);
                let detail = checked.map(|checked| {
                    checked.map_or_else(
                        || SharedString::from(t("Checking…")),
                        |checked| checked.describe().into(),
                    )
                });
                let update = checked
                    .copied()
                    .flatten()
                    .filter(|checked| checked.may_be_behind())
                    .and(agent.update_command);
                row(
                    agent_glyph(id),
                    Label::new(agent.display_name),
                    detail,
                    h_flex()
                        .gap_1()
                        .when_some(update, |actions, command| {
                            actions.child(
                                Button::new(
                                    SharedString::from(format!("update-{id}")),
                                    t("Update…"),
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.type_in_terminal(command, window, cx)
                                    },
                                )),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(format!("open-{id}")), t("Open"))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.workspace
                                        .update(cx, |workspace, cx| {
                                            workspace.hide_modal(window, cx);
                                            crate::AgentView::open(workspace, id, None, window, cx);
                                        })
                                        .log_err();
                                })),
                        ),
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
                            Button::new(SharedString::from(format!("docs-{id}")), t("Docs"))
                                .on_click(move |_, _, cx| cx.open_url(docs)),
                        )
                        .child(
                            Button::new(SharedString::from(format!("install-{id}")), t("Install…"))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.type_in_terminal(command, window, cx)
                                })),
                        ),
                )
            })
            .collect();
        body.child(self.filter.clone())
            .when(here.is_empty() && missing.is_empty(), |body| {
                body.child(empty(
                    IconName::MagnifyingGlass,
                    t("No agent by that name"),
                    t("Change the filter to see the others"),
                    cx,
                ))
            })
            .when(!here.is_empty(), |body| {
                body.child(
                    section(tr!("Installed ({count})", count = here.len())).child(card(here, cx)),
                )
            })
            .when(!missing.is_empty(), |body| {
                body.child(
                    section(tr!("Not installed ({count})", count = missing.len()))
                        .child(card(missing, cx)),
                )
            })
    }
}
