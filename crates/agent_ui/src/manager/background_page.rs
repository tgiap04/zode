use agent_host::Hosted;
use gpui::{Context, PromptLevel, Render, SharedString, Window};
use project::hosted_terminals::agent_host_directory;
use ui::prelude::*;

use super::parts::{Fallible, card, empty, form, glyph, page, row, section, setting_switch};
use crate::agents_settings::AgentsSettings;

/// The agents that go on after Zode is quit. A tab that was never reopened
/// leaves its agent running with nothing to show it, and this is where it is
/// found.
pub(super) struct BackgroundPage {
    agents: Vec<Hosted>,
    problem: Option<SharedString>,
}

impl Fallible for BackgroundPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl BackgroundPage {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            agents: Vec::new(),
            problem: None,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        Self::work(
            cx,
            || agent_host::list(&agent_host_directory()),
            |this, agents, _| this.agents = agents,
        );
    }

    fn stop(&mut self, agent: Hosted, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Stop {}?", agent.label),
            Some(if agent.attached {
                "It ends at once, whatever it is doing. Its tab shows that it has ended."
            } else {
                "It ends at once, whatever it is doing. What it had said so far is in its session."
            }),
            &["Stop", "Cancel"],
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
                        let ended = crate::hosted::end_and_wait(&agent.id)?;
                        let agents = agent_host::list(&agent_host_directory())?;
                        Ok((agent.label, ended, agents))
                    },
                    |this, (label, ended, agents), cx| this.stopped(&label, ended, agents, cx),
                );
            })
            .ok();
        })
        .detach();
    }

    fn stopped(&mut self, label: &str, ended: bool, agents: Vec<Hosted>, cx: &mut Context<Self>) {
        self.agents = agents;
        if !ended {
            self.fail(
                anyhow::anyhow!("{label} was told to stop and has not ended yet"),
                cx,
            );
        }
    }
}

impl Render for BackgroundPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keeps = setting_switch(
            "keep-running",
            "Keep agents running after Zode is quit",
            "Their tabs find them again. Closing a tab still ends its agent. Local projects; \
             applies to agents started afterwards.",
            AgentsSettings::current(cx).keep_running,
            |agents, on| agents.keep_running = Some(on),
        );
        let agents: Vec<_> =
            self.agents
                .iter()
                .map(|agent| {
                    let to_stop = agent.clone();
                    let place = agent
                        .working_directory
                        .as_ref()
                        .map(|directory| directory.display().to_string())
                        .unwrap_or_default();
                    let shown = if agent.attached {
                        "in a tab"
                    } else {
                        "in no tab"
                    };
                    row(
                        glyph(IconName::Terminal),
                        Label::new(agent.label.clone()).truncate(),
                        Some(format!("{place} · {shown} · process {}", agent.pid).into()),
                        Button::new(SharedString::from(format!("stop-{}", agent.id)), "Stop")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.stop(to_stop.clone(), window, cx)
                            })),
                    )
                })
                .collect();
        page(
            "Background",
            "Agents run by a process of their own, which goes on when Zode is quit.",
            self.problem.as_ref(),
        )
        .action(
            Button::new("reload", "Refresh")
                .start_icon(Icon::new(IconName::RotateCw).size(IconSize::Small))
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
        )
        .child(card([form().child(keeps)], cx))
        .child(
            section(format!("Running ({})", agents.len())).child(if agents.is_empty() {
                empty(
                    IconName::Terminal,
                    "No agent is running in the background",
                    "Agents started with the switch above on are listed here",
                    cx,
                )
            } else {
                card(agents, cx)
            }),
        )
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
        }
    }

    #[gpui::test]
    fn an_agent_is_stopped_only_once_that_is_confirmed(cx: &mut TestAppContext) {
        let page = cx.new(|_| BackgroundPage {
            agents: vec![agent()],
            problem: None,
        });
        let cx = cx.add_empty_window();
        page.update_in(cx, |page, window, cx| page.stop(agent(), window, cx));
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        page.read_with(cx, |page, _| {
            assert_eq!(page.agents.len(), 1);
            assert_eq!(page.problem, None);
        });
    }

    #[gpui::test]
    fn one_that_goes_on_is_said_to(cx: &mut TestAppContext) {
        let page = cx.new(|_| BackgroundPage {
            agents: Vec::new(),
            problem: None,
        });
        page.update(cx, |page, cx| {
            page.stopped("Claude Code", false, vec![agent()], cx);
            assert!(
                page.problem
                    .as_ref()
                    .is_some_and(|problem| problem.contains("has not ended"))
            );
            assert_eq!(page.agents.len(), 1);
            page.problem = None;
            page.stopped("Claude Code", true, Vec::new(), cx);
            assert_eq!(page.problem, None);
        });
    }
}
