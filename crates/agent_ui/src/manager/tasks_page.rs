use std::collections::BTreeMap;

use agent_toolkit::orchestration::{Decision, Outcome, TabId, WorkerTask};
use collections::HashMap;
use gpui::{Context, Entity, Render, SharedString, Window};
use i18n::{t, tr};
use ui::{Chip, prelude::*};
use ui_input::InputField;

use super::parts::{Fallible, card, empty, form, muted, page, row, section, setting_switch};
use crate::{agents_settings::AgentsSettings, orchestration};

/// The tasks agents gave each other, and what they ask the user.
pub(super) struct TasksPage {
    /// Answers being written, by decision.
    answers: HashMap<u64, Entity<InputField>>,
    problem: Option<SharedString>,
}

impl Fallible for TasksPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl TasksPage {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        cx.observe_global::<orchestration::Orchestration>(|_, cx| cx.notify())
            .detach();
        // What an agent is doing changes without the tasks changing.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        Self {
            answers: HashMap::default(),
            problem: None,
        }
    }

    fn answer(&mut self, decision: u64, answer: &str, cx: &mut Context<Self>) {
        self.problem = None;
        if let Err(error) = orchestration::answer(decision, answer, cx) {
            return self.fail(error, cx);
        }
        self.answers.remove(&decision);
        cx.notify();
    }

    fn render_decision(
        &mut self,
        decision: &Decision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = decision.id;
        let field = self
            .answers
            .entry(id)
            .or_insert_with(|| cx.new(|cx| InputField::new(window, cx, t("Another answer"))))
            .clone();
        let written = field.clone();
        form()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(muted(tr!(
                        "{agent} asks",
                        agent = name_of(decision.asker, cx)
                    )))
                    .child(Label::new(decision.question.clone())),
            )
            .when(!decision.options.is_empty(), |form| {
                form.child(h_flex().gap_2().flex_wrap().children(
                    decision.options.iter().enumerate().map(|(index, option)| {
                        let answer = option.clone();
                        Button::new(
                            SharedString::from(format!("answer-{id}-{index}")),
                            option.clone(),
                        )
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _, _, cx| this.answer(id, &answer, cx)))
                    }),
                ))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(field))
                    .child(
                        Button::new(SharedString::from(format!("send-{id}")), t("Send")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                let answer = written.read(cx).text(cx);
                                this.answer(id, &answer, cx)
                            }),
                        ),
                    ),
            )
    }

    fn render_task(&self, task: &WorkerTask, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = task.id;
        let (icon, color, state) = match &task.outcome {
            Outcome::Waiting => (IconName::Clock, Color::Muted, t("Waiting")),
            Outcome::Running => (IconName::TodoProgress, Color::Accent, t("Running")),
            Outcome::Succeeded { .. } => (IconName::CircleCheck, Color::Success, t("Done")),
            Outcome::Failed { .. } => (IconName::Warning, Color::Error, t("Failed")),
            Outcome::Ended => (
                IconName::Warning,
                Color::Warning,
                t("Ended without a report"),
            ),
            Outcome::Stopped => (IconName::Close, Color::Muted, t("Stopped")),
            Outcome::Skipped { .. } => (IconName::Close, Color::Warning, t("Skipped")),
        };
        let tab = task
            .worker
            .and_then(|worker| orchestration::tab(worker, cx));
        row(
            Icon::new(icon).size(IconSize::Small).color(color),
            h_flex()
                .gap_2()
                .child(Label::new(format!("{id}. {}", task.title)).truncate())
                .child(Chip::new(state).label_color(color))
                .when_some(orchestration::model_of(id, cx), |title, model| {
                    title.child(Chip::new(model))
                })
                .when_some(task.worktree.as_ref(), |title, worktree| {
                    title.child(Chip::new(worktree.branch.clone()).icon(IconName::GitBranch))
                }),
            Some(detail(task, cx).into()),
            h_flex()
                .gap_1()
                .when(task.outcome == Outcome::Waiting, |actions| {
                    actions.child(
                        Button::new(SharedString::from(format!("drop-{id}")), t("Drop"))
                            .on_click(move |_, _, cx| orchestration::cancel_waiting(id, cx)),
                    )
                })
                .when_some(tab, |actions, tab| {
                    actions.child(
                        Button::new(SharedString::from(format!("show-{id}")), t("Show Tab"))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(Box::new(menu::Cancel), cx);
                                crate::go_to_tab(&tab, window, cx);
                            }),
                    )
                }),
        )
    }
}

