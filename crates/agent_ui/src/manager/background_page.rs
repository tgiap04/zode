use agent_host::Hosted;
use anyhow::Result;
use gpui::{Context, PromptLevel, Render, SharedString, Window};
use i18n::{t, tr, tr_message};
use project::hosted_terminals::{KeptNote, agent_host_directory};
use settings::Settings as _;
use terminal::terminal_settings::TerminalSettings;
use ui::{SwitchField, prelude::*};

use super::parts::{Fallible, card, empty, form, glyph, page, row, section, setting_switch};
use crate::agents_settings::AgentsSettings;

/// The agents and terminals that go on after Zode is quit. A tab that was never
/// reopened leaves its own running with nothing to show it, and this is where
/// it is found.
pub(super) struct BackgroundPage {
    running: Running,
    problem: Option<SharedString>,
}

#[derive(Default)]
struct Running {
    agents: Vec<Hosted>,
    /// `None` when the process that runs the agents is of an earlier Zode, and
    /// takes no terminals.
    terminals: Option<Vec<RunningTerminal>>,
}

impl Running {
    /// Blocking.
    fn look() -> Result<Self> {
        let directory = agent_host_directory();
        let terminals = agent_host::list_terminals(&directory)?;
        Ok(Self {
            agents: agent_host::list(&directory)?,
            terminals: terminals.map(|terminals| {
                terminals
                    .into_iter()
                    .map(RunningTerminal::look_at)
                    .collect()
            }),
        })
    }
}

#[derive(Clone)]
struct RunningTerminal {
    hosted: Hosted,
    runs: String,
}

impl RunningTerminal {
    /// Blocking.
    fn look_at(mut hosted: Hosted) -> Self {
        let in_front = hosted
            .foreground
            .or(Some(hosted.pid))
            .and_then(terminal::running_process);
        let runs = match in_front {
            Some(process) => {
                if !process.cwd.as_os_str().is_empty() {
                    hosted.working_directory = Some(process.cwd);
                }
                process.name
            }
            None => shell_name(&hosted.label),
        };
        Self { hosted, runs }
    }
}

