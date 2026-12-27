//! A merge, rebase, cherry-pick or revert that Git stopped part way: its name
//! in the panel, with the ways on and back.

use git::repository::{GitOperation, OperationOutcome, OperationStep};
use i18n::{t, tr, tr_plural};
use ui::Callout;

use super::*;

/// Says how a command run on a paused operation or on a commit came out. A
/// command that went through says nothing: the panel and the graph show it.
pub fn report_operation(
    workspace: &WeakEntity<Workspace>,
    command: &str,
    result: anyhow::Result<OperationOutcome>,
    cx: &mut App,
) {
    let Some(workspace) = workspace.upgrade() else {
        result.log_err();
        return;
    };
    match result {
        Ok(OperationOutcome::Finished) => {}
        Ok(OperationOutcome::StoppedOnConflicts) => {
            let message = tr!(
                "git {command} stopped on conflicts. Resolve them to go on",
                command
            );
            workspace.update(cx, |workspace, cx| {
                let toast = StatusToast::new(message, cx, |this, _| {
                    this.icon(
                        Icon::new(IconName::Warning)
                            .size(IconSize::Small)
                            .color(Color::Warning),
                    )
                });
                workspace.toggle_status_toast(toast, cx)
            });
        }
        Err(error) => show_error_toast(workspace, command.to_string(), error, cx),
    }
}

/// What is asked before a step that throws work away: the question, what is
/// lost, and the button that goes ahead.
fn confirmation(
    operation: GitOperation,
    step: OperationStep,
) -> Option<(String, &'static str, String)> {
    let (detail, button) = match (step, operation) {
        (OperationStep::Continue, _) => return None,
        // `git rebase --skip` resets the whole working tree.
        (OperationStep::Skip, GitOperation::Rebase) => (
            t(
                "The commit Git stopped on is left out of the branch. Resolved conflicts and \
             changes to tracked files are lost.",
            ),
            t("Skip Commit"),
        ),
        // The others use `git reset --merge`, which keeps unstaged changes to
        // files it has no need to touch and drops everything staged.
        (OperationStep::Skip, _) => (
            t(
                "The commit Git stopped on is left out. Resolved conflicts and staged changes are \
             lost.",
            ),
            t("Skip Commit"),
        ),
        (OperationStep::Abort, GitOperation::Merge) => (
            t("The merge is undone. Resolved conflicts and staged changes are lost."),
            t("Abort Merge"),
        ),
        (OperationStep::Abort, GitOperation::Rebase) => (
            t(
                "The branch goes back to where it was before the rebase. Commits rebased so far, \
             resolved conflicts and changes to tracked files are lost.",
            ),
            t("Abort Rebase"),
        ),
        (OperationStep::Abort, GitOperation::CherryPick) => (
            t(
                "The branch goes back to where it was before the cherry-pick. Commits picked so \
             far, resolved conflicts and staged changes are lost.",
            ),
            t("Abort Cherry-Pick"),
        ),
        (OperationStep::Abort, GitOperation::Revert) => (
            t(
                "The branch goes back to where it was before the revert. Reverts made so far, \
             resolved conflicts and staged changes are lost.",
            ),
            t("Abort Revert"),
        ),
    };
    let question = if step == OperationStep::Skip {
        t("Skip this commit?").to_string()
    } else {
        match operation {
            GitOperation::Merge => t("Abort the merge?"),
            GitOperation::Rebase => t("Abort the rebase?"),
            GitOperation::CherryPick => t("Abort the cherry-pick?"),
            GitOperation::Revert => t("Abort the revert?"),
        }
        .to_string()
    };
    Some((question, button, detail.to_string()))
}

