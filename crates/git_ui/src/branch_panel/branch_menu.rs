//! The right-click menu on a local branch row: the checkout card's menu, made
//! to mean the same things for a branch that no checkout has out.

use std::path::{Path, PathBuf};

use gpui::{ClipboardItem, Entity, Window};
use i18n::{t, tr};
use project::git_store::RepositoryId;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use util::ResultExt as _;

use crate::branch_panel::branch_switch::StartOnBranch;
use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::remote::RemoteOp;
use crate::worktree_service::{ask_to_open_by_itself, repositories_to_name};

/// The key a pinned branch is kept under, in the same pinned list the checkouts
/// use.
///
/// That list holds checkout paths and is compared against them, so the key must
/// never read as one: no absolute path starts with `branch:`. The repository's
/// anchor is in it because two repositories can both have a `feature`.
pub(crate) fn branch_pin_key(repo_anchor: &Path, branch: &str) -> PathBuf {
    PathBuf::from(format!("branch:{}\n{branch}", repo_anchor.display()))
}

impl BranchPanel {
    pub(crate) fn branch_is_pinned(&self, id: RepositoryId, branch: &str, cx: &App) -> bool {
        self.repos
            .iter()
            .find(|repo| repo.id == id)
            .is_some_and(|repo| {
                self.pinned(cx)
                    .contains(&branch_pin_key(&repo.anchor, branch))
            })
    }

