use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use collections::HashSet;
use fuzzy::StringMatchCandidate;
use git::repository::Worktree as GitWorktree;
use gpui::{
    Action, AnyElement, App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Render, SharedString, Styled, Subscription, Task,
    WeakEntity, Window, actions, rems,
};
use i18n::{mark, t, tr};
use picker::{Picker, PickerDelegate, PickerEditorPosition};
use project::Project;
use project::git_store::{Repository, RepositoryEvent};
use ui::{
    Button, Divider, HighlightedLabel, IconButton, KeyBinding, ListItem, ListItemSpacing, Tooltip,
    prelude::*,
};
use ui_input::ErasedEditor;
use util::ResultExt as _;
use util::paths::PathExt;
use workspace::{
    ModalView, MultiWorkspace, Workspace, dock::DockPosition, notifications::DetachAndPromptErr,
};

use crate::branch_panel::checkout_deletion;
use crate::git_panel::show_error_toast;
use zode_actions::{
    CreateWorktree, NewWorktreeBranchTarget, OpenWorktreeInNewWindow, SwitchWorktree,
};

actions!(worktree_picker, [DeleteWorktree]);

pub struct WorktreePicker {
    picker: Entity<Picker<WorktreePickerDelegate>>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl WorktreePicker {
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focused_dock = workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).focused_dock_position(window, cx));
        Self::new_inner(project, workspace, focused_dock, false, window, cx)
    }

    pub fn new_modal(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        focused_dock: Option<DockPosition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner(project, workspace, focused_dock, true, window, cx)
    }

    fn new_inner(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        focused_dock: Option<DockPosition>,
        hosted_as_modal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project_ref = project.read(cx);
        let project_worktree_paths: HashSet<PathBuf> = project_ref
            .visible_worktrees(cx)
            .map(|wt| wt.read(cx).abs_path().to_path_buf())
            .collect();

        let has_multiple_repositories = project_ref.repositories(cx).len() > 1;
        let repository = project_ref.active_repository(cx);

        let current_branch_name = repository.as_ref().and_then(|repo| {
            repo.read(cx)
                .branch
                .as_ref()
                .map(|branch| branch.name().to_string())
        });

        let default_branch_request = repository.clone().map(|repository| {
            repository.update(cx, |repository, _| repository.default_branch(false))
        });

        let initial_matches = vec![WorktreeEntry::CreateFromCurrentBranch];

        let delegate = WorktreePickerDelegate {
            matches: initial_matches,
            all_worktrees: Vec::new(),
            project_worktree_paths,
            selected_index: 0,
            project,
            workspace,
            focused_dock,
            current_branch_name,
            default_branch_name: None,
            has_multiple_repositories,
            focus_handle: cx.focus_handle(),
            show_footer: hosted_as_modal,
            hosted_as_modal,
            reload_task: None,
            reloading: false,
        };

        let picker = cx.new(|cx| {
            Picker::list(delegate, window, cx)
                .list_measure_all()
                .show_scrollbar(true)
                .modal(false)
                .max_height(Some(rems(20.).into()))
        });

        let picker_focus_handle = picker.focus_handle(cx);
        picker.update(cx, |picker, _| {
            picker.delegate.focus_handle = picker_focus_handle;
        });

        let mut subscriptions = Vec::new();

        picker.update(cx, |picker, cx| {
            WorktreePickerDelegate::reload_worktrees(picker, window, cx);
        });

        {
            let picker_handle = picker.downgrade();
            cx.spawn_in(window, async move |_this, cx| {
                let default_branch = match default_branch_request {
                    Some(req) => req.await.ok().and_then(Result::ok).flatten(),
                    None => None,
                };

                picker_handle.update_in(cx, |picker, window, cx| {
                    picker.delegate.default_branch_name =
                        default_branch.map(|branch| branch.to_string());
                    picker.refresh(window, cx);
                })?;

                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
        }

        if let Some(repo) = &repository {
            let picker_entity = picker.downgrade();
            subscriptions.push(cx.subscribe_in(
                repo,
                window,
                move |_this, repo, event: &RepositoryEvent, window, cx| {
                    if matches!(event, RepositoryEvent::GitWorktreeListChanged)
                        && let Some(picker) = picker_entity.upgrade()
                    {
                        // Deliberately the repository this subscription was registered on, not
                        // whatever is active now: the rest of the delegate's state was built from
                        // this one, so reloading a different repo's worktrees would mismatch it.
                        let repo = repo.clone();
                        picker.update(cx, |picker, cx| {
                            WorktreePickerDelegate::reload_worktrees_for(picker, &repo, window, cx);
                        });
                    }
                },
            ));
        }

        subscriptions.push(cx.subscribe(&picker, |_, _, _, cx| {
            cx.emit(DismissEvent);
        }));

        // A popover closes once focus moves elsewhere, though a click on empty
        // space that leaves focus where it was keeps it open.
        if !hosted_as_modal {
            subscriptions.push(
                cx.on_focus_out(&picker.focus_handle(cx), window, |_, _, _, cx| {
                    cx.emit(DismissEvent)
                }),
            );
        }

        Self {
            focus_handle: picker.focus_handle(cx),
            picker,
            _subscriptions: subscriptions,
        }
    }
}

impl Focusable for WorktreePicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for WorktreePicker {}
impl EventEmitter<DismissEvent> for WorktreePicker {}

impl Render for WorktreePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("WorktreePicker")
            .w(rems(34.))
            .elevation_3(cx)
            .child(self.picker.clone())
            .on_action(cx.listener(|this, _: &DeleteWorktree, window, cx| {
                this.picker.update(cx, |picker, cx| {
                    let ix = picker.delegate.selected_index;
                    picker.delegate.delete_worktree(ix, window, cx);
                });
            }))
    }
}

#[derive(Clone)]
enum WorktreeEntry {
    CreateFromCurrentBranch,
    CreateFromDefaultBranch {
        default_branch_name: String,
    },
    Separator,
    Worktree {
        worktree: GitWorktree,
        positions: Vec<usize>,
    },
    CreateNamed {
        name: String,
        from_branch: Option<String>,
        disabled_reason: Option<String>,
    },
}

struct WorktreePickerDelegate {
    matches: Vec<WorktreeEntry>,
    all_worktrees: Vec<GitWorktree>,
    project_worktree_paths: HashSet<PathBuf>,
    selected_index: usize,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focused_dock: Option<DockPosition>,
    current_branch_name: Option<String>,
    default_branch_name: Option<String>,
    has_multiple_repositories: bool,
    focus_handle: FocusHandle,
    show_footer: bool,
    /// Shown in the workspace's modal layer, which floats a close button over the
    /// query row, rather than in a popover.
    hosted_as_modal: bool,
    reload_task: Option<Task<()>>,
    /// A `git worktree list` is out, which the reload button shows as a spinner.
    reloading: bool,
}

impl WorktreePickerDelegate {
    fn build_fixed_entries(&self) -> Vec<WorktreeEntry> {
        let mut entries = Vec::new();

        entries.push(WorktreeEntry::CreateFromCurrentBranch);

        if !self.has_multiple_repositories {
            if let Some(ref default_branch) = self.default_branch_name {
                let is_different = self
                    .current_branch_name
                    .as_ref()
                    .is_none_or(|current| current != default_branch);
                if is_different {
                    entries.push(WorktreeEntry::CreateFromDefaultBranch {
                        default_branch_name: default_branch.clone(),
                    });
                }
            }
        }

        entries
    }

    fn all_repo_worktrees(&self) -> &[GitWorktree] {
        &self.all_worktrees
    }

    /// Re-runs `git worktree list` against whichever repository is active now.
    ///
    /// For a caller that already holds the repository it cares about, use
    /// [`Self::reload_worktrees_for`] instead -- re-resolving would hand it a different repo.
    fn reload_worktrees(
        picker: &mut Picker<Self>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let Some(repository) = picker.delegate.project.read(cx).active_repository(cx) else {
            // Drop any fetch still in flight: with no repository to resolve, a late response
            // would repopulate a list this picker can no longer claim to be showing.
            picker.delegate.reload_task = None;
            picker.delegate.reloading = false;
            return;
        };
        Self::reload_worktrees_for(picker, &repository, window, cx);
    }

