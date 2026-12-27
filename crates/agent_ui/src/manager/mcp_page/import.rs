//! The part of the page that copies servers from the agents' own settings.

use agent_toolkit::mcp_import::{self, Found};
use i18n::{t, tr};
use workspace::Workspace;

use super::*;

impl McpPage {
    fn look_for_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = Workspace::for_window(window, cx).and_then(|workspace| {
            let project = workspace.read(cx).project().read(cx);
            // The files of any other are not on this computer.
            if !project.is_local() {
                return None;
            }
            let worktree = project.visible_worktrees(cx).next()?;
            Some(worktree.read(cx).abs_path().to_path_buf())
        });
        Self::work(
            cx,
            move || {
                let project = project.as_deref();
                Ok(mcp_import::discover(&mcp_import::sources(project), project))
            },
            |page, discovered, _| page.show_discovered(discovered),
        );
    }

    /// Nothing is ticked: what is copied is what the user ticks.
    pub(super) fn show_discovered(&mut self, discovered: Discovered) {
        self.picked.clear();
        self.discovered = Some(discovered);
    }

    pub(super) fn pick(&mut self, index: usize, on: bool, cx: &mut Context<Self>) {
        if on {
            self.picked.insert(index);
        } else {
            self.picked.remove(&index);
        }
        cx.notify();
    }

    pub(super) fn copy_picked(&mut self, cx: &mut Context<Self>) {
        let Some(discovered) = self.discovered.take() else {
            return;
        };
        let picked = std::mem::take(&mut self.picked);
        let servers = discovered
            .found
            .into_iter()
            .enumerate()
            .filter(|(index, _)| picked.contains(index))
            .map(|(_, found)| found.server)
            .collect();
        self.add_all(servers, mcp_import::add, cx);
    }

    fn render_found(
        &self,
        index: usize,
        found: &Found,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_known = mcp_import::is_in(&found.server, &self.servers);
        let source = format!("{} · {}", found.source.agent, found.source.file.display());
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .px_4()
            .py_2p5()
            .child(
                Checkbox::new(("found-server", index), self.picked.contains(&index).into())
                    .disabled(is_known)
                    .on_click(cx.listener(move |page, state: &ToggleState, _, cx| {
                        page.pick(index, state.selected(), cx)
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(Label::new(found.server.name.clone()))
                    // Never cut short: it is what an agent will run.
                    .children(
                        found
                            .shown()
                            .into_iter()
                            .map(|line| Label::new(line).size(LabelSize::Small).buffer_font(cx)),
                    )
                    .child(muted(source))
                    .children(found.notes.iter().map(|note| muted(format!("{note}."))))
                    .when(is_known, |found| {
                        found.child(muted(t("Already in the list.")))
                    }),
            )
    }

    pub(super) fn render_import(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = Button::new("look-for-servers", t("Look for Servers"))
            .on_click(cx.listener(|page, _, window, cx| page.look_for_servers(window, cx)));
        let part = section(t("From your agents' settings"));
        let Some(discovered) = &self.discovered else {
            return part.child(card(
                [form()
                    .child(muted(t(
                        "Finds the servers set up in Claude Code, Codex, GitHub Copilot, OpenCode \
                         and the open project. You choose which to copy. Those settings are only \
                         read.",
                    )))
                    .child(h_flex().child(look))],
                cx,
            ));
        };
        let problems = discovered
            .problems
            .iter()
            .map(|problem| {
                Label::new(format!("{problem}."))
                    .size(LabelSize::Small)
                    .color(Color::Warning)
            })
            .collect::<Vec<_>>();
        if discovered.found.is_empty() {
            return part
                .child(empty(
                    IconName::Server,
                    t("No servers found"),
                    t("Neither your agents' settings nor the open project has any."),
                    cx,
                ))
                .children(problems)
                .child(h_flex().child(look));
        }
        let (projects, own): (Vec<_>, Vec<_>) = discovered
            .found
            .iter()
            .enumerate()
            .partition(|(_, found)| found.source.is_projects);
        let mut part = part.child(muted(t(
            "Values that look like keys are shown as ••••, except in files that came with the \
             project.",
        )));
        if !own.is_empty() {
            let rows: Vec<_> = own
                .into_iter()
                .map(|(index, found)| self.render_found(index, found, cx))
                .collect();
            part = part.child(card(rows, cx));
        }
        if !projects.is_empty() {
            let rows: Vec<_> = projects
                .into_iter()
                .map(|(index, found)| self.render_found(index, found, cx))
                .collect();
            part = part
                .child(Label::new(t("From the open project")))
                .child(muted(t(
                    "Somebody else may have written these. Read what each one runs before you \
                     tick it.",
                )))
                .child(card(rows, cx));
        }
        let count = self.picked.len();
        part.children(problems).child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("copy-servers", tr!("Copy {count} to the List", count))
                        .style(ButtonStyle::Filled)
                        .disabled(count == 0)
                        .on_click(cx.listener(|page, _, _, cx| page.copy_picked(cx))),
                )
                .child(look),
        )
    }
}
