//! The runs kept of each automation, and what can be done with one.

use agent_sessions::{AgentKind, Fork};
use agent_toolkit::automations::{Automation, Cause, EndedHow, Run, RunStatus, Trigger};
use anyhow::{Context as _, Result};
use gpui::{AsyncApp, Context, Entity, SharedString, Window, WindowHandle};
use i18n::{mark, t, tr};
use ui::{Chip, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

use super::{AutomationsPage, moment};
use crate::{
    ResumeRefusal,
    automations::{AutomationRunner, open_project},
    manager::parts::{Fallible as _, muted},
};

/// How many runs are shown, and how many more each "Show More" adds.
const AT_A_TIME: usize = 20;

pub(super) fn outcome(run: &Run) -> String {
    match &run.status {
        RunStatus::Missed => t("Missed while Zode was closed").to_string(),
        RunStatus::SkippedByPrecheck => t("Skipped by its check").to_string(),
        RunStatus::Failed { reason } => tr!("Failed: {reason}", reason),
        RunStatus::Started => match run.ended.as_ref().map(|ended| &ended.how) {
            Some(EndedHow::Finished) => t("Finished").to_string(),
            Some(EndedHow::Failed { reason }) => tr!("Failed: {reason}", reason),
            Some(EndedHow::Closed) => t("Closed before it finished").to_string(),
            Some(EndedHow::WithZode) => t("Ended with Zode").to_string(),
            Some(EndedHow::Unknown) => t("Ended").to_string(),
            None if run.zode.is_some() => t("Running").to_string(),
            // Kept by a version that noted no end.
            None => t("Started").to_string(),
        },
    }
}

fn cause_words(cause: &Cause, trigger: &Trigger) -> String {
    let item = cause.item.as_ref().map(|item| {
        let number = item.number;
        if item.pull_request {
            tr!("pull request #{number}", number)
        } else {
            tr!("issue #{number}", number)
        }
    });
    match (cause.by_hand, item) {
        (true, Some(item)) => tr!("by hand, {item}", item),
        (true, None) => t("by hand").to_string(),
        (false, Some(item)) => item,
        (false, None) if matches!(trigger, Trigger::Schedule { .. }) => t("schedule").to_string(),
        (false, None) => t("GitHub check").to_string(),
    }
}

fn took(run: &Run) -> Option<String> {
    let seconds = (run.ended.as_ref()?.at? - run.at).num_seconds().max(0);
    Some(match seconds {
        0..60 => tr!("took {seconds} s", seconds),
        60..3600 => tr!("took {minutes} min", minutes = seconds / 60),
        _ => tr!(
            "took {hours} h {minutes} min",
            hours = seconds / 3600,
            minutes = seconds % 3600 / 60
        ),
    })
}

fn details(run: &Run, trigger: &Trigger) -> String {
    [
        Some(moment(run.at)),
        run.cause.as_ref().map(|cause| cause_words(cause, trigger)),
        took(run),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// A run as its row shows it.
struct Shown {
    run: Run,
    can_open: bool,
    can_run_again: bool,
}

impl AutomationsPage {
    /// The line under an automation: how its last run went, and the runs
    /// before it when asked for.
    pub(super) fn render_history(
        &self,
        automation: &Automation,
        runner: &Entity<AutomationRunner>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = automation.id.clone();
        let shown = self.history.get(&id).copied();
        let runner = runner.read(cx);
        let kept = runner
            .saved()
            .runs
            .iter()
            .filter(|run| run.automation == id)
            .count();
        let last = if runner.is_starting(&id) {
            t("starting…").to_string()
        } else {
            match runner.saved().last_run(&id) {
                None => t("never ran").to_string(),
                Some(run) => {
                    format!("{} · {}", outcome(run).replace('\n', " "), moment(run.at))
                }
            }
        };
        let runs: Vec<Shown> = runner
            .saved()
            .runs
            .iter()
            .rev()
            .filter(|run| run.automation == id)
            .take(shown.unwrap_or(0))
            .map(|run| Shown {
                can_open: runner.tab(run, cx).is_some()
                    || run.session.is_some()
                        && AgentKind::from_builtin_agent_id(&automation.agent).is_some(),
                can_run_again: automation.again(run).is_some(),
                run: run.clone(),
            })
            .collect();
        let starting = runner.is_starting(&id);
        let toggled = id.clone();
        let more = id.clone();
        v_flex()
            .w_full()
            .pl_11()
            .pr_4()
            .pb_2p5()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(muted(last).truncate()))
                    .when(kept > 0, |line| {
                        line.child(
                            Button::new(
                                SharedString::from(format!("history-{id}")),
                                if shown.is_some() {
                                    t("Hide History")
                                } else {
                                    t("History")
                                },
                            )
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.history.remove(&toggled).is_none() {
                                        this.history.insert(toggled.clone(), AT_A_TIME);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .children(
                runs.into_iter()
                    .enumerate()
                    .map(|(index, shown)| self.render_run(automation, index, shown, starting, cx)),
            )
            .when(shown.is_some_and(|shown| kept > shown), |history| {
                history.child(
                    h_flex().child(
                        Button::new(SharedString::from(format!("more-{id}")), t("Show More"))
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(shown) = this.history.get_mut(&more) {
                                    *shown += AT_A_TIME;
                                }
                                cx.notify();
                            })),
                    ),
                )
            })
    }

    fn render_run(
        &self,
        automation: &Automation,
        index: usize,
        shown: Shown,
        starting: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = format!("{}-{index}", automation.id);
        let words = outcome(&shown.run);
        let branch = shown
            .run
            .worktree
            .as_ref()
            .map(|worktree| (worktree.branch.clone(), worktree.path.clone()));
        let to_open = (automation.clone(), shown.run.clone());
        let to_run = shown.run.clone();
        h_flex()
            .w_full()
            .gap_2()
            .child(
                v_flex()
                    .id(SharedString::from(format!("run-words-{key}")))
                    .flex_1()
                    .min_w_0()
                    .child(
                        Label::new(words.replace('\n', " "))
                            .size(LabelSize::Small)
                            .truncate(),
                    )
                    .child(muted(details(&shown.run, &automation.trigger)).truncate())
                    .tooltip(Tooltip::text(words)),
            )
            .when_some(branch, |line, (branch, path)| {
                line.child(
                    div()
                        .id(SharedString::from(format!("run-branch-{key}")))
                        .child(Chip::new(branch).icon(IconName::GitBranch))
                        .tooltip(Tooltip::text(path.display().to_string())),
                )
            })
            .when(shown.can_open, |line| {
                line.child(
                    Button::new(SharedString::from(format!("open-{key}")), t("Open"))
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (automation, run) = to_open.clone();
                            this.open_run(automation, run, window, cx)
                        })),
                )
            })
            .when(shown.can_run_again, |line| {
                line.child(
                    Button::new(SharedString::from(format!("again-{key}")), t("Run Again"))
                        .label_size(LabelSize::Small)
                        .disabled(starting)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.with_runner(
                                |runner, cx| {
                                    runner.run_again(&to_run, cx);
                                    Ok(())
                                },
                                cx,
                            )
                        })),
                )
            })
    }

    /// Shows the tab of `run`'s agent, or opens its session once more.
    fn open_run(
        &mut self,
        automation: Automation,
        run: Run,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.problem = None;
        let tab = self
            .runner
            .as_ref()
            .and_then(|runner| runner.read(cx).tab(&run, cx));
        if let Some(tab) = tab {
            window.dispatch_action(Box::new(menu::Cancel), cx);
            crate::go_to_tab(&tab, window, cx);
            return;
        }
        let Some(agent) = AgentKind::from_builtin_agent_id(&automation.agent) else {
            return;
        };
        let Some(session) = run.session else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let found = find_session(&automation, agent, &session, cx).await;
            this.update_in(cx, |this, window, cx| match found {
                Ok((shown_in, workspace, summary)) => {
                    window.dispatch_action(Box::new(menu::Cancel), cx);
                    // It may be the window this is running in.
                    cx.defer(move |cx| {
                        shown_in
                            .update(cx, |multi, window, cx| {
                                let Some(workspace) = workspace.upgrade() else {
                                    return;
                                };
                                multi.activate(workspace.clone(), None, window, cx);
                                window.activate_window();
                                crate::resume_session(
                                    &workspace,
                                    &summary,
                                    Fork::Continue,
                                    window,
                                    cx,
                                );
                            })
                            .log_err();
                    });
                }
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }
}

/// The session a run had, and the window of its project to open it in.
async fn find_session(
    automation: &Automation,
    agent: AgentKind,
    session: &str,
    cx: &mut AsyncApp,
) -> Result<(
    WindowHandle<MultiWorkspace>,
    gpui::WeakEntity<Workspace>,
    agent_sessions::SessionSummary,
)> {
    let (window, workspace) = open_project(&automation.project, cx).await?;
    let host = workspace
        .read_with(cx, |workspace, cx| {
            workspace.project().read(cx).agent_session_host(cx)
        })?
        .context(mark("The sessions of this project cannot be reached"))?;
    let summary = cx
        .update(|cx| host.find(agent, session, cx))
        .await?
        .context(mark("Its session is gone"))?;
    let refusal = cx
        .update(|cx| crate::session_history::resume_refusal_on(&host, &summary, Fork::Continue, cx))
        .await?;
    match refusal {
        None => Ok((window, workspace, summary)),
        Some(ResumeRefusal::CwdGone) => {
            anyhow::bail!(mark("The folder its session ran in is gone"))
        }
        Some(ResumeRefusal::Unsupported) => {
            anyhow::bail!(mark("Its agent cannot resume a session"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_toolkit::automations::{End, Item};
    use chrono::{Duration, Utc};

    fn run(status: RunStatus) -> Run {
        Run::new("a", Utc::now(), status)
    }

    fn ended(how: EndedHow, after: Duration) -> Run {
        let mut run = run(RunStatus::Started);
        run.zode = Some("z".into());
        run.ended = Some(End {
            how,
            at: Some(run.at + after),
        });
        run
    }

    #[test]
    fn an_outcome_is_said_in_words() {
        let mut open = run(RunStatus::Started);
        assert_eq!(outcome(&open), "Started", "from before ends were kept");
        open.zode = Some("z".into());
        assert_eq!(outcome(&open), "Running");
        for (how, words) in [
            (EndedHow::Finished, "Finished"),
            (EndedHow::Closed, "Closed before it finished"),
            (EndedHow::WithZode, "Ended with Zode"),
            (
                EndedHow::Failed {
                    reason: "boom".into(),
                },
                "Failed: boom",
            ),
        ] {
            assert_eq!(outcome(&ended(how, Duration::zero())), words);
        }
        assert_eq!(
            outcome(&run(RunStatus::SkippedByPrecheck)),
            "Skipped by its check"
        );
    }

    #[test]
    fn what_started_a_run_and_how_long_it_took_are_said() {
        let schedule = Trigger::NewIssue {
            repo: "me/app".into(),
        };
        let mut cause = Cause {
            by_hand: false,
            item: Some(Item {
                repo: "me/app".into(),
                pull_request: true,
                number: 7,
                url: "https://x.dev/7".into(),
            }),
        };
        assert_eq!(cause_words(&cause, &schedule), "pull request #7");
        cause.by_hand = true;
        assert_eq!(cause_words(&cause, &schedule), "by hand, pull request #7");
        assert_eq!(cause_words(&Cause::default(), &schedule), "GitHub check");

        for (after, words) in [
            (Duration::seconds(8), "took 8 s"),
            (Duration::seconds(125), "took 2 min"),
            (Duration::seconds(3900), "took 1 h 5 min"),
            (Duration::seconds(-30), "took 0 s"),
        ] {
            let run = ended(EndedHow::Finished, after);
            assert_eq!(took(&run).as_deref(), Some(words));
        }
        assert_eq!(took(&run(RunStatus::Started)), None);
    }
}
