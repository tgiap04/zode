//! The form that opens a review for the branch a checkout is on: the push it
//! may need first, and the request itself.

use std::sync::Arc;

use code_hosts::{
    CodeHost, Connection, HostError, NewReview, ProjectPath, ReviewLink, find_or_create_review,
    match_remote,
};
use editor::Editor;
use git_ui::askpass_modal::{AskPassModal, askpass_delegate_for_view};
use git_ui::pull_request_host::{push_branch, remote_head};
use github_ui::reveal_hidden_characters;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, Render, Subscription, Task, WeakEntity, Window,
};
use i18n::{t, tr};
use project::Project;
use project::git_store::Repository;
use ui::prelude::*;
use workspace::notifications::NotificationId;
use workspace::{DismissDecision, ModalView, Toast, Workspace};

use crate::connections::Connections;
use crate::projects;
use crate::review_view::open_review_tab;
use crate::reviews_view_render::{muted, title_case};

/// The checkout a review is opened for, as the form shows it.
pub(crate) struct CreateTarget {
    repository: Entity<Repository>,
    project: ProjectPath,
    branch: String,
    /// The fork the branch is pushed to, when that is not `project`.
    fork: Option<ProjectPath>,
    title: String,
}

/// The project the branch is pushed to on `connection`, `None` when it is the
/// one the review goes to.
fn fork_of(
    repository: &Repository,
    connection: &Connection,
    project: &ProjectPath,
) -> Result<(String, Option<ProjectPath>), String> {
    let head = remote_head(repository).map_err(|error| format!("{error:#}."))?;
    let pushed_to = head
        .url
        .as_deref()
        .and_then(|url| match_remote(url, connection))
        .ok_or_else(|| {
            tr!(
                "{branch} is pushed to a remote that is not on {site}.",
                branch = head.branch,
                site = connection.site
            )
        })?;
    let fork = (pushed_to != *project).then_some(pushed_to);
    Ok((head.branch.to_string(), fork))
}

impl CreateTarget {
    pub(crate) fn find(
        workspace_project: &Entity<Project>,
        connection: &Connection,
        project: &ProjectPath,
        cx: &App,
    ) -> Result<Self, String> {
        let repository = projects::checkout_of(workspace_project, connection, project, cx)
            .ok_or_else(|| {
                tr!(
                    "No repository of this workspace is a checkout of {project}.",
                    project
                )
            })?;
        let snapshot = repository.read(cx);
        let (branch, fork) = fork_of(snapshot, connection, project)?;
        let title = snapshot
            .branch
            .as_ref()
            .and_then(|branch| branch.most_recent_commit.as_ref())
            .map(|commit| commit.subject.to_string())
            .unwrap_or_default();
        Ok(Self {
            repository,
            project: project.clone(),
            branch,
            fork,
            title,
        })
    }
}

pub struct CreateReviewModal {
    workspace: WeakEntity<Workspace>,
    host: Arc<dyn CodeHost>,
    connection: Connection,
    target: CreateTarget,
    pub title: Entity<Editor>,
    pub body: Entity<Editor>,
    pub base: Entity<Editor>,
    pub draft: bool,
    pub submitting: bool,
    pub error: Option<String>,
    /// Git asking for a password while it pushes, drawn in the form's place.
    askpass: Option<(Entity<AskPassModal>, Subscription)>,
    _base_task: Task<()>,
    _submit_task: Option<Task<()>>,
}

