//! One commit message for work that spans several of the project's
//! repositories, with a push and a pull request for each when asked.
//!
//! They go one after the other, and one that fails does not stop the rest: its
//! row says why, and "Try Again" takes up only what is not done.

mod render;

use std::cmp::Reverse;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, bail};
use askpass::AskPassDelegate;
use collections::HashMap;
use editor::{Editor, EditorEvent};
use git::repository::{CommitOptions, GitOperation, RepoPath};
use git::status::StageStatus;
use github::check_log_tail::clean_text;
use gpui::{
    App, AsyncApp, AsyncWindowContext, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, Global, PromptButton, PromptLevel, Subscription, Task, WeakEntity, Window,
};
use i18n::{Message, mark, t, tr, tr_message};
use itertools::Itertools as _;
use project::Project;
use project::git_store::Repository;
use ui::prelude::*;
use workspace::{DismissDecision, ModalView, Workspace};

use crate::askpass_modal::{AskPassModal, askpass_delegate_for_view};
use crate::git_panel::{GitPanel, git_error_shown};
use crate::pull_request_host::{
    OpenedPullRequest, PullRequestText, pull_request_host, push_branch, remote_head,
};

/// What a repository has to commit, counted by file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Changes {
    staged: usize,
    tracked: usize,
    new: usize,
    conflicts: usize,
}

impl Changes {
    fn of(repository: &Repository) -> Self {
        let mut changes = Self::default();
        for entry in repository.status() {
            if entry.status.is_ignored() {
                continue;
            }
            if entry.status.is_conflicted() {
                changes.conflicts += 1;
            } else if entry.status.is_untracked() {
                changes.new += 1;
            } else {
                changes.tracked += 1;
            }
            if !matches!(entry.status.staging(), StageStatus::Unstaged) {
                changes.staged += 1;
            }
        }
        changes
    }

    fn any(self) -> bool {
        self.staged + self.tracked + self.new + self.conflicts > 0
    }
}

/// Which changes are committed. As in the panel, something staged means the
/// user has picked, and then nothing else is taken from any repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Take {
    Staged,
    Tracked,
    TrackedAndNew,
}

impl Take {
    fn from(chosen: impl IntoIterator<Item = Changes>, with_new_files: bool) -> Self {
        if chosen.into_iter().any(|changes| changes.staged > 0) {
            Self::Staged
        } else if with_new_files {
            Self::TrackedAndNew
        } else {
            Self::Tracked
        }
    }

