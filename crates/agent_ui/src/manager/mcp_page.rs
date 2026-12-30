mod health;
mod import;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use agent_toolkit::{
    mcp_catalog::{CATALOG, CatalogEntry},
    mcp_import::Discovered,
    mcp_servers::{self, McpServer},
};
use anyhow::Result;
use collections::{BTreeSet, HashMap};
use context_server::{
    oauth::OAuthDiscovery,
    shared_sign_in::{SharedSignIns, is_same_sign_in},
};
use gpui::{Context, Entity, PromptLevel, Render, SharedString, Task, Window};
use i18n::{t, tr, tr_plural};
use project::AgentId;
use ui::{Checkbox, Switch, Tooltip, prelude::*};
use ui_input::InputField;
use url::Url;

use super::parts::{Fallible, card, empty, form, glyph, muted, page, remove_button, row, section};
use health::{Outcome, Reach};

/// Where what the page changes is kept.
struct Files {
    list: PathBuf,
    sign_in_locks: PathBuf,
}

/// What is going on with a server, or came of it last.
enum Activity {
    Checking(#[expect(dead_code, reason = "dropping it stops the check")] Task<()>),
    SigningIn(#[expect(dead_code, reason = "dropping it gives the sign-in up")] Task<()>),
    Checked(Outcome),
}

pub(super) struct McpPage {
    files: Files,
    servers: Vec<McpServer>,
    source: Entity<InputField>,
    activities: HashMap<String, Activity>,
    /// What the agents' own settings hold, once looked for.
    discovered: Option<Discovered>,
    /// Which of it to copy.
    picked: BTreeSet<usize>,
    problem: Option<SharedString>,
}

impl Fallible for McpPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

fn address(server: &McpServer) -> Option<Url> {
    Url::parse(server.sign_in_address()?).ok()
}

/// The addresses signed in to in `before` that nothing in `after` is.
fn no_longer_signed_in(before: &[McpServer], after: &[McpServer]) -> Vec<Url> {
    let signed_in = |servers: &[McpServer]| -> Vec<Url> {
        servers
            .iter()
            .filter(|server| server.signed_in)
            .filter_map(address)
            .collect()
    };
    let kept = signed_in(after);
    let mut gone = signed_in(before);
    gone.retain(|address| !kept.iter().any(|kept| is_same_sign_in(kept, address)));
    gone
}

impl McpPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let files = Files {
            list: mcp_servers::file(),
            sign_in_locks: mcp_servers::sign_in_locks(),
        };
        Self::over(files, window, cx)
    }

    fn over(files: Files, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = files.list.clone();
        Self::work(
            cx,
            move || agent_toolkit::store::load(&list),
            |page, servers, _| page.servers = servers,
        );
        Self {
            files,
            servers: Vec::new(),
            source: cx
                .new(|cx| InputField::new(window, cx, t("A URL, a command, an mcpServers block…"))),
            activities: HashMap::default(),
            discovered: None,
            picked: BTreeSet::new(),
            problem: None,
        }
    }

    fn reach(&self, cx: &App) -> Reach {
        let http_client = cx.http_client();
        Reach {
            sign_ins: SharedSignIns::new(
                zode_credentials_provider::global(cx),
                http_client.clone(),
                self.files.sign_in_locks.clone(),
            ),
            http_client,
        }
    }