impl CreateReviewModal {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        host: Arc<dyn CodeHost>,
        connection: Connection,
        target: CreateTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(t("Title"), window, cx);
            editor.set_text(target.title.clone(), window, cx);
            editor
        });
        let body = cx.new(|cx| {
            let mut editor = Editor::auto_height(4, 12, window, cx);
            editor.set_placeholder_text(t("Description"), window, cx);
            editor
        });
        let base = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(t("Target branch"), window, cx);
            editor
        });
        let found = host.clone().project(target.project.clone());
        let base_task = cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            this.update_in(cx, |this, window, cx| match found {
                Ok(found) => {
                    if let Some(branch) = found.default_branch
                        && this.base.read(cx).text(cx).is_empty()
                    {
                        this.base
                            .update(cx, |editor, cx| editor.set_text(branch, window, cx));
                    }
                }
                Err(error) => {
                    this.error = Some(format!("{error:#}"));
                    cx.notify();
                }
            })
            .ok();
        });
        Self {
            workspace,
            host,
            connection,
            target,
            title,
            body,
            base,
            draft: false,
            submitting: false,
            error: None,
            askpass: None,
            _base_task: base_task,
            _submit_task: None,
        }
    }

    fn fail(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.submitting = false;
        self.askpass = None;
        self.error = Some(message.into());
        cx.notify();
    }

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        if Connections::global(cx)
            .read(cx)
            .get(&self.connection.id)
            .is_none()
        {
            self.fail(t("This connection was disconnected."), cx);
            return;
        }
        let title = self.title.read(cx).text(cx).trim().to_string();
        let base = self.base.read(cx).text(cx).trim().to_string();
        if title.is_empty() || base.is_empty() {
            self.fail(t("Enter a title and a target branch."), cx);
            return;
        }
        let repository = self.target.repository.read(cx);
        // What the form shows is what is sent: a branch switched since, or a
        // remote pointed elsewhere, is not used in its place.
        let shown = fork_of(repository, &self.connection, &self.target.project);
        if shown != Ok((self.target.branch.clone(), self.target.fork.clone())) {
            self.fail(
                t("The checkout changed. Close this form and open it again."),
                cx,
            );
            return;
        }
        let head = match remote_head(repository) {
            Ok(head) => head,
            Err(error) => {
                self.fail(format!("{error:#}."), cx);
                return;
            }
        };
        if self.target.fork.is_none() && self.target.branch == base {
            self.fail(
                tr!(
                    "{base} cannot be merged into itself. Make a branch for the change.",
                    base
                ),
                cx,
            );
            return;
        }
        let review = NewReview {
            title,
            description: self.body.read(cx).text(cx),
            source_branch: self.target.branch.clone(),
            target_branch: base,
            source_project: self.target.fork.clone(),
            draft: self.draft,
        };
        let askpass = askpass_delegate_for_view(
            cx.weak_entity(),
            window.window_handle(),
            format!("git push ({})", self.target.branch).into(),
            |this, askpass, window, cx| this.show_askpass(askpass, window, cx),
            cx,
        );
        self.submitting = true;
        self.error = None;
        cx.notify();
        let host = self.host.clone();
        let project = self.target.project.clone();
        let repository = self.target.repository.clone();
        self._submit_task = Some(cx.spawn_in(window, async move |this, cx| {
            let sent = async {
                let open = host
                    .clone()
                    .open_review(
                        project.clone(),
                        review.source_project.clone(),
                        review.source_branch.clone(),
                        review.target_branch.clone(),
                    )
                    .await
                    .map_err(|error| format!("{error:#}"))?;
                if let Some(open) = open {
                    return Ok::<ReviewLink, String>(open);
                }
                if head.needs_push() {
                    let pushed_to = review.source_project.clone().unwrap_or(project.clone());
                    let found = host
                        .clone()
                        .project(pushed_to.clone())
                        .await
                        .map_err(|error| format!("{error:#}"))?;
                    if found.default_branch.as_ref() == Some(&review.source_branch) {
                        return Err(tr!("{branch} is the default branch of {pushed_to}, and Zode does not push to \
                             it for a review. Make a branch for the change first.", branch = review.source_branch, pushed_to));
                    }
                }
                push_branch(&repository, head, false, askpass, cx)
                    .await
                    .map_err(|error| tr!("The branch was not pushed: {error}", error))?;
                find_or_create_review(host.clone(), project.clone(), review)
                    .await
                    .map_err(|error: HostError| format!("{error:#}"))
            }
            .await;
            this.update_in(cx, |this, window, cx| match sent {
                Ok(link) => this.done(link, window, cx),
                Err(error) => this.fail(error, cx),
            })
            .ok();
        }));
    }

    fn done(&mut self, link: ReviewLink, window: &mut Window, cx: &mut Context<Self>) {
        self.submitting = false;
        self.askpass = None;
        let workspace = self.workspace.clone();
        let host = self.host.clone();
        let connection = self.connection.clone();
        let project = self.target.project.clone();
        cx.emit(DismissEvent);
        // After the form is gone, so that the tab keeps the focus.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_review_tab(
                        workspace,
                        &connection,
                        host,
                        project,
                        link.number,
                        window,
                        cx,
                    );
                    if link.already_open {
                        struct AlreadyOpen;
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<AlreadyOpen>(),
                                tr!(
                                    "A {review} for this branch was already open.",
                                    review = connection.kind.review_name()
                                ),
                            )
                            .autohide(),
                            cx,
                        );
                    }
                })
                .ok();
        });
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
                window.focus(&this.title.focus_handle(cx), cx);
                cx.notify();
            });
        self.askpass = Some((askpass, answered));
        cx.notify();
    }
}

impl EventEmitter<DismissEvent> for CreateReviewModal {}

impl Focusable for CreateReviewModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.askpass {
            Some((askpass, _)) => askpass.focus_handle(cx),
            None => self.title.focus_handle(cx),
        }
    }
}

impl ModalView for CreateReviewModal {
    /// Kept open while it pushes and sends.
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(!self.submitting)
    }
}

impl Render for CreateReviewModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((askpass, _)) = &self.askpass {
            return div().child(askpass.clone()).into_any_element();
        }
        let kind = self.connection.kind;
        let border = cx.theme().colors().border;
        let field = |editor: Entity<Editor>| {
            div()
                .px_2()
                .py_1()
                .border_1()
                .rounded_md()
                .border_color(border)
                .child(editor)
        };
        let from = match &self.target.fork {
            Some(fork) => tr!("From {branch} in {fork}", branch = self.target.branch, fork),
            None => tr!("From {branch}", branch = self.target.branch),
        };
        v_flex()
            .elevation_3(cx)
            .w(rems(36.))
            .p_3()
            .gap_2()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(
                cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| this.submit(window, cx)),
            )
            .child(Label::new(tr!(
                "New {review} in {project}",
                review = title_case(kind.review_name()),
                project = reveal_hidden_characters(&self.target.project.to_string())
            )))
            .child(muted(reveal_hidden_characters(&from).into_owned()))
            .child(field(self.base.clone()))
            .child(field(self.title.clone()))
            .child(field(self.body.clone()))
            .children(self.error.clone().map(|error| {
                Label::new(reveal_hidden_characters(&error).into_owned())
                    .size(LabelSize::Small)
                    .color(Color::Error)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("review-draft", t("Draft"))
                            .style(ButtonStyle::Outlined)
                            .toggle_state(self.draft)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.draft = !this.draft;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-review", t("Cancel"))
                            .disabled(self.submitting)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new(
                            "submit-review",
                            if self.submitting {
                                t("Sending…")
                            } else {
                                t("Create")
                            },
                        )
                        .style(ButtonStyle::Filled)
                        .disabled(self.submitting)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
            .into_any_element()
    }
}