    pub(crate) fn branch_context_menu(
        &self,
        id: RepositoryId,
        branch: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let panel = cx.entity();
        let pinned = self.branch_is_pinned(id, &branch, cx);
        let has_upstream = self.branch_has_upstream(id, &branch);
        let pin_key = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| branch_pin_key(&repo.anchor, &branch));
        // The reload spinner is drawn on the card of the checkout this window
        // stands in: that is where a switch to this branch would land.
        let here = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| repo.path.to_path_buf());

        ContextMenu::build(window, cx, move |menu, _window, _cx| {
            // An agent works in whatever the checkout has out, so starting one
            // goes to the branch first -- or, with the checkout busy, to a
            // worktree of the branch's own.
            let mut menu = menu;
            for builtin in project::offered_agents() {
                let start = panel.clone();
                let branch = branch.clone();
                menu = menu.item(
                    ContextMenuEntry::new(tr!("New {agent}", agent = builtin.display_name))
                        .icon(agent_ui::agent_icon(builtin.id))
                        .icon_position(IconPosition::Start)
                        .icon_color(Color::Custom(agent_ui::agent_color(builtin.id)))
                        .handler(move |window, cx| {
                            start.update(cx, |panel, cx| {
                                panel.start_on_branch(
                                    id,
                                    branch.to_string(),
                                    StartOnBranch::Agent(builtin.id.to_string()),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }

            let terminal = panel.clone();
            let branch_for_terminal = branch.clone();
            let open = panel.clone();
            let branch_for_worktree = branch.clone();
            let reload = panel.clone();
            let menu = menu
                .item(
                    ContextMenuEntry::new(t("Open in Terminal"))
                        .icon(IconName::Terminal)
                        .icon_position(IconPosition::Start)
                        .handler(move |window, cx| {
                            terminal.update(cx, |panel, cx| {
                                panel.start_on_branch(
                                    id,
                                    branch_for_terminal.to_string(),
                                    StartOnBranch::Terminal,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                // The way to work on the branch without touching the agents in
                // this checkout: a checkout of its own.
                .item(
                    ContextMenuEntry::new(t("Open in New Worktree"))
                        .icon(IconName::GitBranchPlus)
                        .icon_position(IconPosition::Start)
                        .handler(move |window, cx| {
                            open.update(cx, |panel, cx| {
                                panel.open_branch_in_new_worktree(
                                    id,
                                    branch_for_worktree.to_string(),
                                    None,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .when_some(here, |menu, here| {
                    menu.item(
                        ContextMenuEntry::new(t("Reload Agent Sessions"))
                            .icon(IconName::RotateCw)
                            .icon_position(IconPosition::Start)
                            .handler(move |_, cx| {
                                reload.update(cx, |panel, cx| {
                                    panel.reload_sessions(here.clone(), cx);
                                });
                            }),
                    )
                });

            // Fetch and pull need the remote the branch tracks; push sets one
            // up when there is none.
            let mut menu = menu.separator();
            for (label, op, needs_upstream) in [
                (t("Fetch"), RemoteOp::Fetch, true),
                (t("Pull (Fast-Forward)"), RemoteOp::Pull, true),
                (t("Push"), RemoteOp::Push, false),
            ] {
                let run = panel.clone();
                let branch = branch.clone();
                menu = menu.item(
                    ContextMenuEntry::new(label)
                        .disabled(needs_upstream && !has_upstream)
                        .handler(move |window, cx| {
                            run.update(cx, |panel, cx| {
                                panel.run_branch_op(id, branch.to_string(), op, window, cx);
                            });
                        }),
                );
            }

            let pin = panel.clone();
            let copy_name = branch.clone();
            let menu = menu
                .separator()
                .when_some(pin_key, |menu, pin_key| {
                    menu.item(
                        ContextMenuEntry::new(if pinned { t("Unpin") } else { t("Pin to Top") })
                            .icon(IconName::Pin)
                            .icon_position(IconPosition::Start)
                            .handler(move |_, cx| {
                                pin.update(cx, |panel, cx| panel.toggle_pinned(&pin_key, cx));
                            }),
                    )
                })
                .item(
                    ContextMenuEntry::new(t("Copy Branch Name"))
                        .icon(IconName::Copy)
                        .icon_position(IconPosition::Start)
                        .handler(move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_name.to_string()));
                        }),
                );

            let remove = panel.clone();
            menu.separator().item(
                ContextMenuEntry::new(t("Delete Branch\u{2026}"))
                    .icon(IconName::Trash)
                    .icon_position(IconPosition::Start)
                    .icon_color(Color::Error)
                    .handler(move |window, cx| {
                        remove.update(cx, |panel, cx| {
                            panel.confirm_delete_branch(id, branch.to_string(), window, cx);
                        });
                    }),
            )
        })
    }

    /// Creates a worktree that is on `branch`, where the setting says, and
    /// switches the window to it. `start` happens in the new worktree once it
    /// is open.
    pub(crate) fn open_branch_in_new_worktree(
        &mut self,
        id: RepositoryId,
        branch: String,
        start: Option<StartOnBranch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (agent, terminal) = match start {
            Some(StartOnBranch::Agent(agent)) => (Some(agent), false),
            Some(StartOnBranch::Terminal) => (None, true),
            None => (None, false),
        };
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                let project = workspace.project().read(cx);
                let Ok(repositories) = repositories_to_name(&repository, project, cx) else {
                    ask_to_open_by_itself(&repository, workspace, cx);
                    return;
                };
                crate::worktree_service::handle_create_worktree(
                    workspace,
                    &zode_actions::CreateWorktree {
                        worktree_name: None,
                        branch_target: zode_actions::NewWorktreeBranchTarget::CheckOutBranch {
                            name: branch,
                        },
                        agent,
                        terminal,
                        location: None,
                        issue: None,
                        repositories,
                    },
                    window,
                    None,
                    cx,
                );
            })
            .log_err();
    }

    /// Asks, then deletes the branch with `git branch -d`.
    ///
    /// Not forced: git refuses a branch whose commits are reachable from
    /// nowhere else, and that refusal is shown rather than overridden. The
    /// agent sessions listed under the branch are left alone -- they are
    /// transcripts, and drop back under the checkout they ran in.
    pub(crate) fn confirm_delete_branch(
        &mut self,
        id: RepositoryId,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository(id, cx) else {
            return;
        };
        let pin_key = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| branch_pin_key(&repo.anchor, &branch));
        let detail = t(
            "Git refuses a branch with commits that are not merged anywhere else.\n\nThe agent sessions listed under it are kept.",
        );
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            &tr!("Delete branch {branch}?", branch),
            Some(detail),
            &[
                gpui::PromptButton::new(t("Delete")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            if prompt.await.ok() != Some(0) {
                return;
            }
            panel
                .update_in(cx, |panel, window, cx| {
                    if let Some(pin_key) = pin_key
                        && panel.pinned(cx).contains(&pin_key)
                    {
                        panel.toggle_pinned(&pin_key, cx);
                    }
                    let action = format!("Delete branch {branch}");
                    let task = cx.spawn(async move |_, cx| {
                        crate::branch_service::delete_branch(repo, false, branch, cx).await
                    });
                    panel.report_failure(task, action, window, cx);
                })
                .log_err();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::branch_pin_key;
    use std::path::Path;

    #[test]
    fn a_branch_pin_never_reads_as_a_checkout_path() {
        let key = branch_pin_key(Path::new("/repos/zode"), "feature");
        assert!(!key.is_absolute());
        assert_ne!(key, branch_pin_key(Path::new("/repos/other"), "feature"));
        assert_ne!(key, branch_pin_key(Path::new("/repos/zode"), "feature-2"));
    }
}
