//! The right-click menu on a checkout card, and what its entries do.
//!
//! Delete is the only entry that can lose work, so it is the only one that asks
//! twice -- and it says what it is about to remove, because "delete worktree"
//! and "delete a directory with two days of uncommitted work in it" look the
//! same from the menu.

use std::path::{Path, PathBuf};

use gpui::{ClipboardItem, Entity, Window};
use i18n::{mark, t, tr};
use project::git_store::RepositoryId;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use workspace::{MultiWorkspace, NewCenterTerminal};

use crate::branch_panel::checkout_deletion;
use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::tree::worktree_label;

/// The toast saying what a checkout takes on disk.
struct CheckoutSize;

impl BranchPanel {
    pub(crate) fn checkout_context_menu(
        &self,
        id: RepositoryId,
        worktree: &git::repository::Worktree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let panel = cx.entity();
        let path = worktree.path.clone();
        let pinned = self.pinned(cx).contains(&path);
        // The repository's own checkout is not something git will remove, and
        // offering it would be offering to fail.
        let can_delete = !worktree.is_main;
        // A checkout on another machine is not on the disk that would be read.
        let can_measure = !worktree.is_prunable
            && self
                .workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local());
        let label = worktree_label(worktree);
        let worktree = worktree.clone();
        // Read here rather than inside the builder: the builder closure gets no
        // `App`, and the entry has to draw the state it will toggle.
        // `None` is a checkout whose agents this machine cannot record a bypass
        // for, so the toggle is left out rather than shown doing nothing.
        let bypass_available = self.bypass_host(cx).is_some();
        let notes = self.checkout_notes(&path, cx).unwrap_or_default();
        let bypass_on = self.bypass_host(cx).is_some_and(|host| {
            agent_ui::PermissionBypassStore::global(cx)
                .read(cx)
                .is_enabled(&host, &path)
        });