    /// Re-runs `git worktree list` on `repository` and hands the result to the picker.
    ///
    /// Associated rather than a `&self` method because every caller reaches it through
    /// `cx.listener` or `Entity::update`, both of which hand out `&mut Picker<Self>` -- and the
    /// task has to be stored back on the delegate.
    fn reload_worktrees_for(
        picker: &mut Picker<Self>,
        repository: &Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let request = repository.update(cx, |repository, _| repository.worktrees());

        // Assigning over the previous task cancels it, so a slower earlier response can never
        // land on top of a newer list.
        picker.delegate.reloading = true;
        cx.notify();
        picker.delegate.reload_task = Some(cx.spawn_in(window, async move |picker, cx| {
            let worktrees = match request.await {
                Ok(Ok(worktrees)) => Some(worktrees),
                Ok(Err(err)) => {
                    log::warn!("WorktreePicker: git worktree list failed: {err}");
                    None
                }
                Err(_) => {
                    log::warn!("WorktreePicker: worktree request was cancelled");
                    None
                }
            };

            // One way out of the task, so the spinner stops however it ends.
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.reloading = false;
                    if let Some(worktrees) = worktrees {
                        picker.delegate.all_worktrees =
                            worktrees.into_iter().filter(|wt| !wt.is_bare).collect();
                    }
                    picker.refresh(window, cx);
                })
                .log_err();
        }));
    }

    fn creation_blocked_reason(&self, cx: &App) -> Option<SharedString> {
        let project = self.project.read(cx);
        if project.is_via_collab() {
            Some(t("Worktree creation is not supported in collaborative projects").into())
        } else if project.repositories(cx).is_empty() {
            Some(t("Requires a Git repository in the project").into())
        } else {
            None
        }
    }

    fn can_delete_worktree(&self, worktree: &GitWorktree) -> bool {
        !worktree.is_main && !self.project_worktree_paths.contains(&worktree.path)
    }

    fn delete_worktree(&self, ix: usize, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry) = self.matches.get(ix) else {
            return;
        };
        let WorktreeEntry::Worktree { worktree, .. } = entry else {
            return;
        };
        if !self.can_delete_worktree(worktree) {
            return;
        }

        let repo = self.project.read(cx).active_repository(cx);
        let Some(repo) = repo else {
            return;
        };
        let path = worktree.path.clone();
        let workspace = self.workspace.clone();

        // The same first line the row itself shows, so the prompt names the
        // checkout the way the reader already recognizes it.
        let main_worktree_path = self
            .all_worktrees
            .iter()
            .find(|wt| wt.is_main)
            .map(|wt| wt.path.clone());
        let display_name = worktree.directory_name(main_worktree_path.as_deref());
        let label = display_name
            .lines()
            .next()
            .unwrap_or(&display_name)
            .to_string();
        let other_live_worktrees: Vec<PathBuf> = self
            .all_worktrees
            .iter()
            .filter(|wt| wt.path != path)
            .map(|wt| wt.path.clone())
            .collect();

        // `try_for_project`, not `for_project`: opening this picker must not
        // bring a session scan into existence just because its Delete action
        // might get pressed. `None` here means an empty plan -- and today's
        // exact prompt, unchanged.
        let session_store = agent_ui::SessionStore::try_for_project(&self.project, cx);
        let index = session_store
            .as_ref()
            .map(|store| store.read(cx).index().clone());
        let plan = checkout_deletion::checkout_session_plan(
            checkout_deletion::SessionsLiveOn::of(self.project.read(cx)),
            index.as_deref(),
            &path,
            &other_live_worktrees,
        );

        let branch = worktree.branch_name().map(str::to_string);
        let worktrees = self.all_worktrees.to_vec();
        let pending = checkout_deletion::PendingDelete {
            repository: repo.clone(),
            project: self.project.clone(),
            path: path.clone(),
            label,
            listed_branch: branch,
            other_live_worktrees,
            plan,
        };

        // Read while `window` is still held synchronously: a `WindowHandle`
        // downcast off `&Window` fails once inside this same window's own
        // async update (see `checkout_deletion::agent_tabs_in`'s doc), so it
        // cannot be deferred into the task below.
        let window_handle = window.window_handle().downcast::<MultiWorkspace>();

        cx.spawn_in(window, async move |picker, cx| {
            let agreed = match pending.ask(cx).await {
                Ok(Some(agreed)) => agreed,
                Ok(None) => return Ok(()),
                Err(error) => {
                    log::error!("Failed to keep the worktree's commits: {error:#}");
                    if let Some(workspace) = workspace.upgrade() {
                        cx.update(|_window, cx| {
                            show_error_toast(workspace, "update-ref", error, cx)
                        })?;
                    }
                    return Ok(());
                }
            };
            let choice = agreed.choice;

            let may_go =
                crate::delete_hook::before_removal(&workspace, &repo, &path, &worktrees, cx).await;
            let result = match may_go {
                Ok(None) => return Ok(()),
                Ok(Some(_removal)) => match pending.make_way(&agreed, cx).await {
                    Ok(()) => {
                        repo.update(cx, |repo, _| repo.remove_worktree(path.clone(), false))
                            .await?
                    }
                    Err(error) => Err(error),
                },
                Err(refusal) => Err(refusal),
            };
            let plan = pending.plan;

            if let Err(error) = result {
                log::error!("Failed to remove worktree: {}", error);

                if let Some(workspace) = workspace.upgrade() {
                    cx.update(|_window, cx| {
                        show_error_toast(
                            workspace,
                            format!("worktree remove {}", path.display()),
                            error,
                            cx,
                        )
                    })?;
                }

                return Ok(());
            }

            // Only once the worktree is gone: git refuses to delete a branch
            // still checked out anywhere, and `-d` keeps one holding commits
            // that are not merged, so nothing here can lose work.
            if choice.delete_branch
                && let checkout_deletion::CheckoutHead::Branch(branch) = agreed.head
            {
                let deleted = repo
                    .update(cx, |repo, _| repo.delete_branch(false, branch.clone()))
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!(mark("the repository went away"))));
                if let Err(error) = deleted
                    && let Some(workspace) = workspace.upgrade()
                {
                    cx.update(|_window, cx| {
                        show_error_toast(workspace, format!("branch -d {branch}"), error, cx)
                    })?;
                }
            }

            if choice.take_sessions {
                let other_reachable_workspaces = match window_handle {
                    Some(handle) => handle
                        .update(cx, |multi_workspace, _window, _cx| {
                            multi_workspace.retained_workspaces().to_vec()
                        })
                        .unwrap_or_default(),
                    None => Vec::new(),
                };

                let tabs = cx
                    .update(|_window, cx| {
                        checkout_deletion::agent_tabs_in(
                            &path,
                            &workspace,
                            &other_reachable_workspaces,
                            cx,
                        )
                    })
                    .unwrap_or_default();

                // See `checkout_menu`: an agent started since the removal and
                // outliving the wait keeps only its sessions.
                let exited = cx.update(|_window, cx| {
                    checkout_deletion::stop_agents_and_wait(&tabs, &plan.targets, cx)
                })?;
                let close =
                    cx.update(|window, cx| checkout_deletion::close_agent_tabs(tabs, window, cx))?;
                close.await;
                let exited = exited.await;

                if let Some(ws) = workspace.upgrade() {
                    if exited {
                        let delete = cx.update(|_window, cx| {
                            agent_ui::execute_session_deletion(&ws, plan.targets, cx)
                        })?;
                        delete.await;
                    } else {
                        cx.update(|_window, cx| agent_ui::notify_checkout_sessions_kept(&ws, cx))?;
                    }
                }

                if let Some(store) = session_store {
                    cx.update(|_window, cx| {
                        store.update(cx, |store, cx| store.refresh(cx));
                    })?;
                }
            }

            picker.update_in(cx, |picker, _window, cx| {
                picker.delegate.matches.retain(|e| {
                    !matches!(e, WorktreeEntry::Worktree { worktree, .. } if worktree.path == path)
                });
                picker.delegate.all_worktrees.retain(|w| w.path != path);
                if picker.delegate.matches.is_empty() {
                    picker.delegate.selected_index = 0;
                } else if picker.delegate.selected_index >= picker.delegate.matches.len() {
                    picker.delegate.selected_index = picker.delegate.matches.len() - 1;
                }
                cx.notify();
            })?;

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn sync_selected_index(&mut self, has_query: bool) {
        if !has_query {
            return;
        }

        if let Some(index) = self
            .matches
            .iter()
            .position(|entry| matches!(entry, WorktreeEntry::Worktree { .. }))
        {
            self.selected_index = index;
        } else if let Some(index) = self
            .matches
            .iter()
            .position(|entry| matches!(entry, WorktreeEntry::CreateNamed { .. }))
        {
            self.selected_index = index;
        } else {
            self.selected_index = 0;
        }
    }
}