    fn count(self, changes: Changes) -> usize {
        match self {
            Self::Staged => changes.staged,
            Self::Tracked => changes.tracked,
            Self::TrackedAndNew => changes.tracked + changes.new,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum After {
    Nothing,
    Push,
    PullRequest,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Outcome {
    committed: bool,
    pushed: bool,
    pull_request: Option<OpenedPullRequest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    Waiting,
    Running,
    Done(Outcome),
    Failed(String),
}

struct Row {
    repository: Entity<Repository>,
    chosen: bool,
    /// By an earlier run whose push failed. What was left unstaged then is
    /// not for the next run to take.
    committed: bool,
    progress: Progress,
}

/// A message typed into a dialog closed before all was committed, by project,
/// with what the panel's commit box held then.
#[derive(Default)]
struct Drafts(HashMap<EntityId, (String, String)>);

impl Global for Drafts {}

pub(crate) struct SeveralRepositoriesModal {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    rows: Vec<Row>,
    message: Entity<Editor>,
    panel: Option<Entity<GitPanel>>,
    /// What the panel's commit box held, and is cleared of once committed.
    panel_message: String,
    signoff: bool,
    with_new_files: bool,
    /// A run took only what was staged. The next one must not take more just
    /// because the repository with something staged is done.
    took_staged: bool,
    after: After,
    draft: bool,
    running: Option<Task<()>>,
    /// Asking about the commits that conclude something, before a run.
    asking: Option<Task<()>>,
    askpass: Option<(Entity<AskPassModal>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for SeveralRepositoriesModal {}

impl Focusable for SeveralRepositoriesModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.askpass {
            Some((askpass, _)) => askpass.focus_handle(cx),
            None => self.message.focus_handle(cx),
        }
    }
}

impl ModalView for SeveralRepositoriesModal {
    /// Kept open while Git works, so that no result goes unseen.
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        if self.running.is_some() {
            return DismissDecision::Dismiss(false);
        }
        let project = self.project.entity_id();
        let typed = self.message.read(cx).text(cx);
        let in_panel = self.panel_message.clone();
        let is_spent = self.all_done() || typed.trim().is_empty() || typed == in_panel;
        let drafts = &mut cx.default_global::<Drafts>().0;
        if is_spent {
            drafts.remove(&project);
        } else {
            drafts.insert(project, (in_panel, typed));
        }
        DismissDecision::Dismiss(true)
    }
}

pub(crate) fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project = workspace.project().clone();
    let handle = cx.entity().downgrade();
    let panel = workspace.panel::<GitPanel>(cx);
    workspace.toggle_modal(window, cx, |window, cx| {
        SeveralRepositoriesModal::new(handle, project, panel, window, cx)
    });
}

/// A commit's first line, and what follows it: a pull request's title and
/// description.
fn title_and_body(message: &str) -> (String, String) {
    let message = message.trim();
    let (title, body) = message.split_once('\n').unwrap_or((message, ""));
    (title.trim().to_string(), body.trim().to_string())
}

impl SeveralRepositoriesModal {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        panel: Option<Entity<GitPanel>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let rows = git_store
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .sorted_by_key(|repository| repository.read(cx).work_directory_abs_path.clone())
            .map(|repository| {
                let changes = Changes::of(repository.read(cx));
                Row {
                    chosen: changes.any() && changes.conflicts == 0,
                    repository,
                    committed: false,
                    progress: Progress::Waiting,
                }
            })
            .collect::<Vec<_>>();
        let panel_message = panel.as_ref().map_or(String::new(), |panel| {
            panel.read(cx).commit_editor.read(cx).text(cx)
        });
        let signoff = panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).signoff_enabled());
        let text = cx
            .try_global::<Drafts>()
            .and_then(|drafts| drafts.0.get(&project.entity_id()))
            // A message written in the panel since then is the newer one.
            .filter(|(in_panel, _)| *in_panel == panel_message)
            .map_or_else(|| panel_message.clone(), |(_, typed)| typed.clone());
        let message = cx.new(|cx| {
            let mut editor = Editor::auto_height(3, 12, window, cx);
            editor.set_soft_wrap();
            editor.set_placeholder_text(t("One message for every repository"), window, cx);
            editor.set_text(text, window, cx);
            editor
        });
        let edited = cx.subscribe(&message, |_, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        let changed = cx.observe(&git_store, |_, _, cx| cx.notify());
        Self {
            focus_handle: cx.focus_handle(),
            workspace,
            project,
            rows,
            message,
            panel,
            panel_message,
            signoff,
            with_new_files: false,
            took_staged: false,
            after: After::Nothing,
            draft: false,
            running: None,
            asking: None,
            askpass: None,
            _subscriptions: vec![edited, changed],
        }
    }

    /// Chosen and not done yet.
    fn pending(&self) -> impl Iterator<Item = &Row> {
        self.rows
            .iter()
            .filter(|row| row.chosen && !matches!(row.progress, Progress::Done(_)))
    }

    fn take(&self, cx: &App) -> Take {
        if self.took_staged {
            return Take::Staged;
        }
        Take::from(
            self.pending()
                .filter(|row| !row.committed)
                .map(|row| Changes::of(row.repository.read(cx))),
            self.with_new_files,
        )
    }

    fn can_run(&self, cx: &App) -> bool {
        self.running.is_none()
            && self.asking.is_none()
            && self.pending().next().is_some()
            && !self.message.read(cx).text(cx).trim().is_empty()
    }

    fn all_done(&self) -> bool {
        self.pending().next().is_none()
            && self
                .rows
                .iter()
                .any(|row| matches!(row.progress, Progress::Done(_)))
    }

    /// The branches the chosen repositories are on, when they differ.
    fn differing_branches(&self, cx: &App) -> Option<Vec<String>> {
        let branches: Vec<String> = self
            .rows
            .iter()
            .filter(|row| row.chosen)
            .map(|row| branch_label(row.repository.read(cx)))
            .unique()
            .collect();
        (branches.len() > 1).then_some(branches)
    }