    /// Changes the list, forgets the sign-ins nothing in it uses any more, and
    /// then does `then` with what `change` gave.
    fn change<T: Default + Send + 'static>(
        &mut self,
        change: impl FnOnce(&mut Vec<McpServer>) -> T + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let list = self.files.list.clone();
        Self::work(
            cx,
            move || {
                let mut unused = Vec::new();
                let mut given = T::default();
                let servers =
                    agent_toolkit::store::update(&list, |servers: &mut Vec<McpServer>| {
                        let before = servers.clone();
                        given = change(servers);
                        unused = no_longer_signed_in(&before, servers);
                        Ok(())
                    })?;
                Ok((servers, unused, given))
            },
            |page, (servers, unused, given), cx| {
                page.servers = servers;
                for address in unused {
                    page.forget(address, |_, _| {}, cx);
                }
                then(page, given, cx);
            },
        );
    }

    /// Deletes the tokens for `address`, and then does `then`.
    fn forget(
        &mut self,
        address: Url,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let sign_ins = self.reach(cx).sign_ins;
        cx.spawn(async move |page, cx| {
            let done = sign_ins.sign_out(&address, cx).await;
            page.update(cx, |page, cx| match done {
                Ok(()) => then(page, cx),
                Err(error) => page.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.read(cx).text(cx);
        let added = match mcp_servers::parse(&source) {
            Ok(added) => added,
            Err(error) => return self.fail(error, cx),
        };
        self.source.update(cx, |field, cx| field.clear(window, cx));
        self.add_all(added, mcp_servers::merge, cx);
    }

    /// Adds `added` the way `add` does. The remote ones are checked right away,
    /// which shows whether to sign in; a program is run only when asked to.
    fn add_all(
        &mut self,
        added: Vec<McpServer>,
        add: fn(&mut Vec<McpServer>, Vec<McpServer>),
        cx: &mut Context<Self>,
    ) {
        let addresses: Vec<Url> = added.iter().filter_map(address).collect();
        self.change(
            move |servers| {
                let before = servers.clone();
                add(servers, added);
                // The names written, which need not be those `added` came with.
                servers
                    .iter()
                    .filter(|server| !before.contains(server))
                    .map(|server| server.name.clone())
                    .collect::<Vec<_>>()
            },
            move |page, written, cx| {
                // What went on under these names was about what was there before.
                for name in written {
                    page.activities.remove(&name);
                }
                let names: Vec<String> = page
                    .servers
                    .iter()
                    .filter(|server| address(server).is_some_and(|url| addresses.contains(&url)))
                    // A check would take the place of a sign-in, and give it up.
                    .filter(|server| {
                        !matches!(
                            page.activities.get(&server.name),
                            Some(Activity::SigningIn(_))
                        )
                    })
                    .map(|server| server.name.clone())
                    .collect();
                for name in names {
                    page.check(name, cx);
                }
            },
            cx,
        );
    }

    fn remove(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!("Remove the MCP server {name}?", name),
            Some(t(
                "Its settings and any keys in them are deleted, and you are signed out of it.",
            )),
            &[
                gpui::PromptButton::new(t("Remove")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |page, cx| {
                page.activities.remove(&name);
                page.change(
                    move |servers| servers.retain(|server| server.name != name),
                    |_, (), _| {},
                    cx,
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
        self.change(
            move |servers| {
                if let Some(server) = servers.iter_mut().find(|server| server.name == name) {
                    edit(server);
                }
            },
            |_, (), _| {},
            cx,
        );
    }

    fn server(&self, name: &str) -> Option<&McpServer> {
        self.servers.iter().find(|server| server.name == name)
    }

    fn check(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(server) = self.server(&name).cloned() else {
            return;
        };
        let reach = self.reach(cx);
        let checking = cx.spawn({
            let name = name.clone();
            async move |page, cx| {
                let outcome = health::check(&server, &reach, cx).await;
                page.update(cx, |page, cx| {
                    page.activities.insert(name, Activity::Checked(outcome));
                    cx.notify();
                })
                .ok();
            }
        });
        self.activities.insert(name, Activity::Checking(checking));
        cx.notify();
    }

    fn sign_in(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(address) = self.server(&name).and_then(address) else {
            return;
        };
        let Some(Activity::Checked(Outcome::SignInNeeded(discovery))) =
            self.activities.remove(&name)
        else {
            return;
        };
        let sign_ins = self.reach(cx).sign_ins;
        let signing_in = cx.spawn({
            let name = name.clone();
            async move |page, cx| {
                let done = sign_ins
                    .sign_in(
                        &address,
                        &discovery,
                        |url| cx.update(|cx| cx.open_url(url.as_str())),
                        cx,
                    )
                    .await;
                page.update(cx, |page, cx| {
                    page.signed_in(name, address, discovery, done, cx)
                })
                .ok();
            }
        });
        self.activities
            .insert(name, Activity::SigningIn(signing_in));
        cx.notify();
    }

    fn signed_in(
        &mut self,
        name: String,
        address: Url,
        discovery: Box<OAuthDiscovery>,
        done: Result<()>,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = done {
            // To be tried again.
            self.activities
                .insert(name, Activity::Checked(Outcome::SignInNeeded(discovery)));
            return self.fail(error, cx);
        }
        self.activities.remove(&name);
        self.change(
            {
                let name = name.clone();
                move |servers| {
                    for server in servers {
                        // The list may have changed while the browser was open.
                        if server.name == name && self::address(server).as_ref() == Some(&address) {
                            server.signed_in = true;
                        }
                    }
                }
            },
            move |page, (), cx| page.check(name, cx),
            cx,
        );
    }

    fn sign_out(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(address) = self.server(&name).and_then(address) else {
            return;
        };
        // The tokens first: while they are there the button has to be too.
        self.forget(
            address.clone(),
            move |page, cx| {
                page.activities.remove(&name);
                page.change(
                    move |servers| {
                        for server in servers {
                            if self::address(server)
                                .is_some_and(|other| is_same_sign_in(&other, &address))
                            {
                                server.signed_in = false;
                            }
                        }
                    },
                    |_, (), _| {},
                    cx,
                );
            },
            cx,
        );
    }

    fn render_agents(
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
        h_flex()
            .pl_11()
            .pr_4()
            .pb_3()
            .gap_x_4()
            .gap_y_1()
            .flex_wrap()
            .children(agents)
    }

    /// What the last check found, in a line under the server.
    fn render_activity(&self, server: &McpServer) -> Option<impl IntoElement + use<>> {
        let (text, color): (SharedString, _) = match self.activities.get(&server.name) {
            Some(Activity::Checking(_)) => (t("Checking…").into(), Color::Muted),
            Some(Activity::SigningIn(_)) => {
                (t("Finish signing in in your browser.").into(), Color::Muted)
            }
            Some(Activity::Checked(Outcome::Works { tools })) => (
                tr_plural!(
                    *tools,
                    "Works. It has {count} tool.",
                    "Works. It has {count} tools."
                )
                .into(),
                Color::Success,
            ),
            Some(Activity::Checked(Outcome::SignInNeeded(_))) => (
                t("Sign in to use it. Every agent Zode starts can then use it too.").into(),
                Color::Warning,
            ),
            Some(Activity::Checked(Outcome::Failed(problem))) => {
                (problem.clone().into(), Color::Error)
            }
            None if server.signed_in => (t("Signed in.").into(), Color::Muted),
            None => return None,
        };
        Some(
            div()
                .pl_11()
                .pr_4()
                .pb_2()
                .child(Label::new(text).size(LabelSize::Small).color(color)),
        )
    }

    fn render_server(
        &self,
        server: &McpServer,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = server.name.clone();
        let button = |action: &str, label: &'static str| {
            Button::new(SharedString::from(format!("{action}-{name}")), label)
                .label_size(LabelSize::Small)
        };
        let activity = self.activities.get(&server.name);
        let is_busy = matches!(
            activity,
            Some(Activity::Checking(_) | Activity::SigningIn(_))
        );
        let needs_sign_in = matches!(activity, Some(Activity::Checked(Outcome::SignInNeeded(_))));
        let actions = h_flex()
            .gap_2()
            .when(needs_sign_in, |actions| {
                let name = name.clone();
                actions.child(
                    button("sign-in", t("Sign In"))
                        .style(ButtonStyle::Filled)
                        .on_click(
                            cx.listener(move |page, _, _, cx| page.sign_in(name.clone(), cx)),
                        ),
                )
            })
            .when(
                matches!(activity, Some(Activity::SigningIn(_))),
                |actions| {
                    let name = name.clone();
                    actions.child(button("give-up", t("Cancel")).on_click(cx.listener(
                        move |page, _, _, cx| {
                            page.activities.remove(&name);
                            page.check(name.clone(), cx);
                        },
                    )))
                },
            )
            .when(server.signed_in && !needs_sign_in && !is_busy, |actions| {
                let name = name.clone();
                actions.child(
                    button("sign-out", t("Sign Out")).on_click(
                        cx.listener(move |page, _, _, cx| page.sign_out(name.clone(), cx)),
                    ),
                )
            })
            .child({
                let name = name.clone();
                button("check", t("Check"))
                    .disabled(is_busy)
                    .tooltip(Tooltip::text(t(
                        "Start or reach it now, count its tools and let go of it",
                    )))
                    .on_click(cx.listener(move |page, _, _, cx| page.check(name.clone(), cx)))
            })
            .child({
                let name = name.clone();
                Switch::new(
                    SharedString::from(format!("enabled-{name}")),
                    server.enabled.into(),
                )
                .on_click(cx.listener(move |page, state: &ToggleState, _, cx| {
                    let on = state.selected();
                    page.edit(name.clone(), move |server| server.enabled = on, cx)
                }))
            })
            .child({
                let name = name.clone();
                remove_button(&name).on_click(
                    cx.listener(move |page, _, window, cx| page.remove(name.clone(), window, cx)),
                )
            });
        v_flex()
            .w_full()
            .child(row(
                glyph(IconName::Server),
                Label::new(name.clone()),
                Some(server.summary().into()),
                actions,
            ))
            .children(self.render_activity(server))
            .child(self.render_agents(server, cx))
    }

    fn render_catalog_entry(
        &self,
        entry: &'static CatalogEntry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_added = entry.is_in(&self.servers);
        row(
            glyph(IconName::Server),
            Label::new(entry.title),
            Some(format!("{} · {}", entry.about, entry.url).into()),
            Button::new(
                SharedString::from(format!("catalog-{}", entry.name)),
                if is_added { t("Added") } else { t("Add") },
            )
            .label_size(LabelSize::Small)
            .disabled(is_added)
            .on_click(cx.listener(move |page, _, _, cx| {
                page.add_all(vec![entry.server()], agent_toolkit::mcp_import::add, cx)
            })),
        )
    }
}

impl Render for McpPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let servers = self.servers.clone();
        page(
            t("MCP Servers"),
            t("One list for every agent that takes MCP servers for a session. Servers in an \
             agent's own settings stay as they are. Changes apply to agents started afterwards."),
            self.problem.as_ref(),
        )
        .child(
            section(t("Add a server")).child(card(
                [form()
                    .child(
                        h_flex()
                            .gap_2()
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                this.add(window, cx)
                            }))
                            .child(div().flex_1().min_w_0().child(self.source.clone()))
                            .child(
                                Button::new("add-server", t("Add"))
                                    .style(ButtonStyle::Filled)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.add(window, cx)),
                                    ),
                            ),
                    )
                    .child(muted(
                        t("A server runs programs or sees what an agent sends it: add only ones \
                         you trust. Keys are kept as text in agent_mcp_servers.json in Zode's \
                         settings folder. A sign-in is kept in the system's credential store, is \
                         used by every agent Zode starts on this computer, and does not reach \
                         into WSL or SSH projects."),
                    ))],
                cx,
            )),
        )
        .child(
            section(tr!("Servers ({count})", count = servers.len())).child(if servers.is_empty() {
                empty(
                    IconName::Server,
                    t("No servers yet"),
                    t("Paste one above, for example npx -y @modelcontextprotocol/server-everything"),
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
        .child(self.render_import(cx))
        .child(section(t("Well-known servers")).child({
            let rows: Vec<_> = CATALOG
                .iter()
                .map(|entry| self.render_catalog_entry(entry, cx))
                .collect();
            card(rows, cx)
        }))
    }
}