impl PickerDelegate for WorktreePickerDelegate {
    type ListItem = AnyElement;

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        t("Select a worktree…").into()
    }

    fn editor_position(&self) -> PickerEditorPosition {
        PickerEditorPosition::Start
    }

    fn reserves_modal_close_button_gutter(&self) -> bool {
        self.hosted_as_modal
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn can_select(&self, ix: usize, _window: &mut Window, _cx: &mut Context<Picker<Self>>) -> bool {
        !matches!(self.matches.get(ix), Some(WorktreeEntry::Separator))
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let repo_worktrees = self.all_repo_worktrees().to_vec();

        let normalized_query = query.replace(' ', "-");
        let main_worktree_path = self
            .all_worktrees
            .iter()
            .find(|wt| wt.is_main)
            .map(|wt| wt.path.clone());
        let has_named_worktree = self.all_worktrees.iter().any(|worktree| {
            worktree.directory_name(main_worktree_path.as_deref()) == normalized_query
        });
        let create_named_disabled_reason: Option<String> = if self.has_multiple_repositories {
            Some(t("Cannot create a named worktree in a project with multiple repositories").into())
        } else if has_named_worktree {
            Some(t("A worktree with this name already exists").into())
        } else {
            None
        };

        let show_default_branch_create = !self.has_multiple_repositories
            && self.default_branch_name.as_ref().is_some_and(|default| {
                self.current_branch_name
                    .as_ref()
                    .is_none_or(|current| current != default)
            });
        let default_branch_name = self.default_branch_name.clone();

        if query.is_empty() {
            let mut matches = self.build_fixed_entries();

            if !repo_worktrees.is_empty() {
                let main_worktree_path = repo_worktrees
                    .iter()
                    .find(|wt| wt.is_main)
                    .map(|wt| wt.path.clone());

                let mut sorted = repo_worktrees;
                let project_paths = &self.project_worktree_paths;

                sorted.sort_by(|a, b| {
                    let a_is_current = project_paths.contains(&a.path);
                    let b_is_current = project_paths.contains(&b.path);
                    b_is_current.cmp(&a_is_current).then_with(|| {
                        a.directory_name(main_worktree_path.as_deref())
                            .cmp(&b.directory_name(main_worktree_path.as_deref()))
                    })
                });

                matches.push(WorktreeEntry::Separator);
                for worktree in sorted {
                    matches.push(WorktreeEntry::Worktree {
                        worktree,
                        positions: Vec::new(),
                    });
                }
            }

            self.matches = matches;
            self.sync_selected_index(false);
            return Task::ready(());
        }

        let main_worktree_path = repo_worktrees
            .iter()
            .find(|wt| wt.is_main)
            .map(|wt| wt.path.clone());
        let candidates: Vec<_> = repo_worktrees
            .iter()
            .enumerate()
            .map(|(ix, worktree)| {
                StringMatchCandidate::new(
                    ix,
                    &worktree.directory_name(main_worktree_path.as_deref()),
                )
            })
            .collect();

        let executor = cx.background_executor().clone();

        let task = cx.background_executor().spawn(async move {
            fuzzy::match_strings(
                &candidates,
                &query,
                true,
                true,
                10000,
                &Default::default(),
                executor,
            )
            .await
        });

        let repo_worktrees_clone = repo_worktrees;
        cx.spawn_in(window, async move |picker, cx| {
            let fuzzy_matches = task.await;

            picker
                .update_in(cx, |picker, _window, cx| {
                    let mut new_matches: Vec<WorktreeEntry> = Vec::new();

                    for candidate in &fuzzy_matches {
                        new_matches.push(WorktreeEntry::Worktree {
                            worktree: repo_worktrees_clone[candidate.candidate_id].clone(),
                            positions: candidate.positions.clone(),
                        });
                    }

                    if !new_matches.is_empty() {
                        new_matches.push(WorktreeEntry::Separator);
                    }
                    new_matches.push(WorktreeEntry::CreateNamed {
                        name: normalized_query.clone(),
                        from_branch: None,
                        disabled_reason: create_named_disabled_reason.clone(),
                    });
                    if show_default_branch_create {
                        if let Some(ref default_branch) = default_branch_name {
                            new_matches.push(WorktreeEntry::CreateNamed {
                                name: normalized_query.clone(),
                                from_branch: Some(default_branch.clone()),
                                disabled_reason: create_named_disabled_reason.clone(),
                            });
                        }
                    }

                    picker.delegate.matches = new_matches;
                    picker.delegate.sync_selected_index(true);

                    cx.notify();
                })
                .log_err();
        })
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry) = self.matches.get(self.selected_index) else {
            return;
        };

        match entry {
            WorktreeEntry::Separator => return,
            WorktreeEntry::CreateFromCurrentBranch => {
                if self.creation_blocked_reason(cx).is_some() {
                    return;
                }
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        crate::worktree_service::handle_create_worktree(
                            workspace,
                            &CreateWorktree {
                                worktree_name: None,
                                branch_target: NewWorktreeBranchTarget::CurrentBranch,
                                agent: None,
                                terminal: false,
                                location: None,
                                issue: None,
                                repositories: None,
                            },
                            window,
                            self.focused_dock,
                            cx,
                        );
                    });
                }
            }
            WorktreeEntry::CreateFromDefaultBranch {
                default_branch_name,
            } => {
                if self.creation_blocked_reason(cx).is_some() {
                    return;
                }
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        crate::worktree_service::handle_create_worktree(
                            workspace,
                            &CreateWorktree {
                                worktree_name: None,
                                branch_target: NewWorktreeBranchTarget::ExistingBranch {
                                    name: default_branch_name.clone(),
                                },
                                agent: None,
                                terminal: false,
                                location: None,
                                issue: None,
                                repositories: None,
                            },
                            window,
                            self.focused_dock,
                            cx,
                        );
                    });
                }
            }
            WorktreeEntry::Worktree { worktree, .. } => {
                let is_current = self.project_worktree_paths.contains(&worktree.path);

                if !is_current {
                    if secondary {
                        window.dispatch_action(
                            Box::new(OpenWorktreeInNewWindow {
                                path: worktree.path.clone(),
                            }),
                            cx,
                        );
                    } else {
                        let main_worktree_path = self
                            .all_worktrees
                            .iter()
                            .find(|wt| wt.is_main)
                            .map(|wt| wt.path.as_path());
                        if let Some(workspace) = self.workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                crate::worktree_service::handle_switch_worktree(
                                    workspace,
                                    &SwitchWorktree {
                                        path: worktree.path.clone(),
                                        display_name: worktree.directory_name(main_worktree_path),
                                        agent: None,
                                    },
                                    window,
                                    self.focused_dock,
                                    cx,
                                );
                            });
                        }
                    }
                }
            }
            WorktreeEntry::CreateNamed {
                name,
                from_branch,
                disabled_reason: None,
            } => {
                // A name the person typed becomes a branch of that name, the
                // way the branch panel's form has always treated it. It used to
                // become a detached checkout instead -- the worktree appeared,
                // looked right, and had nowhere to commit, which is precisely
                // the state parallel feature work cannot use.
                let branch_target = NewWorktreeBranchTarget::NewBranch {
                    name: name.clone(),
                    base: from_branch.clone(),
                };
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        crate::worktree_service::handle_create_worktree(
                            workspace,
                            &CreateWorktree {
                                worktree_name: Some(name.clone()),
                                branch_target,
                                agent: None,
                                terminal: false,
                                location: None,
                                issue: None,
                                repositories: None,
                            },
                            window,
                            self.focused_dock,
                            cx,
                        );
                    });
                }
            }
            WorktreeEntry::CreateNamed {
                disabled_reason: Some(_),
                ..
            } => {
                return;
            }
        }

        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let entry = self.matches.get(ix)?;

        match entry {
            WorktreeEntry::Separator => Some(
                div()
                    .py(DynamicSpacing::Base04.rems(cx))
                    .child(Divider::horizontal())
                    .into_any_element(),
            ),
            WorktreeEntry::CreateFromCurrentBranch => {
                let branch_label = if self.has_multiple_repositories {
                    t("current branches").to_string()
                } else {
                    self.current_branch_name
                        .clone()
                        .unwrap_or_else(|| "HEAD".to_string())
                };

                let label = tr!(
                    "Create new worktree based on {branch}",
                    branch = branch_label
                );

                let item = create_new_list_item(
                    "create-from-current".to_string().into(),
                    label.into(),
                    self.creation_blocked_reason(cx),
                    selected,
                );

                Some(item.into_any_element())
            }
            WorktreeEntry::CreateFromDefaultBranch {
                default_branch_name,
            } => {
                let label = tr!(
                    "Create new worktree based on {branch}",
                    branch = default_branch_name
                );

                let item = create_new_list_item(
                    "create-from-main".to_string().into(),
                    label.into(),
                    self.creation_blocked_reason(cx),
                    selected,
                );

                Some(item.into_any_element())
            }
            WorktreeEntry::Worktree {
                worktree,
                positions,
            } => {
                let main_worktree_path = self
                    .all_worktrees
                    .iter()
                    .find(|wt| wt.is_main)
                    .map(|wt| wt.path.as_path());
                let display_name = worktree.directory_name(main_worktree_path);
                let first_line = display_name.lines().next().unwrap_or(&display_name);
                let positions: Vec<_> = positions
                    .iter()
                    .copied()
                    .filter(|&pos| pos < first_line.len())
                    .collect();
                let path = worktree.path.compact().to_string_lossy().to_string();
                let sha = worktree.sha.chars().take(7).collect::<String>();

                let is_current = self.project_worktree_paths.contains(&worktree.path);
                let can_delete = self.can_delete_worktree(worktree);

                let entry_icon = if is_current {
                    IconName::Check
                } else {
                    IconName::GitWorktree
                };

                Some(
                    ListItem::new(SharedString::from(format!("worktree-{ix}")))
                        .inset(true)
                        .spacing(ListItemSpacing::Sparse)
                        .toggle_state(selected)
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2p5()
                                .child(
                                    Icon::new(entry_icon)
                                        .color(if is_current {
                                            Color::Accent
                                        } else {
                                            Color::Muted
                                        })
                                        .size(IconSize::Small),
                                )
                                .child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .child(
                                            HighlightedLabel::new(first_line.to_owned(), positions)
                                                .truncate(),
                                        )
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .min_w_0()
                                                .gap_1p5()
                                                .when_some(
                                                    worktree.branch_name().map(|b| b.to_string()),
                                                    |this, branch| {
                                                        this.child(
                                                            Label::new(branch)
                                                                .size(LabelSize::Small)
                                                                .color(Color::Muted),
                                                        )
                                                        .child(
                                                            Label::new("\u{2022}")
                                                                .alpha(0.5)
                                                                .color(Color::Muted)
                                                                .size(LabelSize::Small),
                                                        )
                                                    },
                                                )
                                                .when(!sha.is_empty(), |this| {
                                                    this.child(
                                                        Label::new(sha)
                                                            .size(LabelSize::Small)
                                                            .color(Color::Muted),
                                                    )
                                                    .child(
                                                        Label::new("\u{2022}")
                                                            .alpha(0.5)
                                                            .color(Color::Muted)
                                                            .size(LabelSize::Small),
                                                    )
                                                })
                                                .child(
                                                    Label::new(path)
                                                        .truncate_start()
                                                        .color(Color::Muted)
                                                        .size(LabelSize::Small)
                                                        .flex_1(),
                                                ),
                                        ),
                                ),
                        )
                        .when(!is_current, |this| {
                            let open_in_new_window_button =
                                IconButton::new(("open-new-window", ix), IconName::ArrowUpRight)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text(t("Open in New Window")))
                                    .on_click(cx.listener(move |picker, _, window, cx| {
                                        let Some(entry) = picker.delegate.matches.get(ix) else {
                                            return;
                                        };
                                        if let WorktreeEntry::Worktree { worktree, .. } = entry {
                                            window.dispatch_action(
                                                Box::new(OpenWorktreeInNewWindow {
                                                    path: worktree.path.clone(),
                                                }),
                                                cx,
                                            );
                                            cx.emit(DismissEvent);
                                        }
                                    }));

                            let focus_handle_delete = self.focus_handle.clone();
                            let delete_button =
                                IconButton::new(("delete-worktree", ix), IconName::Trash)
                                    .icon_size(IconSize::Small)
                                    .tooltip(move |_, cx| {
                                        Tooltip::for_action_in(
                                            t("Delete Worktree"),
                                            &DeleteWorktree,
                                            &focus_handle_delete,
                                            cx,
                                        )
                                    })
                                    .on_click(cx.listener(move |picker, _, window, cx| {
                                        picker.delegate.delete_worktree(ix, window, cx);
                                    }));

                            this.end_slot(
                                h_flex()
                                    .gap_0p5()
                                    .child(open_in_new_window_button)
                                    .when(can_delete, |this| this.child(delete_button)),
                            )
                            .show_end_slot_on_hover()
                        })
                        .into_any_element(),
                )
            }
            WorktreeEntry::CreateNamed {
                name,
                from_branch,
                disabled_reason,
            } => {
                let branch_label = from_branch
                    .as_deref()
                    .unwrap_or(self.current_branch_name.as_deref().unwrap_or("HEAD"));
                let label = tr!(
                    "Create \"{name}\" based on {branch}",
                    name,
                    branch = branch_label
                );
                let element_id = match from_branch {
                    Some(branch) => format!("create-named-from-{branch}"),
                    None => "create-named-from-current".to_string(),
                };

                let item = create_new_list_item(
                    element_id.into(),
                    label.into(),
                    disabled_reason.clone().map(SharedString::from),
                    selected,
                );

                Some(item.into_any_element())
            }
        }
    }

    fn render_editor(
        &self,
        editor: &Arc<dyn ErasedEditor>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Div {
        let editor_position = self.editor_position();
        v_flex()
            .when(editor_position == PickerEditorPosition::End, |this| {
                this.child(Divider::horizontal())
            })
            .child(
                h_flex()
                    .overflow_hidden()
                    .flex_none()
                    .h_9()
                    .pl_2p5()
                    .pr_1()
                    .when(self.reserves_modal_close_button_gutter(), |this| {
                        this.pr(rems_from_px(workspace::MODAL_CLOSE_BUTTON_GUTTER.as_f32()))
                    })
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .child(editor.render(window, cx)),
                    )
                    .child(
                        IconButton::new("worktree-reload", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .loading(self.reloading)
                            .tooltip(Tooltip::text(t("Reload the worktree list")))
                            .on_click(cx.listener(|picker, _, window, cx| {
                                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
                            })),
                    ),
            )
            .when(editor_position == PickerEditorPosition::Start, |this| {
                this.child(Divider::horizontal())
            })
    }

    fn render_footer(&self, _: &mut Window, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        if !self.show_footer {
            return None;
        }

        let focus_handle = self.focus_handle.clone();
        let selected_entry = self.matches.get(self.selected_index);

        let is_creating = selected_entry.is_some_and(|e| {
            matches!(
                e,
                WorktreeEntry::CreateFromCurrentBranch
                    | WorktreeEntry::CreateFromDefaultBranch { .. }
                    | WorktreeEntry::CreateNamed { .. }
            )
        });

        let is_existing_worktree =
            selected_entry.is_some_and(|e| matches!(e, WorktreeEntry::Worktree { .. }));

        let can_delete = selected_entry.is_some_and(|e| {
            matches!(e, WorktreeEntry::Worktree { worktree, .. } if self.can_delete_worktree(worktree))
        });

        let is_current = selected_entry.is_some_and(|e| {
            matches!(e, WorktreeEntry::Worktree { worktree, .. } if self.project_worktree_paths.contains(&worktree.path))
        });

        let footer = h_flex()
            .w_full()
            .p_1p5()
            .gap_0p5()
            .justify_end()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant);

        if is_creating {
            Some(
                footer
                    .child(
                        Button::new("create-worktree", t("Create"))
                            .key_binding(
                                KeyBinding::for_action_in(&menu::Confirm, &focus_handle, cx)
                                    .map(|kb| kb.size(rems_from_px(12.))),
                            )
                            .on_click(|_, window, cx| {
                                window.dispatch_action(menu::Confirm.boxed_clone(), cx)
                            }),
                    )
                    .into_any(),
            )
        } else if is_existing_worktree {
            Some(
                footer
                    .when(can_delete, |this| {
                        let focus_handle = focus_handle.clone();
                        this.child(
                            Button::new("delete-worktree", t("Delete"))
                                .key_binding(
                                    KeyBinding::for_action_in(&DeleteWorktree, &focus_handle, cx)
                                        .map(|kb| kb.size(rems_from_px(12.))),
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(DeleteWorktree.boxed_clone(), cx)
                                }),
                        )
                    })
                    .when(!is_current, |this| {
                        let focus_handle = focus_handle.clone();
                        this.child(
                            Button::new("open-in-new-window", t("Open in New Window"))
                                .key_binding(
                                    KeyBinding::for_action_in(
                                        &menu::SecondaryConfirm,
                                        &focus_handle,
                                        cx,
                                    )
                                    .map(|kb| kb.size(rems_from_px(12.))),
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(menu::SecondaryConfirm.boxed_clone(), cx)
                                }),
                        )
                    })
                    .child(
                        Button::new("open-worktree", t("Open"))
                            .key_binding(
                                KeyBinding::for_action_in(&menu::Confirm, &focus_handle, cx)
                                    .map(|kb| kb.size(rems_from_px(12.))),
                            )
                            .on_click(|_, window, cx| {
                                window.dispatch_action(menu::Confirm.boxed_clone(), cx)
                            }),
                    )
                    .into_any(),
            )
        } else {
            None
        }
    }
}