    /// The rows whose commit would finish what Git is stopped in there.
    fn concluding(&self, cx: &App) -> Vec<(usize, GitOperation)> {
        let take = self.take(cx);
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.chosen && !row.committed && !matches!(row.progress, Progress::Done(_))
            })
            .filter_map(|(index, row)| {
                let repository = row.repository.read(cx);
                let changes = Changes::of(repository);
                let commits = changes.conflicts == 0 && take.count(changes) > 0;
                Some((index, concluded_by_commit(repository).filter(|_| commits)?))
            })
            .collect()
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run(cx) {
            return;
        }
        // Where each commit was asked for. A checkout can be moved while the
        // question below stands.
        let branches: Vec<Option<String>> = self
            .rows
            .iter()
            .map(|row| branch_name(row.repository.read(cx)))
            .collect();
        let concluding = self.concluding(cx);
        if concluding.is_empty() {
            self.start(concluding, branches, window, cx);
            return;
        }
        let repositories = concluding
            .iter()
            .map(|(index, operation)| {
                let repository = self.rows[*index].repository.read(cx);
                format!("{} ({})", repository.display_name(), operation.command())
            })
            .join(", ");
        let answer = window.prompt(
            PromptLevel::Warning,
            t("Conclude a merge, cherry-pick or revert with this commit?"),
            Some(&tr!(
                "The commit finishes what is stopped part way in: {repositories}.",
                repositories
            )),
            &[
                PromptButton::new(t("Commit")),
                PromptButton::new(t("Leave Out")),
                PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        self.asking = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await.ok();
            this.update_in(cx, |this, window, cx| {
                this.asking = None;
                match answer {
                    Some(0) => this.start(concluding, branches, window, cx),
                    // Not run at once: with them left out, what is taken from
                    // the others may differ from what their rows showed.
                    Some(1) => {
                        for (index, _) in concluding {
                            this.rows[index].chosen = false;
                        }
                    }
                    _ => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// `concluding` is what the user agreed to have the commits finish, and
    /// `branches` what each row was on when they asked for the run.
    fn start(
        &mut self,
        concluding: Vec<(usize, GitOperation)>,
        branches: Vec<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = self.message.read(cx).text(cx).trim().to_string();
        let take = self.take(cx);
        self.took_staged = take == Take::Staged;
        let mut jobs = Vec::new();
        for ((index, row), branch) in self.rows.iter_mut().enumerate().zip(branches) {
            if row.chosen && !matches!(row.progress, Progress::Done(_)) {
                row.progress = Progress::Waiting;
                jobs.push(Job {
                    index,
                    branch,
                    message: message.clone(),
                    take,
                    concludes: concluding
                        .iter()
                        .find(|(concluding, _)| *concluding == index)
                        .map(|(_, operation)| *operation),
                });
            }
        }
        // A repository inside another goes first: the outer one's commit says
        // which commit of it is meant.
        jobs.sort_by_key(|job| {
            let repository = self.rows[job.index].repository.read(cx);
            Reverse(repository.work_directory_abs_path.components().count())
        });
        self.running = Some(cx.spawn_in(window, async move |this, cx| {
            let mut failed: Vec<PathBuf> = Vec::new();
            for job in jobs {
                let index = job.index;
                let Ok(root) = this.read_with(cx, |this, cx| {
                    let repository = this.rows[index].repository.read(cx);
                    repository.work_directory_abs_path.to_path_buf()
                }) else {
                    return;
                };
                // Its commit would name one of the inner repository's that
                // nobody else has.
                let result = if failed.iter().any(|inner| inner.starts_with(&root)) {
                    Err(anyhow!(mark(
                        "A repository inside it failed, so nothing was done in it"
                    )))
                } else {
                    carry_out(&this, job, cx).await
                };
                if result.is_err() {
                    failed.push(root);
                }
                this.update(cx, |this, cx| {
                    this.askpass = None;
                    this.rows[index].progress = match result {
                        Ok(outcome) => Progress::Done(outcome),
                        Err(error) => Progress::Failed(clean_text(&git_error_shown(&error))),
                    };
                    cx.notify();
                })
                .ok();
            }
            this.update_in(cx, |this, window, cx| {
                this.running = None;
                this.clear_panel_message(window, cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The message was the panel's and is spent once everything is committed.
    fn clear_panel_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.all_done() {
            return;
        }
        let text = self.panel_message.clone();
        if let Some(panel) = &self.panel {
            panel.update(cx, |panel, cx| {
                panel.commit_editor.update(cx, |editor, cx| {
                    if editor.text(cx) == text {
                        editor.clear(window, cx);
                    }
                })
            });
        }
    }

    fn show_askpass(
        &mut self,
        askpass: Entity<AskPassModal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answered =
            cx.subscribe_in(&askpass, window, |this, _, _: &DismissEvent, window, cx| {
                this.askpass = None;
                window.focus(&this.focus_handle, cx);
                cx.notify();
            });
        self.askpass = Some((askpass, answered));
        cx.notify();
    }
}

fn branch_name(repository: &Repository) -> Option<String> {
    let branch = repository.branch.as_ref()?;
    Some(branch.name().to_string())
}

fn branch_label(repository: &Repository) -> String {
    branch_name(repository).unwrap_or_else(|| t("no branch").to_string())
}

/// What `git commit` would finish in `repository`. A rebase goes on after it.
fn concluded_by_commit(repository: &Repository) -> Option<GitOperation> {
    repository
        .operation
        .filter(|operation| !matches!(operation, GitOperation::Rebase))
}

/// `branch` as an error names it.
fn named(branch: Option<&str>) -> Message {
    branch.map_or_else(|| mark("no branch").into(), Message::as_is)
}

/// What a run does in one repository.
struct Job {
    index: usize,
    /// The branch the dialog showed when the run was asked for. A question,
    /// and the repositories before this one, may have taken minutes.
    branch: Option<String>,
    message: String,
    take: Take,
    concludes: Option<GitOperation>,
}

impl Job {
    /// An agent may have started a merge there since the user was asked.
    fn ensure_nothing_else_concluded(
        &self,
        repository: &Entity<Repository>,
        cx: &AsyncApp,
    ) -> Result<()> {
        repository.read_with(cx, |repository, _| {
            if let Some(operation) = concluded_by_commit(repository)
                && self.concludes != Some(operation)
            {
                bail!(tr_message!(
                    "A {command} is stopped part way there now. Try again to be asked about it",
                    command = operation.command()
                ));
            }
            Ok(())
        })
    }

    fn ensure_same_branch(&self, repository: &Entity<Repository>, cx: &AsyncApp) -> Result<()> {
        repository.read_with(cx, |repository, _| {
            if branch_name(repository) != self.branch {
                bail!(tr_message!(
                    "The checkout is on {current} now, not on {branch}",
                    current = named(branch_name(repository).as_deref()),
                    branch = named(self.branch.as_deref())
                ));
            }
            Ok(())
        })
    }
}

async fn stage_and_commit(
    repository: &Entity<Repository>,
    paths: &[RepoPath],
    message: SharedString,
    options: CommitOptions,
    askpass: AskPassDelegate,
    cx: &mut AsyncApp,
) -> Result<()> {
    if !paths.is_empty() {
        repository
            .update(cx, |repository, cx| {
                repository.stage_entries(paths.to_vec(), cx)
            })
            .await?;
    }
    repository
        .update(cx, |repository, cx| {
            repository.commit(message, None, options, askpass, cx)
        })
        .await?
}

/// Commits, and pushes and opens the pull request when asked, in one
/// repository. One without any change goes on to those: it may have been
/// committed before.
async fn carry_out(
    this: &WeakEntity<SeveralRepositoriesModal>,
    job: Job,
    cx: &mut AsyncWindowContext,
) -> Result<Outcome> {
    let index = job.index;
    let askpass = |operation: &'static str, cx: &mut AsyncWindowContext| {
        let this = this.clone();
        cx.update(|window, cx| {
            askpass_delegate_for_view(
                this,
                window.window_handle(),
                operation.into(),
                |this: &mut SeveralRepositoriesModal, askpass, window, cx| {
                    this.show_askpass(askpass, window, cx)
                },
                cx,
            )
        })
    };
    let (repository, already_committed, after, draft, signoff) = this.update(cx, |this, cx| {
        let row = &mut this.rows[index];
        row.progress = Progress::Running;
        cx.notify();
        (
            row.repository.clone(),
            row.committed,
            this.after,
            this.draft,
            this.signoff,
        )
    })?;
    let (changes, paths) = repository.read_with(cx, |repository, _| {
        let paths: Vec<RepoPath> = repository
            .status()
            .filter(|entry| match job.take {
                Take::Staged => false,
                Take::Tracked => !entry.status.is_untracked() && !entry.status.is_ignored(),
                Take::TrackedAndNew => !entry.status.is_ignored(),
            })
            .map(|entry| entry.repo_path)
            .collect();
        (Changes::of(repository), paths)
    });
    let mut outcome = Outcome {
        committed: already_committed,
        ..Outcome::default()
    };

    // Ahead of the other refusals, which would not say that it moved.
    job.ensure_same_branch(&repository, cx)?;
    if changes.conflicts > 0 {
        bail!(mark("It has files in conflict. Resolve them first"));
    }
    if !already_committed && changes.any() && job.take.count(changes) == 0 {
        bail!(mark(
            "None of its changes are among those to commit, so nothing was done in it"
        ));
    }
    if after == After::PullRequest {
        // Before anything is committed or pushed: finding out later that the
        // branch is the one to merge into would leave the work on it.
        let ready = this.update_in(cx, |this, window, cx| {
            let host = pull_request_host(repository.read(cx), cx)?;
            let workspace = this.workspace.upgrade()?;
            Some(host.check(workspace, repository.clone(), window, cx))
        })?;
        let Some(ready) = ready else {
            bail!(mark(
                "Its remote is not on GitHub, where Zode opens pull requests"
            ));
        };
        ready.await?;
    }
    if !already_committed && changes.any() {
        job.ensure_same_branch(&repository, cx)?;
        job.ensure_nothing_else_concluded(&repository, cx)?;
        let askpass = askpass("git commit", cx)?;
        let options = CommitOptions {
            signoff,
            ..CommitOptions::default()
        };
        let message = job.message.clone().into();
        let committed = stage_and_commit(&repository, &paths, message, options, askpass, cx).await;
        if let Err(error) = committed {
            if !paths.is_empty() {
                // Left staged, it would pass for what the user picked, and be
                // committed later without what they change until then.
                repository
                    .update(cx, |repository, cx| repository.unstage_entries(paths, cx))
                    .await
                    .with_context(|| format!("{error:#}\nIts changes are still staged"))?;
            }
            return Err(error);
        }
        outcome.committed = true;
        this.update(cx, |this, _| this.rows[index].committed = true)?;
    } else if after == After::Nothing && !already_committed {
        bail!(mark("It has nothing to commit"));
    }

    if after != After::Nothing {
        let askpass = askpass("git push", cx)?;
        job.ensure_same_branch(&repository, cx)?;
        let head = repository.read_with(cx, |repository, _| remote_head(repository))?;
        push_branch(&repository, head, outcome.committed, askpass, cx).await?;
        outcome.pushed = true;
    }
    if after == After::PullRequest {
        job.ensure_same_branch(&repository, cx)?;
        let askpass = askpass("git push", cx)?;
        let (title, body) = title_and_body(&job.message);
        let created = this.update_in(cx, |this, window, cx| {
            let host = pull_request_host(repository.read(cx), cx)?;
            let workspace = this.workspace.upgrade()?;
            let issue = crate::branch_panel::linked_issue(&this.project, &repository, cx);
            let text = PullRequestText {
                branch: job.branch.unwrap_or_default().into(),
                title,
                body,
                draft,
                issue,
            };
            Some(host.create(workspace, repository.clone(), text, askpass, window, cx))
        })?;
        let Some(created) = created else {
            bail!(mark(
                "It was pushed, but Zode opens pull requests on GitHub only"
            ));
        };
        outcome.pull_request = Some(created.await?);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests;