fn name_of(tab: TabId, cx: &App) -> SharedString {
    orchestration::tab(tab, cx).map_or_else(
        || t("An agent whose tab is closed").into(),
        |view| view.read(cx).tab_label(),
    )
}

/// The first line of a report, or where the task stands.
fn detail(task: &WorkerTask, cx: &App) -> String {
    let agent =
        project::builtin_agent(&task.agent).map_or(task.agent.as_str(), |agent| agent.display_name);
    let what = match &task.outcome {
        Outcome::Waiting => {
            let mut waits: Vec<String> = task
                .after
                .iter()
                .map(|id| tr!("task {number}", number = id))
                .collect();
            if task.only_if.is_some() {
                waits.push(t("your answer").to_string());
            }
            if waits.is_empty() {
                t("waits for room").to_string()
            } else {
                tr!("waits for {tasks}", tasks = waits.join(", "))
            }
        }
        Outcome::Running => match orchestration::activity(task, cx) {
            // Said to the agent waiting for it, with what that one can do.
            activity if activity.contains("read_screen") => {
                t("at its prompt, has not reported yet").to_string()
            }
            activity => activity,
        },
        Outcome::Succeeded { report } | Outcome::Failed { report } => report
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .to_string(),
        Outcome::Skipped { reason } => reason.clone(),
        Outcome::Ended | Outcome::Stopped => String::new(),
    };
    let mut detail = agent.to_string();
    if let Some(next) = orchestration::retried_as(task.id, cx) {
        detail.push_str(&tr!(" · tried again as {number}", number = next));
    }
    if !what.is_empty() {
        detail.push_str(" · ");
        detail.push_str(&what);
    }
    detail
}

impl Render for TasksPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = AgentsSettings::current(cx);
        let decisions = orchestration::open_decisions(cx);
        self.answers
            .retain(|id, _| decisions.iter().any(|decision| decision.id == *id));
        let asked: Vec<_> = decisions
            .iter()
            .map(|decision| self.render_decision(decision, window, cx))
            .collect();
        let mut groups: BTreeMap<u64, (TabId, Vec<WorkerTask>)> = BTreeMap::new();
        let mut first_task_of: HashMap<TabId, u64> = HashMap::default();
        for task in orchestration::tasks(cx) {
            let first = *first_task_of.entry(task.coordinator).or_insert(task.id);
            groups
                .entry(first)
                .or_insert_with(|| (task.coordinator, Vec::new()))
                .1
                .push(task);
        }
        let nothing = groups.is_empty() && asked.is_empty();
        let mut body = page(
            t("Team Work"),
            t(
                "Agents that start other agents: who does what, what waits for what, and what they \
             need you to decide.",
            ),
            self.problem.as_ref(),
        )
        .when(!asked.is_empty(), |page| {
            page.child(
                section(tr!("For you to decide ({count})", count = asked.len()))
                    .child(card(asked, cx)),
            )
        });
        for (coordinator, tasks) in groups.into_values() {
            let rows: Vec<_> = tasks
                .iter()
                .map(|task| self.render_task(task, cx))
                .collect();
            body = body.child(
                section(tr!(
                    "Given out by {agent}",
                    agent = name_of(coordinator, cx)
                ))
                .child(card(rows, cx)),
            );
        }
        body.when(nothing, |page| {
            page.child(empty(
                IconName::ListTree,
                t("No tasks yet"),
                t(
                    "With the first switch below on, tell an agent in a new tab, for example: have \
                 Codex review my last commit, then have another agent fix what it found",
                ),
                cx,
            ))
        })
        .child(section(t("Settings")).child(card(
            [
                form().child(setting_switch(
                    "orchestration",
                    t("Agents can start agents"),
                    t(
                        "Each one spends tokens of its own and asks for permission as usual. \
                         Applies to agents started afterwards.",
                    ),
                    settings.orchestration,
                    |agents, on| agents.orchestration = Some(on),
                )),
                form().child(setting_switch(
                    "own-worktree",
                    t("A worktree for each started agent"),
                    t(
                        "A new branch in a folder of its own, so that agents do not edit the \
                         same files. The agent starting it can say otherwise.",
                    ),
                    settings.own_worktree,
                    |agents, on| agents.own_worktree = Some(on),
                )),
            ],
            cx,
        )))
    }
}