fn create_new_list_item(
    id: SharedString,
    label: SharedString,
    disabled_tooltip: Option<SharedString>,
    selected: bool,
) -> AnyElement {
    let is_disabled = disabled_tooltip.is_some();

    ListItem::new(id)
        .inset(true)
        .spacing(ListItemSpacing::Sparse)
        .toggle_state(selected)
        .child(
            h_flex()
                .w_full()
                .gap_2p5()
                .child(
                    Icon::new(IconName::Plus)
                        .map(|this| {
                            if is_disabled {
                                this.color(Color::Disabled)
                            } else {
                                this.color(Color::Muted)
                            }
                        })
                        .size(IconSize::Small),
                )
                .child(Label::new(label).when(is_disabled, |this| this.color(Color::Disabled))),
        )
        .when_some(disabled_tooltip, |this, reason| {
            this.tooltip(Tooltip::text(reason))
        })
        .into_any_element()
}

pub async fn open_remote_worktree(
    connection_options: remote::RemoteConnectionOptions,
    paths: Vec<PathBuf>,
    app_state: Arc<workspace::AppState>,
    workspace: gpui::WeakEntity<Workspace>,
    cx: &mut gpui::AsyncWindowContext,
) -> anyhow::Result<()> {
    let connect_task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |window, cx| {
            remote_connection::RemoteConnectionModal::new(
                &connection_options,
                Vec::new(),
                window,
                cx,
            )
        });

        let prompt = workspace
            .active_modal::<remote_connection::RemoteConnectionModal>(cx)
            .expect("Modal just created")
            .read(cx)
            .prompt
            .clone();

        remote_connection::connect(
            remote::remote_client::ConnectionIdentifier::setup(),
            connection_options.clone(),
            prompt,
            window,
            cx,
        )
        .prompt_err(t("Failed to connect"), window, cx, |_, _, _| None)
    })?;

    let session = connect_task.await;

    workspace
        .update_in(cx, |workspace, _window, cx| {
            if let Some(prompt) =
                workspace.active_modal::<remote_connection::RemoteConnectionModal>(cx)
            {
                prompt.update(cx, |prompt, cx| prompt.finished(cx))
            }
        })
        .ok();

    let Some(Some(session)) = session else {
        return Ok(());
    };

    let new_project = cx.update(|_, cx| {
        project::Project::remote(
            session,
            app_state.client.clone(),
            app_state.node_runtime.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            true,
            cx,
        )
    })?;

    let workspace_position = cx
        .update(|_, cx| {
            workspace::remote_workspace_position_from_db(connection_options.clone(), &paths, cx)
        })?
        .await
        .context("fetching workspace position from db")?;

    let mut options =
        cx.update(|_, cx| (app_state.build_window_options)(workspace_position.display, cx))?;
    options.window_bounds = workspace_position.window_bounds;

    let new_window = cx.open_window(options, |window, cx| {
        let workspace = cx.new(|cx| {
            let mut workspace =
                Workspace::new(None, new_project.clone(), app_state.clone(), window, cx);
            workspace.centered_layout = workspace_position.centered_layout;
            workspace
        });
        cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
    })?;

    workspace::open_remote_project_with_existing_connection(
        connection_options,
        new_project,
        paths,
        app_state,
        new_window,
        None,
        None,
        cx,
    )
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;
    use crate::branch_panel::checkout_deletion::fakes::live_agent_in;
    use gpui::{AnyView, TestAppContext, VisualTestContext};
    use project::FakeFs;
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;
    use workspace::MultiWorkspace;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    /// A window holding a popover next to somewhere else focus can go.
    struct PopoverHost {
        popover: AnyView,
        elsewhere: FocusHandle,
    }

    impl Render for PopoverHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .child(self.popover.clone())
                .child(div().debug_selector(|| "empty-space".into()).size_20())
                .child(div().track_focus(&self.elsewhere).size_20())
        }
    }

    /// Opens the popover `build` makes, clicks empty space, then moves focus
    /// away, and reports whether it dismissed after each.
    async fn popover_dismissals<V: EventEmitter<DismissEvent> + Focusable + Render>(
        cx: &mut TestAppContext,
        build: impl FnOnce(Entity<Project>, &mut Window, &mut App) -> Entity<V>,
        between: impl FnOnce(&Entity<V>, &mut VisualTestContext),
    ) -> (bool, bool) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), json!({ ".git": {}, "file.txt": "" }))
            .await;
        let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
        let (host, cx) = cx.add_window_view(|window, cx| PopoverHost {
            popover: build(project, window, cx).into(),
            elsewhere: cx.focus_handle(),
        });
        let popover = host.read_with(cx, |host, _| host.popover.clone().downcast::<V>().ok());
        let popover = popover.expect("the host holds the popover");
        let dismissed = Rc::new(Cell::new(false));
        let _subscription = cx.update(|window, cx| {
            // The way the popover menu opens it, in a window in front.
            window.activate_window();
            popover.focus_handle(cx).focus(window, cx);
            let dismissed = dismissed.clone();
            cx.subscribe(&popover, move |_, _: &DismissEvent, _| dismissed.set(true))
        });
        cx.run_until_parked();
        assert!(
            popover.update_in(cx, |popover, window, cx| popover
                .focus_handle(cx)
                .contains_focused(window, cx)),
            "the popover opens focused"
        );

        let empty_space = cx
            .debug_bounds("empty-space")
            .expect("empty space is drawn");
        cx.simulate_click(empty_space.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        between(&popover, cx);
        cx.run_until_parked();
        let after_click = dismissed.get();

        host.update_in(cx, |host, window, cx| window.focus(&host.elsewhere, cx));
        cx.run_until_parked();
        (after_click, dismissed.get())
    }

    #[gpui::test]
    async fn the_worktree_popover_closes_only_when_focus_leaves(cx: &mut TestAppContext) {
        let (after_click, after_focus_left) = popover_dismissals(
            cx,
            |project, window, cx| {
                cx.new(|cx| WorktreePicker::new(project, WeakEntity::new_invalid(), window, cx))
            },
            |popover, cx| {
                popover.read_with(cx, |popover, cx| {
                    assert!(
                        !popover
                            .picker
                            .read(cx)
                            .delegate
                            .reserves_modal_close_button_gutter(),
                        "no modal close button floats over a popover's query row"
                    );
                });
            },
        )
        .await;
        assert!(!after_click, "a click on empty space keeps it open");
        assert!(after_focus_left, "moving focus elsewhere closes it");
    }

    #[gpui::test]
    async fn the_git_popover_closes_only_when_focus_leaves_it_not_its_tabs(
        cx: &mut TestAppContext,
    ) {
        let (after_click_and_tab_switch, after_focus_left) = popover_dismissals(
            cx,
            |_, window, cx| {
                crate::git_picker::popover(
                    WeakEntity::new_invalid(),
                    None,
                    crate::git_picker::GitPickerTab::Branches,
                    rems(34.),
                    window,
                    cx,
                )
            },
            |popover, cx| {
                popover.update_in(cx, |_, window, cx| {
                    window.dispatch_action(crate::git_picker::ActivateStashTab.boxed_clone(), cx)
                });
            },
        )
        .await;
        assert!(
            !after_click_and_tab_switch,
            "a click on empty space or a switch of tabs keeps it open"
        );
        assert!(after_focus_left, "moving focus elsewhere closes it");
    }

    #[gpui::test]
    async fn the_branch_popover_closes_only_when_focus_leaves(cx: &mut TestAppContext) {
        let (after_click, after_focus_left) = popover_dismissals(
            cx,
            |_, window, cx| {
                crate::branch_picker::popover(WeakEntity::new_invalid(), false, None, window, cx)
            },
            |popover, cx| {
                popover.read_with(cx, |popover, cx| {
                    assert!(
                        !popover
                            .picker
                            .read(cx)
                            .delegate
                            .reserves_modal_close_button_gutter(),
                        "no modal close button floats over a popover's query row"
                    );
                });
            },
        )
        .await;
        assert!(!after_click, "a click on empty space keeps it open");
        assert!(after_focus_left, "moving focus elsewhere closes it");
    }

    /// A `FakeFs`-backed repo with one main worktree, plus an open modal worktree picker.
    async fn init_picker_test(
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<Project>,
        Entity<WorktreePicker>,
        VisualTestContext,
    ) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/dir"),
            json!({
                ".git": {},
                "file.txt": "contents",
            }),
        )
        .await;
        fs.set_head_for_repo(
            path!("/dir/.git").as_ref(),
            &[("file.txt", "contents".to_string())],
            "deadbeef",
        );

        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let multi_workspace =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let mut visual_cx = VisualTestContext::from_window(*multi_workspace, cx);
        let workspace = multi_workspace
            .update(&mut visual_cx, |multi_workspace, _, _| {
                multi_workspace.workspace().clone()
            })
            .unwrap();

        let worktree_picker = workspace.update_in(&mut visual_cx, |workspace, window, cx| {
            let weak_workspace = workspace.weak_handle();
            cx.new(|cx| {
                WorktreePicker::new_modal(project.clone(), weak_workspace, None, window, cx)
            })
        });
        visual_cx.run_until_parked();

        (fs, project, worktree_picker, visual_cx)
    }

    /// Writes the admin entry `git worktree add` would leave behind, which is all
    /// `FakeGitRepository::worktrees` reads to report a worktree.
    async fn add_worktree_admin_entry(fs: &Arc<FakeFs>, name: &str) {
        fs.insert_tree(
            format!("{}/{name}", path!("/dir/.git/worktrees")),
            json!({
                "HEAD": format!("ref: refs/heads/{name}"),
                "gitdir": format!("{}/{name}/.git", path!("/wt")),
            }),
        )
        .await;
    }

    fn worktree_ref_names(
        worktree_picker: &Entity<WorktreePicker>,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        worktree_picker.read_with(cx, |worktree_picker, cx| {
            worktree_picker
                .picker
                .read(cx)
                .delegate
                .all_worktrees
                .iter()
                .map(|worktree| worktree.ref_name.as_ref().map(ToString::to_string))
                .map(|ref_name| ref_name.unwrap_or_default())
                .collect()
        })
    }

    /// Exercises the whole shared reload path -- the repository resolved from `self.project`, the
    /// real `git worktree list` job, the `is_bare` filter and the assignment -- by adding a
    /// worktree that did not exist when the picker opened. `FakeGitRepository::worktrees` reads
    /// `.git/worktrees/*` on every call, so the second reload genuinely sees a different repo.
    #[gpui::test]
    async fn test_reload_picks_up_a_worktree_added_since_the_picker_opened(
        cx: &mut TestAppContext,
    ) {
        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;

        assert_eq!(
            worktree_ref_names(&worktree_picker, cx),
            vec!["refs/heads/main"],
            "only the main worktree exists yet"
        );

        add_worktree_admin_entry(&fs, "wt-a").await;

        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();

        assert_eq!(
            worktree_ref_names(&worktree_picker, cx),
            vec!["refs/heads/main", "refs/heads/wt-a"],
            "the reload should have picked up wt-a"
        );
    }

    /// The reload button spins while the list is being read, and stops once it
    /// has been, so a press is seen to have done something.
    #[gpui::test]
    async fn the_reload_button_spins_while_the_list_is_read(cx: &mut TestAppContext) {
        let (_fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        let reloading = |worktree_picker: &Entity<WorktreePicker>, cx: &mut VisualTestContext| {
            worktree_picker.read_with(cx, |worktree_picker, cx| {
                worktree_picker.picker.read(cx).delegate.reloading
            })
        };

        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        assert!(
            reloading(&worktree_picker, cx),
            "spinning while the list is read"
        );

        cx.run_until_parked();
        assert!(
            !reloading(&worktree_picker, cx),
            "and stops once it has been"
        );
    }

    /// The subscription goes through the same shared fetch as the button, but keeps the repository
    /// it subscribed to. This is the "a worktree created elsewhere shows up in an open picker"
    /// behaviour.
    #[gpui::test]
    async fn test_a_worktree_list_change_event_reloads_an_open_picker(cx: &mut TestAppContext) {
        let (fs, project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;

        add_worktree_admin_entry(&fs, "wt-b").await;

        let repository = project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("the fake project has a repository");
        repository.update(cx, |_, cx| {
            cx.emit(RepositoryEvent::GitWorktreeListChanged);
        });
        cx.run_until_parked();

        assert_eq!(
            worktree_ref_names(&worktree_picker, cx),
            vec!["refs/heads/main", "refs/heads/wt-b"],
            "the change event should have reloaded the picker"
        );
    }

    /// A project with no git repository at all: the reload has nothing to resolve and must simply
    /// do nothing. Guards the early return that also drops any in-flight fetch.
    #[gpui::test]
    async fn test_reload_is_a_no_op_without_a_repository(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), json!({ "file.txt": "contents" }))
            .await;
        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let multi_workspace =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let cx = &mut VisualTestContext::from_window(*multi_workspace, cx);
        let workspace = multi_workspace
            .update(cx, |multi_workspace, _, _| {
                multi_workspace.workspace().clone()
            })
            .unwrap();

        let worktree_picker = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = workspace.weak_handle();
            cx.new(|cx| {
                WorktreePicker::new_modal(project.clone(), weak_workspace, None, window, cx)
            })
        });
        cx.run_until_parked();

        assert!(
            project
                .read_with(cx, |project, cx| project.active_repository(cx))
                .is_none(),
            "this project is meant to have no repository"
        );

        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();

        assert!(
            worktree_ref_names(&worktree_picker, cx).is_empty(),
            "nothing to list without a repository"
        );
    }

    /// The path `add_worktree_admin_entry` writes an admin entry for:
    /// `FakeGitRepository::worktrees` derives the checkout's path from the
    /// admin entry's `gitdir` file, which this mirrors exactly.
    fn added_worktree_path(name: &str) -> PathBuf {
        PathBuf::from(format!("{}/{name}", path!("/wt")))
    }

    /// The `matches` index of the row for `path`, the same lookup the
    /// keyboard shortcut and the row's own delete button both make before
    /// calling `delete_worktree`.
    fn worktree_match_index(
        worktree_picker: &Entity<WorktreePicker>,
        path: &std::path::Path,
        cx: &mut VisualTestContext,
    ) -> usize {
        worktree_picker
            .read_with(cx, |worktree_picker, cx| {
                worktree_picker.picker.read(cx).delegate.matches.iter().position(|entry| {
                    matches!(entry, WorktreeEntry::Worktree { worktree, .. } if worktree.path == path)
                })
            })
            .expect("the added worktree should have its own row in matches")
    }

    /// Before this, `delete_worktree` called `remove_worktree` straight from
    /// the keypress -- the picker was the one path in this codebase that
    /// deleted a checkout with no confirmation at all. This proves the gate
    /// now exists: the removal must not have started, and a prompt must be
    /// waiting for an answer.
    #[gpui::test]
    async fn deleting_from_the_picker_asks_first(cx: &mut TestAppContext) {
        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_admin_entry(&fs, "wt-a").await;
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();

        let path = added_worktree_path("wt-a");
        let ix = worktree_match_index(&worktree_picker, &path, cx);
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                picker.delegate.delete_worktree(ix, window, cx);
            });
        });
        cx.run_until_parked();

        assert!(
            cx.has_pending_prompt(),
            "the picker must ask before it removes anything"
        );
        assert_eq!(
            worktree_ref_names(&worktree_picker, cx),
            vec!["refs/heads/main", "refs/heads/wt-a"],
            "an unanswered prompt must not have removed the worktree yet"
        );
    }

    /// A click taken back must leave both halves of the plan untouched: the
    /// worktree stays listed, and -- since `try_global` never brought a
    /// session store into existence for this picker -- nothing was ever in
    /// scope to take in the first place.
    #[gpui::test]
    async fn cancelling_in_the_picker_removes_nothing(cx: &mut TestAppContext) {
        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_admin_entry(&fs, "wt-a").await;
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();

        let path = added_worktree_path("wt-a");
        let ix = worktree_match_index(&worktree_picker, &path, cx);
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                picker.delegate.delete_worktree(ix, window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();

        assert_eq!(
            worktree_ref_names(&worktree_picker, cx),
            vec!["refs/heads/main", "refs/heads/wt-a"],
            "cancelling must leave the worktree exactly as it was"
        );
        assert!(
            cx.update(|_, cx| agent_ui::SessionStore::try_global(cx).is_none()),
            "opening and cancelling from this picker must never have created a session store"
        );
    }

    /// Two doors onto the same act read the same sentence: this reads what
    /// the picker actually put in front of the user and checks it against
    /// `checkout_deletion::confirm_detail` computed directly, rather than any
    /// wording of the picker's own. An empty plan is `checkout_deletion`'s
    /// own byte-for-byte copy of the branch panel's sentence (see its
    /// `a_worktree_with_no_sessions_keeps_todays_prompt_exactly`), so
    /// matching it here is matching the branch panel's door too.
    #[gpui::test]
    async fn the_picker_and_the_panel_show_the_same_words(cx: &mut TestAppContext) {
        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_admin_entry(&fs, "wt-a").await;
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();

        let path = added_worktree_path("wt-a");
        let ix = worktree_match_index(&worktree_picker, &path, cx);
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                picker.delegate.delete_worktree(ix, window, cx);
            });
        });
        cx.run_until_parked();

        let (message, detail) = cx.pending_prompt().expect("a prompt must be pending");
        assert_eq!(message, "Delete this worktree?");

        let empty_plan = agent_ui::DeleteAll {
            targets: Vec::new(),
            total_bytes: 0,
        };
        let head = checkout_deletion::CheckoutHead::Branch("wt-a".to_string());
        let expected = checkout_deletion::confirm_detail("wt-a", &path, &head, &empty_plan, 0);
        assert_eq!(detail, expected);

        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
    }

    /// A worktree on `wt-a`, registered the way `git worktree add -b wt-a`
    /// leaves it: an admin entry, a checkout whose `.git` file points back,
    /// and the branch itself.
    async fn add_worktree_on_its_own_branch(fs: &Arc<FakeFs>) {
        fs.insert_branches(path!("/dir/.git").as_ref(), &["main", "wt-a"]);
        fs.add_linked_worktree_for_repo(
            path!("/dir/.git").as_ref(),
            false,
            git::repository::Worktree {
                path: added_worktree_path("wt-a"),
                ref_name: Some("refs/heads/wt-a".into()),
                sha: "deadbeef".into(),
                is_main: false,
                is_bare: false,
                is_prunable: false,
            },
        )
        .await;
    }

    fn branches(fs: &Arc<FakeFs>) -> Vec<String> {
        let mut branches = fs
            .with_git_state(path!("/dir/.git").as_ref(), false, |state| {
                state.branches.iter().cloned().collect::<Vec<_>>()
            })
            .expect("the repository has git state");
        branches.sort();
        branches
    }

    /// What goes wrong between the prompt and the answer.
    enum Mishap {
        None,
        /// The worktree's admin entry and `.git` file vanish, so git cannot
        /// find it to remove.
        RemovalFails,
        /// The branch is checked out in the main repository, so `-d` refuses.
        BranchRefused,
    }

    async fn delete_wt_a_answering(answer: &str, cx: &mut TestAppContext) -> Vec<String> {
        delete_wt_a_answering_after(answer, Mishap::None, cx).await
    }

    async fn delete_wt_a_answering_after(
        answer: &str,
        mishap: Mishap,
        cx: &mut TestAppContext,
    ) -> Vec<String> {
        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_on_its_own_branch(&fs).await;
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();

        let path = added_worktree_path("wt-a");
        let ix = worktree_match_index(&worktree_picker, &path, cx);
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                picker.delegate.delete_worktree(ix, window, cx);
            });
        });
        cx.run_until_parked();
        match mishap {
            Mishap::None => {}
            Mishap::RemovalFails => {
                fs::Fs::remove_dir(
                    fs.as_ref(),
                    path!("/dir/.git/worktrees/wt-a").as_ref(),
                    fs::RemoveOptions {
                        recursive: true,
                        ignore_if_not_exists: false,
                    },
                )
                .await
                .expect("the admin entry exists");
                fs::Fs::remove_file(
                    fs.as_ref(),
                    &path.join(".git"),
                    fs::RemoveOptions {
                        recursive: false,
                        ignore_if_not_exists: false,
                    },
                )
                .await
                .expect("the checkout's .git file exists");
            }
            Mishap::BranchRefused => {
                fs.with_git_state(path!("/dir/.git").as_ref(), false, |state| {
                    state.current_branch_name = Some("wt-a".into());
                })
                .expect("the repository has git state");
            }
        }
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();

        if !matches!(mishap, Mishap::RemovalFails) {
            assert!(
                !fs::Fs::is_dir(fs.as_ref(), &path).await,
                "the worktree itself is removed"
            );
        }
        branches(&fs)
    }

    /// Opens the delete question for the `wt-a` of `add_worktree_on_its_own_branch`.
    fn ask_to_delete_wt_a(
        worktree_picker: &Entity<WorktreePicker>,
        cx: &mut VisualTestContext,
    ) -> String {
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();
        let ix = worktree_match_index(worktree_picker, &added_worktree_path("wt-a"), cx);
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                picker.delegate.delete_worktree(ix, window, cx);
            });
        });
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("the delete must prompt");
        detail
    }

    async fn the_picker_stops_the_agent_before_the_removal(
        button: &str,
        with_sessions: bool,
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
        let (fs, project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_on_its_own_branch(&fs).await;
        let path = added_worktree_path("wt-a");
        if with_sessions {
            let store = cx.update(|_, cx| agent_ui::SessionStore::for_project(&project, cx));
            cx.run_until_parked();
            store.update(cx, |store, cx| {
                store.set_index_for_test(
                    vec![agent_sessions::SessionSummary {
                        id: "inside".into(),
                        agent: agent_sessions::AgentKind::Claude,
                        title: "inside".to_string(),
                        preview: String::new(),
                        preview_speaker: None,
                        log_path: Some(path.join("inside.jsonl")),
                        cwd: path.clone(),
                        branch: None,
                        model: None,
                        updated_at: std::time::SystemTime::UNIX_EPOCH,
                        log_bytes: 1024,
                    }],
                    cx,
                );
            });
            cx.run_until_parked();
        }
        let mut agent = live_agent_in(fs.clone(), &path, cx).await;

        let detail = ask_to_delete_wt_a(&worktree_picker, cx);
        assert!(
            detail.contains("Any agent still running in this worktree will be stopped first."),
            "{detail}"
        );
        cx.simulate_prompt_answer(button);
        cx.run_until_parked();
        assert!(agent.was_told_to_stop(), "{button}");
        assert!(
            fs::Fs::is_dir(fs.as_ref(), &path).await,
            "Git is not asked to remove it while the agent still runs"
        );

        agent.exit(cx);
        assert!(!fs::Fs::is_dir(fs.as_ref(), &path).await, "{button}");
    }

    #[gpui::test]
    async fn deleting_only_the_picked_worktree_stops_its_agent_first(cx: &mut TestAppContext) {
        the_picker_stops_the_agent_before_the_removal("Delete Worktree Only", false, cx).await;
    }

    #[gpui::test]
    async fn deleting_the_picked_branch_too_stops_the_agent_first(cx: &mut TestAppContext) {
        the_picker_stops_the_agent_before_the_removal("Delete Worktree and Branch", false, cx)
            .await;
    }

    #[gpui::test]
    async fn deleting_the_picked_sessions_too_stops_the_agent_first(cx: &mut TestAppContext) {
        the_picker_stops_the_agent_before_the_removal("Delete Worktree and Sessions", true, cx)
            .await;
    }

    /// The picker's list says which branch a worktree had; the question asks
    /// Git what it has now.
    #[gpui::test]
    async fn the_picker_names_commits_only_a_detached_head_holds(cx: &mut TestAppContext) {
        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_on_its_own_branch(&fs).await;
        fs.insert_file(
            path!("/dir/.git/worktrees/wt-a/HEAD"),
            b"abc1234abc1234abc1234abc1234abc1234abc12".to_vec(),
        )
        .await;
        fs.with_git_state(&added_worktree_path("wt-a").join(".git"), false, |state| {
            state.commits_left_behind = 2;
        })
        .expect("the worktree has a git directory");

        let detail = ask_to_delete_wt_a(&worktree_picker, cx);
        assert!(
            detail.contains("No branch or tag holds the last 2 commits up to abc1234:"),
            "{detail}"
        );
        cx.simulate_prompt_answer("Create Branch detached-abc1234");
        cx.run_until_parked();
        assert!(!fs::Fs::is_dir(fs.as_ref(), &added_worktree_path("wt-a")).await);
    }

    #[gpui::test]
    async fn a_failed_delete_task_keeps_the_picked_worktree(cx: &mut TestAppContext) {
        use crate::delete_hook::fake_tasks::{Run, TASKS_JSON, Tasks};

        let (fs, _project, worktree_picker, mut cx) = init_picker_test(cx).await;
        let cx = &mut cx;
        add_worktree_on_its_own_branch(&fs).await;
        fs.insert_tree(path!("/dir/.zode"), json!({ "tasks.json": TASKS_JSON }))
            .await;
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                WorktreePickerDelegate::reload_worktrees(picker, window, cx);
            });
        });
        cx.run_until_parked();
        let tasks = Tasks::new(Run::Ends(1));
        let provider = tasks.clone();
        worktree_picker.update(cx, |worktree_picker, cx| {
            let workspace = worktree_picker.picker.read(cx).delegate.workspace.clone();
            workspace
                .update(cx, |workspace, _| workspace.set_terminal_provider(provider))
                .expect("the workspace is there");
        });

        let path = added_worktree_path("wt-a");
        let ix = worktree_match_index(&worktree_picker, &path, cx);
        worktree_picker.update_in(cx, |worktree_picker, window, cx| {
            worktree_picker.picker.update(cx, |picker, cx| {
                picker.delegate.delete_worktree(ix, window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete Worktree and Branch");
        cx.run_until_parked();
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();

        assert!(fs::Fs::is_dir(fs.as_ref(), &path).await, "it stays");
        assert_eq!(branches(&fs), ["main", "wt-a"]);
        assert_eq!(tasks.spawned.borrow().len(), 1);
    }

    /// The branch goes only once its worktree has: a removal that fails
    /// leaves both, so nothing is half-deleted.
    #[gpui::test]
    async fn a_failed_removal_keeps_the_branch(cx: &mut TestAppContext) {
        let branches =
            delete_wt_a_answering_after("Delete Worktree and Branch", Mishap::RemovalFails, cx)
                .await;
        assert_eq!(branches, vec!["main".to_string(), "wt-a".to_string()]);
    }

    /// When git refuses the branch, the worktree is still gone and the branch
    /// stays; the refusal is reported, not swallowed into a crash.
    #[gpui::test]
    async fn a_refused_branch_delete_keeps_the_branch(cx: &mut TestAppContext) {
        let branches =
            delete_wt_a_answering_after("Delete Worktree and Branch", Mishap::BranchRefused, cx)
                .await;
        assert_eq!(branches, vec!["main".to_string(), "wt-a".to_string()]);
    }

    /// Deleting a worktree together with its branch leaves nothing behind
    /// that would stop a worktree of the same name being created again --
    /// the branch was what `git worktree add -b` tripped over.
    #[gpui::test]
    async fn deleting_with_the_branch_takes_the_branch_too(cx: &mut TestAppContext) {
        let branches = delete_wt_a_answering("Delete Worktree and Branch", cx).await;
        assert_eq!(branches, vec!["main".to_string()]);
    }

    /// And the reader who keeps the branch keeps it.
    #[gpui::test]
    async fn deleting_the_worktree_only_keeps_the_branch(cx: &mut TestAppContext) {
        let branches = delete_wt_a_answering("Delete Worktree Only", cx).await;
        assert_eq!(branches, vec!["main".to_string(), "wt-a".to_string()]);
    }
}