fn shell_name(program: &str) -> String {
    let name = std::path::Path::new(program).file_name();
    name.map_or_else(
        || program.to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[derive(Clone, Copy)]
enum Kind {
    Agent,
    Terminal,
}

impl Fallible for BackgroundPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl BackgroundPage {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            running: Running {
                terminals: Some(Vec::new()),
                ..Running::default()
            },
            problem: None,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        Self::work(cx, Running::look, |this, running, _| this.running = running);
    }

    fn stop(
        &mut self,
        kind: Kind,
        hosted: &Hosted,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let about = match (kind, hosted.attached) {
            (_, true) => {
                t("It ends at once, whatever it is doing. Its tab shows that it has ended.")
            }
            (Kind::Agent, false) => t(
                "It ends at once, whatever it is doing. What it had said so far is in its session.",
            ),
            (Kind::Terminal, false) => {
                t("It ends at once, whatever it is doing. What it had printed is lost.")
            }
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!("Stop {name}?", name),
            Some(about),
            &[
                gpui::PromptButton::new(t("Stop")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        let id = hosted.id.clone();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |_, cx| {
                Self::work(
                    cx,
                    move || {
                        let ended = match kind {
                            Kind::Agent => crate::hosted::end_and_wait(&id)?,
                            Kind::Terminal => crate::hosted::end_terminal_and_wait(&id)?,
                        };
                        Ok((ended, Running::look()?))
                    },
                    move |this, (ended, running), cx| this.stopped(&name, ended, running, cx),
                );
            })
            .ok();
        })
        .detach();
    }

    fn stopped(&mut self, name: &str, ended: bool, running: Running, cx: &mut Context<Self>) {
        self.running = running;
        if !ended {
            self.fail(
                anyhow::anyhow!(tr_message!(
                    "{name} was told to stop and has not ended yet",
                    name
                )),
                cx,
            );
        }
    }

    fn open(&mut self, terminal: &Hosted, cx: &mut Context<Self>) {
        let opened = terminal_view::kept_terminals::open(
            terminal.id.clone(),
            KeptNote::from_stored(&terminal.note).project,
            terminal.attached,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let opened = opened.await;
            this.update(cx, |this, cx| {
                if let Err(error) = opened {
                    this.fail(error, cx);
                }
                this.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    fn agent_row(&self, agent: &Hosted, cx: &mut Context<Self>) -> AnyElement {
        let to_stop = agent.clone();
        row(
            glyph(IconName::ZedAssistant),
            Label::new(agent.label.clone()).truncate(),
            Some(whereabouts(agent)),
            Button::new(SharedString::from(format!("stop-{}", agent.id)), t("Stop")).on_click(
                cx.listener(move |this, _, window, cx| {
                    let name = to_stop.label.clone();
                    this.stop(Kind::Agent, &to_stop, name, window, cx)
                }),
            ),
        )
        .into_any_element()
    }

    fn terminal_row(&self, terminal: &RunningTerminal, cx: &mut Context<Self>) -> AnyElement {
        let hosted = &terminal.hosted;
        let (to_stop, to_open) = (terminal.clone(), hosted.clone());
        row(
            glyph(IconName::Terminal),
            Label::new(terminal.runs.clone()).truncate(),
            Some(whereabouts(hosted)),
            h_flex()
                .gap_1()
                .child(
                    Button::new(SharedString::from(format!("open-{}", hosted.id)), t("Open"))
                        .on_click(cx.listener(move |this, _, _, cx| this.open(&to_open, cx))),
                )
                .child(
                    Button::new(SharedString::from(format!("stop-{}", hosted.id)), t("Stop"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let name =
                                tr!("the terminal running {command}", command = to_stop.runs);
                            this.stop(Kind::Terminal, &to_stop.hosted, name, window, cx)
                        })),
                ),
        )
        .into_any_element()
    }
}

/// Its folder, whether a tab shows it, and its process.
fn whereabouts(hosted: &Hosted) -> SharedString {
    let folder = hosted
        .working_directory
        .as_ref()
        .map(|directory| directory.display().to_string())
        .unwrap_or_default();
    let process = hosted.pid;
    if hosted.attached {
        tr!("{folder} · in a tab · process {process}", folder, process)
    } else {
        tr!("{folder} · in no tab · process {process}", folder, process)
    }
    .into()
}

fn keeps_terminals_switch(cx: &App) -> SwitchField {
    SwitchField::new(
        "keep-terminals-running",
        Some(t("Keep terminals running after Zode is quit")),
        Some(
            t(
                "Experimental. Their tabs find them again. Closing a tab still ends its terminal. \
             Local projects; applies to terminals opened afterwards.",
            )
            .into(),
        ),
        TerminalSettings::get_global(cx).keep_running,
        move |state, _, cx| {
            let on = state.selected();
            settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
                content.terminal.get_or_insert_default().keep_running = Some(on);
            });
        },
    )
}

impl Render for BackgroundPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keeps = setting_switch(
            "keep-running",
            t("Keep agents running after Zode is quit"),
            t(
                "Their tabs find them again. Closing a tab still ends its agent. Local projects; \
             applies to agents started afterwards.",
            ),
            AgentsSettings::current(cx).keep_running,
            |agents, on| agents.keep_running = Some(on),
        );
        let agents: Vec<_> = self
            .running
            .agents
            .iter()
            .map(|agent| self.agent_row(agent, cx))
            .collect();
        let takes_terminals = self.running.terminals.is_some();
        let terminals: Vec<_> = self
            .running
            .terminals
            .iter()
            .flatten()
            .map(|terminal| self.terminal_row(terminal, cx))
            .collect();
        page(
            t("Background"),
            t("Agents and terminals run by a process of their own, which goes on when Zode is quit."),
            self.problem.as_ref(),
        )
        .action(
            Button::new("reload", t("Refresh"))
                .start_icon(Icon::new(IconName::RotateCw).size(IconSize::Small))
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
        )
        .child(card(
            [
                form().child(keeps),
                form().child(keeps_terminals_switch(cx)),
            ],
            cx,
        ))
        .child(
            section(tr!("Agents ({count})", count = agents.len())).child(if agents.is_empty() {
                empty(
                    IconName::ZedAssistant,
                    t("No agent is running in the background"),
                    t("Agents started with their switch above on are listed here"),
                    cx,
                )
            } else {
                card(agents, cx)
            }),
        )
        .child(section(tr!("Terminals ({count})", count = terminals.len())).child(
            if !terminals.is_empty() {
                card(terminals, cx)
            } else if takes_terminals {
                empty(
                    IconName::Terminal,
                    t("No terminal is running in the background"),
                    t("Terminals opened with their switch above on are listed here"),
                    cx,
                )
            } else {
                empty(
                    IconName::Terminal,
                    t("No terminal can be kept running yet"),
                    t("The agents above run in a process that an earlier Zode started. Once they \
                     have ended, terminals can be kept running too"),
                    cx,
                )
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn agent() -> Hosted {
        Hosted {
            id: "a".into(),
            label: "Claude Code".into(),
            working_directory: None,
            pid: 1,
            attached: false,
            ending: false,
            note: String::new(),
            foreground: None,
        }
    }

    fn agents(agents: Vec<Hosted>) -> Running {
        Running {
            agents,
            terminals: Some(Vec::new()),
        }
    }

    #[gpui::test]
    fn an_agent_is_stopped_only_once_that_is_confirmed(cx: &mut TestAppContext) {
        let page = cx.new(|_| BackgroundPage {
            running: agents(vec![agent()]),
            problem: None,
        });
        let cx = cx.add_empty_window();
        page.update_in(cx, |page, window, cx| {
            page.stop(Kind::Agent, &agent(), agent().label, window, cx)
        });
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        page.read_with(cx, |page, _| {
            assert_eq!(page.running.agents.len(), 1);
            assert_eq!(page.problem, None);
        });
    }

    #[gpui::test]
    fn one_that_goes_on_is_said_to(cx: &mut TestAppContext) {
        let page = cx.new(|_| BackgroundPage {
            running: agents(Vec::new()),
            problem: None,
        });
        page.update(cx, |page, cx| {
            page.stopped("Claude Code", false, agents(vec![agent()]), cx);
            assert!(
                page.problem
                    .as_ref()
                    .is_some_and(|problem| problem.contains("has not ended"))
            );
            assert_eq!(page.running.agents.len(), 1);
            page.problem = None;
            page.stopped("Claude Code", true, agents(Vec::new()), cx);
            assert_eq!(page.problem, None);
        });
    }

    #[test]
    fn a_terminal_says_what_runs_in_it_and_where() {
        let here = std::env::current_dir().expect("a folder");
        let terminal = |foreground, pid| {
            RunningTerminal::look_at(Hosted {
                label: "/bin/zsh".into(),
                pid,
                foreground,
                ..agent()
            })
        };
        let running = terminal(Some(std::process::id()), 1);
        assert_ne!(running.runs, "zsh");
        assert_eq!(running.hosted.working_directory, Some(here));

        // One that ended just now is still named by what it was started as.
        let gone = terminal(None, u32::MAX - 1);
        assert_eq!(gone.runs, "zsh");
        assert_eq!(gone.hosted.working_directory, None);
    }

    #[gpui::test]
    fn a_terminal_is_stopped_only_once_that_is_confirmed(cx: &mut TestAppContext) {
        let page = cx.new(|_| BackgroundPage {
            running: agents(Vec::new()),
            problem: None,
        });
        let cx = cx.add_empty_window();
        let name = "the terminal running vim".to_string();
        page.update_in(cx, |page, window, cx| {
            page.stop(Kind::Terminal, &agent(), name, window, cx)
        });
        let (message, detail) = cx.pending_prompt().expect("it asks first");
        assert_eq!(message, "Stop the terminal running vim?");
        assert!(detail.contains("What it had printed is lost"));
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        page.read_with(cx, |page, _| assert_eq!(page.problem, None));
    }
}