        ContextMenu::build(window, cx, move |menu, _window, _cx| {
            let pin = panel.clone();
            let path_for_pin = path.clone();
            let copy = panel.clone();
            let path_for_copy = path.clone();
            let path_for_terminal = path.clone();
            let reload = panel.clone();
            let path_for_reload = path.clone();
            let remove = panel.clone();
            let path_for_remove = path.clone();
            let measured = panel.clone();
            let path_for_size = path.clone();
            let label_for_size = label.clone();
            let label = label.clone();

            // Starting an agent switches to the checkout first, because an
            // agent runs in the directory its workspace has open -- there is no
            // way to start one "over there" without going there. Listed one per
            // agent rather than behind a submenu: the whole point of the panel
            // is picking a worktree and putting something to work in it, and
            // that should be one click from the card.
            let mut menu = menu;
            for builtin in project::offered_agents() {
                let start = panel.clone();
                let worktree = worktree.clone();
                menu = menu.item(
                    ContextMenuEntry::new(tr!("New {agent}", agent = builtin.display_name))
                        .icon(agent_ui::agent_icon(builtin.id))
                        .icon_position(IconPosition::Start)
                        .icon_color(Color::Custom(agent_ui::agent_color(builtin.id)))
                        .handler(move |window, cx| {
                            start.update(cx, |panel, cx| {
                                panel.switch_to_worktree_with_agent(
                                    &worktree,
                                    Some(builtin.id.to_string()),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }

            // Directly under the "New {agent}" entries because it changes what
            // they do, and nowhere else: this is the only menu whose subject is
            // a checkout. Under an agent it would appear five times and mean
            // five things depending on where the workspace happens to point.
            let bypass = panel.clone();
            let path_for_bypass = path.clone();
            let menu = menu.when(bypass_available, |menu| {
                menu.item(
                    ContextMenuEntry::new(t("Run Agents Without Permission Prompts"))
                        .toggleable(IconPosition::Start, bypass_on)
                        .handler(move |window, cx| {
                            bypass.update(cx, |panel, cx| {
                                panel.toggle_agent_permission_bypass(
                                    id,
                                    path_for_bypass.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
            });

            // With the agent entries because it is about the same list: the sessions
            // shown under this card. Offered even when the card shows none, which is
            // exactly when a session started outside Zode is most likely to be missing.
            let menu = menu.item(
                ContextMenuEntry::new(t("Reload Agent Sessions"))
                    .icon(IconName::RotateCw)
                    .icon_position(IconPosition::Start)
                    .handler(move |_, cx| {
                        reload.update(cx, |panel, cx| {
                            panel.reload_sessions(path_for_reload.clone(), cx);
                        });
                    }),
            );

            let menu = menu.separator().when(bypass_available, |menu| {
                // On the same record of hosts, so left out where that is.
                Self::checkout_notes_entries(menu, &panel, id, &path, label.clone().into(), &notes)
                    .separator()
            });

            let menu = menu
                .item(
                    ContextMenuEntry::new(if pinned { t("Unpin") } else { t("Pin to Top") })
                        .icon(IconName::Pin)
                        .icon_position(IconPosition::Start)
                        .handler(move |_, cx| {
                            pin.update(cx, |panel, cx| panel.toggle_pinned(&path_for_pin, cx));
                        }),
                )
                .item(
                    ContextMenuEntry::new(t("Copy Path"))
                        .icon(IconName::Copy)
                        .icon_position(IconPosition::Start)
                        .handler(move |_, cx| {
                            copy.update(cx, |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    path_for_copy.display().to_string(),
                                ));
                            });
                        }),
                )
                // Beside Copy Path because it is the same kind of act: both
                // reach into the checkout's directory without going to it. The
                // terminal opens in the workspace already in front of the
                // reader, sitting at the other checkout's path -- which is the
                // whole point of running one from a card you are not standing
                // in.
                //
                // A centre tab rather than the terminal dock, because this is a
                // place to work in, the way an agent tab is: it takes the room
                // a tab gets, sits beside the editors, and survives being
                // switched away from. The dock is for the terminal belonging to
                // the checkout the workspace is already open at.
                .item(
                    ContextMenuEntry::new(t("Open in Terminal"))
                        .icon(IconName::Terminal)
                        .icon_position(IconPosition::Start)
                        .handler(move |window, cx| {
                            window.dispatch_action(
                                Box::new(NewCenterTerminal {
                                    working_directory: Some(path_for_terminal.clone()),
                                    // Not `local`: a remote project's checkout
                                    // is a path on the remote, and a local
                                    // shell would open somewhere that path does
                                    // not mean anything.
                                    local: false,
                                }),
                                cx,
                            );
                        }),
                );

            let menu = menu.when(can_measure, |menu| {
                menu.item(
                    ContextMenuEntry::new(t("Show Size"))
                        .icon(IconName::Info)
                        .icon_position(IconPosition::Start)
                        .handler(move |window, cx| {
                            measured.update(cx, |panel, cx| {
                                panel.show_checkout_size(
                                    path_for_size.clone(),
                                    label_for_size.clone(),
                                    window,
                                    cx,
                                )
                            });
                        }),
                )
            });

            menu.separator().item(
                ContextMenuEntry::new(t("Delete Worktree\u{2026}"))
                    .icon(IconName::Trash)
                    .icon_position(IconPosition::Start)
                    .icon_color(Color::Error)
                    .disabled(!can_delete)
                    .handler(move |window, cx| {
                        remove.update(cx, |panel, cx| {
                            panel.confirm_delete_checkout(
                                id,
                                path_for_remove.clone(),
                                label.clone(),
                                window,
                                cx,
                            )
                        });
                    }),
            )
        })
    }

    pub(crate) fn toggle_pinned(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let path_string = path.to_string_lossy().to_string();
        self.checkout_state.update(cx, |state, cx| {
            let mut pinned = state.pinned().to_vec();
            match pinned.iter().position(|pinned| pinned == &path_string) {
                Some(index) => {
                    pinned.remove(index);
                }
                None => pinned.push(path_string),
            }
            state.set_pinned(pinned, cx);
        });
        self.mark_stale(cx);
        cx.notify();
    }

    /// Moves `dragged` to sit where `target` is.
    ///
    /// The whole visible order is written down, not just the pair that moved:
    /// a list that remembers two positions and derives the rest reshuffles
    /// itself the next time anything else changes.
    pub(crate) fn reorder_checkout(
        &mut self,
        dragged: &std::path::Path,
        target: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        if dragged == target {
            return;
        }
        let mut order: Vec<PathBuf> = self
            .repos
            .iter()
            .flat_map(|repo| repo.worktrees.iter())
            .map(|worktree| worktree.path.clone())
            .collect();

        let Some(from) = order.iter().position(|path| path == dragged) else {
            return;
        };
        let moved = order.remove(from);
        let Some(to) = order.iter().position(|path| path == target) else {
            return;
        };
        order.insert(to, moved);

        let order = order
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        self.checkout_state
            .update(cx, |state, cx| state.set_order(order, cx));
        self.mark_stale(cx);
        cx.notify();
    }

    /// Turns the per-checkout permission bypass on or off.
    ///
    /// Asks before switching it **on** and not before switching it off. Putting
    /// friction on the way back to asking-for-permission would be friction in
    /// the wrong direction.
    pub(crate) fn toggle_agent_permission_bypass(
        &mut self,
        id: RepositoryId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The repository's own anchor, never the checkout it is open at -- the
        // record is pruned by repository, and `work_directory_abs_path` is a
        // different directory in every checkout. See `RepoData::anchor`.
        let Some(anchor) = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| repo.anchor.clone())
        else {
            return;
        };
        let Some(host) = self.bypass_host(cx) else {
            return;
        };
        let store = agent_ui::PermissionBypassStore::global(cx);

        if store.read(cx).is_enabled(&host, &path) {
            store.update(cx, |store, cx| store.set(&host, &path, &anchor, false, cx));
            self.mark_stale(cx);
            cx.notify();
            return;
        }

        // Three clauses, and the middle one is the one readers get wrong: the
        // scope is the checkout, but the agent's reach is the whole machine.
        let detail = tr!(
            "{path}\n\nAgents started in this checkout will not ask before they act.\n\nThey still run as you, with your credentials and your network access -- this limits where the setting applies, not what an agent can reach.\n\nOther checkouts are unaffected.",
            path = path.display()
        );
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            t("Run agents here without permission prompts?"),
            Some(&detail),
            // Cancel second, so a stray Return does not switch off a safety
            // control.
            &[
                gpui::PromptButton::new(t("Enable")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );

        cx.spawn_in(window, async move |panel, cx| {
            if prompt.await.ok() != Some(0) {
                return;
            }
            panel
                .update(cx, |panel, cx| {
                    agent_ui::PermissionBypassStore::global(cx)
                        .update(cx, |store, cx| store.set(&host, &path, &anchor, true, cx));
                    panel.mark_stale(cx);
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    /// Asks before removing, and names what the removal and, if the reader
    /// opts in, its agent sessions would take.
    ///
    /// `force` is deliberately false: git refuses a worktree with uncommitted
    /// changes, and that refusal is the last guard between a stray click and
    /// somebody's afternoon. The error it returns is shown rather than
    /// swallowed and retried with force.
    ///
    /// Git runs first, before a single tab closes or a single session moves.
    /// A non-force `remove_worktree` refuses a dirty tree, and a live agent
    /// usually leaves one dirty -- closing that agent's tab, or trashing its
    /// transcript, ahead of a removal that then fails would destroy
    /// recoverable-nothing for a retry that costs nothing. Only once git
    /// itself agrees the worktree is gone does anything about its sessions
    /// happen.
    ///
    /// `pub(crate)` so `lifecycle::tests` can drive it directly without going
    /// through the menu's click handler, which only exists to plumb the
    /// entry's own arguments through.
    pub(crate) fn show_checkout_size(
        &mut self,
        path: PathBuf,
        label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let fs = workspace.read(cx).project().read(cx).fs().clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let what: SharedString = label.clone().into();
            let Some(sizes) =
                crate::worktree_size::measure(&workspace, fs, vec![path], what, cx).await
            else {
                return;
            };
            let Some(size) = sizes.first() else {
                return;
            };
            let message = tr!("{label} takes {size}", label, size = size.label());
            // The window may have closed, and then there is nobody to tell.
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        workspace::Toast::new(
                            workspace::notifications::NotificationId::unique::<CheckoutSize>(),
                            message,
                        ),
                        cx,
                    );
                })
                .ok();
        })
        .detach();
    }

    pub(crate) fn confirm_delete_checkout(
        &mut self,
        id: RepositoryId,
        path: PathBuf,
        label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository(id, cx) else {
            return;
        };
        let Some(project) = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).project().clone())
        else {
            return;
        };

        // Sibling worktrees of the same repository, so a session in one that
        // happens to nest under this path is not swept up with it -- see
        // `checkout_deletion::plan_session_deletion`'s own doc.
        let other_live_worktrees: Vec<PathBuf> = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| {
                repo.worktrees
                    .iter()
                    .map(|worktree| worktree.path.clone())
                    .filter(|worktree_path| worktree_path != &path)
                    .collect()
            })
            .unwrap_or_default();

        // A panel that has never been shown has no session store yet
        // (`session_store` stays `None` until `ensure_session_store` runs),
        // and asking one into existence just to answer a menu click would
        // make opening this menu the thing that pays for the first sweep.
        // An empty plan is the correct answer for that reader: today's
        // prompt, unchanged.
        let lives_on = checkout_deletion::SessionsLiveOn::of(project.read(cx));
        let index = self
            .session_store
            .as_ref()
            .map(|store| store.read(cx).index().clone());
        let plan = checkout_deletion::checkout_session_plan(
            lives_on,
            index.as_deref(),
            &path,
            &other_live_worktrees,
        );

        let worktrees = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| repo.worktrees.to_vec())
            .unwrap_or_default();
        let branch = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .and_then(|repo| repo.worktrees.iter().find(|worktree| worktree.path == path))
            .and_then(|worktree| worktree.branch_name())
            .map(str::to_string);
        let pending = checkout_deletion::PendingDelete {
            repository: repo.clone(),
            project,
            path: path.clone(),
            label,
            listed_branch: branch,
            other_live_worktrees,
            plan,
        };

        let panel_workspace = self.workspace.clone();
        // Captured here, not re-derived inside the spawned task: reaching a
        // `MultiWorkspace` through this same handle from inside that task
        // works because the task runs on a later turn, once this window is
        // back on `cx.windows` -- see `checkout_deletion::agent_tabs_in`'s
        // own doc for why doing it from here, synchronously, does not.
        let window_handle = window.window_handle().downcast::<MultiWorkspace>();

        cx.spawn_in(window, async move |panel, cx| {
            let agreed = match pending.ask(cx).await {
                Ok(Some(agreed)) => agreed,
                Ok(None) => return,
                Err(error) => {
                    panel
                        .update_in(cx, |panel, window, cx| {
                            panel.report_failure(
                                gpui::Task::ready(Err(error)),
                                "update-ref",
                                window,
                                cx,
                            );
                        })
                        .ok();
                    return;
                }
            };
            let choice = agreed.choice;

            let may_go =
                crate::delete_hook::before_removal(&panel_workspace, &repo, &path, &worktrees, cx)
                    .await;
            let result = match may_go {
                Ok(None) => return,
                Ok(Some(_removal)) => match pending.make_way(&agreed, cx).await {
                    Ok(()) => {
                        let receiver =
                            repo.update(cx, |repo, _| repo.remove_worktree(path.clone(), false));
                        // The channel closing means the repository went away
                        // mid-delete; there is nothing to report and nothing
                        // to retry.
                        let Ok(result) = receiver.await else { return };
                        result
                    }
                    Err(error) => Err(error),
                },
                Err(refusal) => Err(refusal),
            };
            let plan = pending.plan;

            // Only once the worktree is gone: git refuses to delete a branch
            // still checked out anywhere, and `-d` keeps one holding commits
            // that are not merged, so nothing here can lose work.
            if result.is_ok()
                && choice.delete_branch
                && let checkout_deletion::CheckoutHead::Branch(branch) = agreed.head
            {
                let receiver = repo.update(cx, |repo, _| repo.delete_branch(false, branch));
                let deleted = receiver
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!(mark("the repository went away"))));
                panel
                    .update_in(cx, |panel, window, cx| {
                        panel.report_failure(gpui::Task::ready(deleted), "branch -d", window, cx);
                    })
                    .ok();
            }

            // Keeping the sessions is today's behaviour exactly, whatever
            // `result` says. A failed removal on the combined route takes the
            // same path: nothing about sessions has happened yet, so nothing
            // about sessions should.
            if !choice.take_sessions || result.is_err() {
                panel
                    .update_in(cx, |panel, window, cx| {
                        panel.prune_checkout_state(&path, cx);
                        panel.report_failure(
                            gpui::Task::ready(result),
                            "worktree remove",
                            window,
                            cx,
                        );
                        panel.mark_stale(cx);
                    })
                    .ok();
                return;
            }

            // From here the removal succeeded and the reader asked for the
            // combined delete: close the checkout's agent tabs, then take
            // their sessions, before the row disappears from the tree.
            let Some(workspace) = panel_workspace.upgrade() else {
                panel
                    .update_in(cx, |panel, _window, cx| {
                        panel.prune_checkout_state(&path, cx);
                        panel.mark_stale(cx);
                    })
                    .ok();
                return;
            };

            let other_reachable = window_handle
                .and_then(|handle| {
                    handle
                        .update(cx, |multi_workspace, _window, _cx| {
                            multi_workspace.retained_workspaces().to_vec()
                        })
                        .ok()
                })
                .unwrap_or_default();

            let tabs = cx
                .update(|_window, cx| {
                    checkout_deletion::agent_tabs_in(&path, &panel_workspace, &other_reachable, cx)
                })
                .unwrap_or_default();

            // The agents were ended before the removal. Waited on again for
            // one started since: one still writing would put its session
            // back, so its sessions stay for the history to delete later.
            let exited = cx.update(|_window, cx| {
                checkout_deletion::stop_agents_and_wait(&tabs, &plan.targets, cx)
            });
            if let Ok(close) =
                cx.update(|window, cx| checkout_deletion::close_agent_tabs(tabs, window, cx))
            {
                close.await;
            }
            let exited = match exited {
                Ok(exited) => exited.await,
                Err(_) => false,
            };

            if !exited {
                cx.update(|_window, cx| agent_ui::notify_checkout_sessions_kept(&workspace, cx))
                    .ok();
            } else if let Ok(delete) = cx.update(|_window, cx| {
                agent_ui::execute_session_deletion(&workspace, plan.targets, cx)
            }) {
                delete.await;
            }

            panel
                .update_in(cx, |panel, _window, cx| {
                    panel.prune_checkout_state(&path, cx);
                    if let Some(store) = panel.session_store.clone() {
                        store.update(cx, |store, cx| store.refresh(cx));
                    }
                    panel.mark_stale(cx);
                })
                .ok();
        })
        .detach();
    }

    /// Drops `path` from what the reader pinned and ordered.
    ///
    /// Run on every branch a delete can take, successful or not: the
    /// reader's opinions about a path that may be gone are not worth
    /// keeping either way.
    pub(crate) fn prune_checkout_state(&mut self, path: &Path, cx: &mut Context<Self>) {
        let path_string = path.to_string_lossy().to_string();
        self.checkout_state.update(cx, |state, cx| {
            let mut pinned = state.pinned().to_vec();
            pinned.retain(|pinned| pinned != &path_string);
            state.set_pinned(pinned, cx);

            let mut order = state.order().to_vec();
            order.retain(|kept| kept != &path_string);
            state.set_order(order, cx);
        });
    }
}