impl GitPanel {
    pub(super) fn render_paused_operation(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repository = self.active_repository.as_ref()?.read(cx);
        let operation = repository.operation?;
        let conflicted = repository.status_summary().conflict;
        let description = match conflicted {
            0 => t("Nothing is left in conflict.").to_string(),
            count => tr_plural!(
                count,
                "1 file is still in conflict. Resolve and stage it to continue.",
                "{count} files are still in conflict. Resolve and stage them to continue."
            ),
        };

        let running = self.operation_step.is_some();
        let button = |id: &'static str, label: &'static str, step: OperationStep| {
            let button = Button::new(id, label)
                .label_size(LabelSize::Small)
                .style(ButtonStyle::Outlined)
                .disabled(running || (step == OperationStep::Continue && conflicted > 0))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.step_paused_operation(step, window, cx)
                }));
            let button = if step == OperationStep::Continue && conflicted > 0 {
                button.tooltip(Tooltip::text(t(
                    "Resolve and stage the files in conflict first",
                )))
            } else {
                button
            };
            div().debug_selector(move || id.into()).child(button)
        };

        let mut callout = Callout::new()
            .severity(Severity::Warning)
            .title(match operation {
                GitOperation::Merge => t("Merge in progress"),
                GitOperation::Rebase => t("Rebase in progress"),
                GitOperation::CherryPick => t("Cherry-pick in progress"),
                GitOperation::Revert => t("Revert in progress"),
            })
            .description(description);
        if self.has_write_access(cx) {
            callout = callout.actions_slot(
                h_flex()
                    .gap_1()
                    .child(button(
                        "git-operation-continue",
                        t("Continue"),
                        OperationStep::Continue,
                    ))
                    .when(operation.can_skip(), |this| {
                        this.child(button("git-operation-skip", t("Skip"), OperationStep::Skip))
                    })
                    .child(button(
                        "git-operation-abort",
                        t("Abort"),
                        OperationStep::Abort,
                    )),
            );
        }
        Some(
            div()
                .debug_selector(|| "git-paused-operation".into())
                .child(callout)
                .into_any_element(),
        )
    }

    fn step_paused_operation(
        &mut self,
        step: OperationStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.operation_step.is_some() {
            return;
        }
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let Some(operation) = repository.read(cx).operation else {
            return;
        };
        let answer = confirmation(operation, step).map(|(question, button, detail)| {
            window.prompt(
                PromptLevel::Warning,
                &question,
                Some(&detail),
                &[
                    gpui::PromptButton::new(button),
                    gpui::PromptButton::cancel(t("Cancel")),
                ],
                cx,
            )
        });
        let workspace = self.workspace.clone();
        self.operation_step = Some(cx.spawn(async move |this, cx| {
            let confirmed = match answer {
                // A prompt dropped without an answer is not a yes.
                Some(answer) => answer.await.ok() == Some(0),
                None => true,
            };
            if confirmed {
                let result = repository
                    .update(cx, |repository, _| {
                        repository.step_operation(operation, step)
                    })
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result);
                let command = format!("{} {}", operation.command(), step.flag());
                cx.update(|cx| report_operation(&workspace, &command, result, cx));
            }
            this.update(cx, |this, cx| {
                this.operation_step = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use git::{
        repository::repo_path,
        status::{UnmergedStatus, UnmergedStatusCode},
    };
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use project::FakeFs;
    use serde_json::json;
    use util::path;
    use workspace::MultiWorkspace;

    use super::*;

    async fn panel(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<GitPanel>, &mut VisualTestContext) {
        zlog::init_test();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/repo"), json!({ ".git": {}, "a.rs": "a" }))
            .await;
        let project = Project::test(fs.clone(), [path!("/repo").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        cx.run_until_parked();
        let panel = workspace.update_in(cx, GitPanel::new);
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<GitPanel>(window, cx);
        });
        settle(&panel, cx);
        (fs, panel, cx)
    }

    fn settle(panel: &Entity<GitPanel>, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(2 * UPDATE_DEBOUNCE);
        cx.run_until_parked();
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    fn pause(
        fs: &FakeFs,
        operation: GitOperation,
        conflicted: bool,
        panel: &Entity<GitPanel>,
        cx: &mut VisualTestContext,
    ) {
        fs.with_git_state(path!("/repo/.git").as_ref(), true, |state| {
            state.operation = Some(operation);
            state.unmerged_paths.clear();
            if conflicted {
                state.unmerged_paths.insert(
                    repo_path("a.rs"),
                    UnmergedStatus {
                        first_head: UnmergedStatusCode::Updated,
                        second_head: UnmergedStatusCode::Updated,
                    },
                );
            }
        })
        .expect("the fake repository exists");
        settle(panel, cx);
    }

    fn commands(fs: &FakeFs) -> Vec<String> {
        fs.with_git_state(path!("/repo/.git").as_ref(), false, |state| {
            state.operation_commands.clone()
        })
        .expect("the fake repository exists")
    }

    fn shows(selector: &'static str, cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds(selector).is_some()
    }

    fn click(selector: &'static str, panel: &Entity<GitPanel>, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        settle(panel, cx);
    }

    #[gpui::test]
    async fn the_paused_operation_is_named_with_what_git_allows(cx: &mut TestAppContext) {
        let (fs, panel, cx) = panel(cx).await;
        assert!(!shows("git-paused-operation", cx));

        pause(&fs, GitOperation::Rebase, false, &panel, cx);
        assert!(
            shows("git-paused-operation", cx),
            "with nothing in conflict"
        );
        for button in [
            "git-operation-continue",
            "git-operation-skip",
            "git-operation-abort",
        ] {
            assert!(shows(button, cx), "{button}");
        }

        pause(&fs, GitOperation::Merge, true, &panel, cx);
        assert!(shows("git-operation-abort", cx));
        assert!(
            !shows("git-operation-skip", cx),
            "a merge has no commit to skip"
        );
    }

    #[gpui::test]
    async fn continue_waits_for_the_conflicts(cx: &mut TestAppContext) {
        let (fs, panel, cx) = panel(cx).await;
        pause(&fs, GitOperation::CherryPick, true, &panel, cx);
        click("git-operation-continue", &panel, cx);
        assert!(commands(&fs).is_empty(), "{:?}", commands(&fs));

        pause(&fs, GitOperation::CherryPick, false, &panel, cx);
        click("git-operation-continue", &panel, cx);
        assert_eq!(commands(&fs), ["cherry-pick --continue"]);
        assert!(!shows("git-paused-operation", cx));
    }

    fn toast(panel: &Entity<GitPanel>, cx: &mut VisualTestContext) -> Option<String> {
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the workspace is alive");
        workspace.read_with(cx, |workspace, cx| {
            let toast = workspace
                .toast_layer()
                .read(cx)
                .active_toast::<StatusToast>()?;
            Some(toast.read(cx).text().to_string())
        })
    }

    #[gpui::test]
    async fn a_step_git_refuses_is_said_so(cx: &mut TestAppContext) {
        let (fs, panel, cx) = panel(cx).await;
        pause(&fs, GitOperation::Revert, false, &panel, cx);
        fs.with_git_state(path!("/repo/.git").as_ref(), true, |state| {
            state.simulated_operation_error = Some("hook declined".into());
        })
        .expect("the fake repository exists");
        click("git-operation-continue", &panel, cx);
        assert_eq!(
            toast(&panel, cx).as_deref(),
            Some("git revert --continue failed")
        );
        assert!(shows("git-paused-operation", cx), "it is still paused");
    }

    #[gpui::test]
    async fn abort_and_skip_run_only_once_confirmed(cx: &mut TestAppContext) {
        let (fs, panel, cx) = panel(cx).await;
        for (button, confirm, command) in [
            ("git-operation-skip", "Skip Commit", "rebase --skip"),
            ("git-operation-abort", "Abort Rebase", "rebase --abort"),
        ] {
            pause(&fs, GitOperation::Rebase, true, &panel, cx);
            let before = commands(&fs);

            click(button, &panel, cx);
            let (_, detail) = cx.pending_prompt().expect("it asks first");
            assert!(detail.contains("lost"), "what is lost: {detail}");
            assert_eq!(commands(&fs), before, "nothing runs while it asks");
            cx.simulate_prompt_answer("Cancel");
            settle(&panel, cx);
            assert_eq!(commands(&fs), before);

            click(button, &panel, cx);
            cx.simulate_prompt_answer(confirm);
            settle(&panel, cx);
            assert_eq!(commands(&fs).last().map(String::as_str), Some(command));
        }
    }
}
