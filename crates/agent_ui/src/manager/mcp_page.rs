use agent_toolkit::mcp_servers::{self, McpServer};
use anyhow::Result;
use gpui::{Context, Entity, PromptLevel, Render, SharedString, Window};
use project::AgentId;
use ui::{Checkbox, Switch, prelude::*};
use ui_input::InputField;

use super::parts::{Fallible, card, empty, form, glyph, muted, page, remove_button, row, section};

pub(super) struct McpPage {
    servers: Vec<McpServer>,
    source: Entity<InputField>,
    problem: Option<SharedString>,
}

impl Fallible for McpPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

fn change(change: impl FnOnce(&mut Vec<McpServer>) -> Result<()>) -> Result<Vec<McpServer>> {
    agent_toolkit::store::update(&mcp_servers::file(), change)
}

fn show(page: &mut McpPage, servers: Vec<McpServer>, _: &mut Context<McpPage>) {
    page.servers = servers;
}

impl McpPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::work(
            cx,
            || agent_toolkit::store::load(&mcp_servers::file()),
            show,
        );
        Self {
            servers: Vec::new(),
            source: cx
                .new(|cx| InputField::new(window, cx, "A URL, a command, an mcpServers block…")),
            problem: None,
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.read(cx).text(cx);
        let added = match mcp_servers::parse(&source) {
            Ok(added) => added,
            Err(error) => return self.fail(error, cx),
        };
        self.source.update(cx, |field, cx| field.clear(window, cx));
        Self::work(
            cx,
            move || {
                change(|servers| {
                    mcp_servers::merge(servers, added);
                    Ok(())
                })
            },
            show,
        );
    }

    fn remove(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the MCP server {name}?"),
            Some("Its settings and any keys in them are deleted."),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |_, cx| {
                Self::work(
                    cx,
                    move || {
                        change(|servers| {
                            servers.retain(|server| server.name != name);
                            Ok(())
                        })
                    },
                    show,
                );
            })
            .ok();
        })
        .detach();
    }

    fn edit(
        &mut self,
        name: String,
        edit: impl FnOnce(&mut McpServer) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        Self::work(
            cx,
            move || {
                change(|servers| {
                    if let Some(server) = servers.iter_mut().find(|server| server.name == name) {
                        edit(server);
                    }
                    Ok(())
                })
            },
            show,
        );
    }

    fn render_server(
        &self,
        server: &McpServer,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = server.name.clone();
        let agents = project::known_agents()
            .filter(|agent| {
                crate::agent_browser_mcp::takes_session_mcp_server(&AgentId::new(agent.id))
            })
            .map(|agent| {
                let id = agent.id;
                let name = name.clone();
                Checkbox::new(
                    SharedString::from(format!("{name}-{id}")),
                    (!server.disabled_agents.contains(id)).into(),
                )
                .label(agent.display_name)
                .disabled(!server.enabled)
                .on_click(cx.listener(move |this, state: &ToggleState, _, cx| {
                    let on = state.selected();
                    this.edit(
                        name.clone(),
                        move |server| {
                            if on {
                                server.disabled_agents.remove(id);
                            } else {
                                server.disabled_agents.insert(id.to_string());
                            }
                        },
                        cx,
                    )
                }))
            })
            .collect::<Vec<_>>();
        let (to_switch, to_remove) = (name.clone(), name.clone());
        v_flex()
            .w_full()
            .child(row(
                glyph(IconName::Server),
                Label::new(name.clone()),
                Some(server.summary().into()),
                h_flex()
                    .gap_2()
                    .child(
                        Switch::new(
                            SharedString::from(format!("enabled-{name}")),
                            server.enabled.into(),
                        )
                        .on_click(cx.listener(
                            move |this, state: &ToggleState, _, cx| {
                                let on = state.selected();
                                this.edit(to_switch.clone(), move |server| server.enabled = on, cx)
                            },
                        )),
                    )
                    .child(remove_button(&name).on_click(cx.listener(
                        move |this, _, window, cx| this.remove(to_remove.clone(), window, cx),
                    ))),
            ))
            .child(
                h_flex()
                    .pl_11()
                    .pr_4()
                    .pb_3()
                    .gap_x_4()
                    .gap_y_1()
                    .flex_wrap()
                    .children(agents),
            )
    }
}

impl Render for McpPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let servers = self.servers.clone();
        page(
            "MCP Servers",
            "One list for every agent that takes MCP servers for a session. Servers in an \
             agent's own settings stay as they are. Changes apply to agents started afterwards.",
            self.problem.as_ref(),
        )
        .child(
            section("Add a server").child(card(
                [form()
                    .child(
                        h_flex()
                            .gap_2()
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                this.add(window, cx)
                            }))
                            .child(div().flex_1().min_w_0().child(self.source.clone()))
                            .child(
                                Button::new("add-server", "Add")
                                    .style(ButtonStyle::Filled)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.add(window, cx)),
                                    ),
                            ),
                    )
                    .child(muted(
                        "A server runs programs or sees what an agent sends it: add only ones \
                         you trust. Keys are kept as text in agent_mcp_servers.json in Zode's \
                         settings folder.",
                    ))],
                cx,
            )),
        )
        .child(
            section(format!("Servers ({})", servers.len())).child(if servers.is_empty() {
                empty(
                    IconName::Server,
                    "No servers yet",
                    "Paste one above, for example npx -y @modelcontextprotocol/server-everything",
                    cx,
                )
            } else {
                let rows: Vec<_> = servers
                    .iter()
                    .map(|server| self.render_server(server, cx))
                    .collect();
                card(rows, cx)
            }),
        )
    }
}
