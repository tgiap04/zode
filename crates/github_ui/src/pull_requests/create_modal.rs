//! The "New pull request" dialog: what it holds and does. Its drawing is in
//! `create_modal_render`.

use std::path::PathBuf;

use anyhow::Result;
use collections::HashMap;
use editor::{Editor, EditorEvent};
use git::repository::RepoPath;
use git_ui::askpass_modal::{AskPassModal, askpass_delegate_for_view};
use git_ui::git_panel::git_error_shown;
use git_ui::pull_request_host::{LinkedIssue, write_pull_request_description};
use github::check_log_tail::clean_text;
use github::{GithubError, NewPullRequest, PullRequestLink, RepositoryId, RepositoryVisibility};
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Global, Subscription, Task, WeakEntity, Window,
};
use i18n::{t, tr, translate};
use project::git_store::Repository;
use project::{Project, ProjectPath};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};

use crate::github_view::DetailKey;
use crate::github_view_session::{is_live_session, report_if_revoked, session_ended_message};
use crate::issues::issue_editor::{TITLE_REQUIRED, markdown_editor, single_line_editor};
use crate::markdown_composer::{MarkdownComposer, PreviewSource};
use crate::pull_requests::branch_name::validate_branch_name;
use crate::pull_requests::create_pull_request::{
    Route, Sent, SignedIn, body_with_issue, closes, default_branch_problem, issue_reference, send,
};
use crate::pull_requests::pr_detail_view::open_pull_request_detail;

/// Where a repository may keep the text its pull requests start with, in the
/// order GitHub looks.
const TEMPLATES: [&str; 6] = [
    ".github/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
    "pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
    "docs/pull_request_template.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
];

/// What was typed and chosen in a dialog closed without sending.
#[derive(Clone)]
struct Draft {
    title: String,
    body: String,
    base: RepositoryId,
    /// `None` for the default branch, which may be another one by then.
    base_branch: Option<String>,
    draft: bool,
    closes_issue: bool,
}

/// By checkout and branch, so the next one opens with it.
#[derive(Default)]
struct Drafts(HashMap<(PathBuf, String), Draft>);

impl Global for Drafts {}

pub(crate) struct CreatePullRequestDialog {
    pub(super) signed_in: SignedIn,
    workspace: WeakEntity<Workspace>,
    project: WeakEntity<Project>,
    pub(super) repository: Entity<Repository>,
    pub(super) route: Route,
    pub(super) base: RepositoryId,
    pub(super) base_branch: Entity<Editor>,
    pub(super) title: Entity<Editor>,
    pub(super) body: Entity<Editor>,
    pub(super) description: Entity<MarkdownComposer>,
    pub(super) draft: bool,
    pub(super) issue: Option<LinkedIssue>,
    pub(super) closes_issue: bool,
    pub(super) visibility: Option<RepositoryVisibility>,
    pub(super) lookup_error: Option<String>,
    /// The base repository's, last filled in by the dialog itself.
    pub(super) default_branch: Option<String>,
    /// The branch turned out to be its repository's default one, and would be
    /// pushed there.
    pushes_to_default: bool,
    /// Open ones from this branch, whatever they merge into.
    already_open: Vec<PullRequestLink>,
    pub(super) title_error: Option<&'static str>,
    pub(super) error: Option<String>,
    pub(super) writing: Option<Task<()>>,
    pub(super) submitting: bool,
    /// Git asking for a password while it pushes, drawn in the dialog's place.
    pub(super) askpass: Option<(Entity<AskPassModal>, Subscription)>,
    created: bool,
    /// The title and description the dialog came up with itself. `None` when
    /// they are a draft's.
    filled_in: Option<(String, String)>,
    /// The user's own, which the agent's took the place of.
    replaced: Option<(String, String)>,
    lookup_task: Task<()>,
    template_task: Task<()>,
    submit_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for CreatePullRequestDialog {}

impl Focusable for CreatePullRequestDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.askpass {
            Some((askpass, _)) => askpass.focus_handle(cx),
            None => self.title.focus_handle(cx),
        }
    }
}

impl ModalView for CreatePullRequestDialog {
    /// Kept open while it pushes and sends.
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        if self.submitting {
            return DismissDecision::Dismiss(false);
        }
        let key = self.draft_key(cx);
        let (mut title, mut body) = self.texts(cx);
        // Left as it was filled in, the next one is filled in anew: by then
        // there may be another commit to take the title from.
        let mut is_untouched = self.is_untouched(cx);
        if is_untouched && let Some(replaced) = self.replaced.take() {
            (title, body) = replaced;
            is_untouched = false;
        }
        let typed = Draft {
            title,
            body,
            base: self.base.clone(),
            base_branch: Some(self.base_branch_text(cx)).filter(|branch| {
                !branch.is_empty() && Some(branch) != self.default_branch.as_ref()
            }),
            draft: self.draft,
            closes_issue: self.closes_issue,
        };
        let drafts = &mut cx.default_global::<Drafts>().0;
        if self.created || is_untouched {
            drafts.remove(&key);
        } else {
            drafts.insert(key, typed);
        }
        DismissDecision::Dismiss(true)
    }
}

impl CreatePullRequestDialog {
    pub(crate) fn new(
        signed_in: SignedIn,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        repository: Entity<Repository>,
        route: Route,
        issue: Option<LinkedIssue>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = draft_key(&repository, &route, cx);
        let draft = cx
            .try_global::<Drafts>()
            .and_then(|drafts| drafts.0.get(&key).cloned());
        let has_draft = draft.is_some();
        let offered = route.bases.first().unwrap_or(&route.head).clone();
        let mut draft = draft.unwrap_or_else(|| Draft {
            title: first_title(&issue, &repository, cx),
            body: String::new(),
            base: offered.clone(),
            base_branch: None,
            draft: false,
            closes_issue: true,
        });
        if !route.bases.contains(&draft.base) {
            draft.base = offered;
            draft.base_branch = None;
        }
        let filled_in = (!has_draft).then(|| (draft.title.clone(), draft.body.clone()));
        let base = draft.base;
        let title = single_line_editor(t("What does it change?"), &draft.title, window, cx);
        let base_branch = draft.base_branch.unwrap_or_default();
        let base_branch = single_line_editor("main", &base_branch, window, cx);
        let languages = project.read(cx).languages().clone();
        let body = markdown_editor(
            8,
            t("What changed and why. Markdown is supported."),
            &draft.body,
            Some(languages),
            window,
            cx,
        );
        let description = cx.new(|_| {
            MarkdownComposer::new(
                body.clone(),
                PreviewSource {
                    repository: base.clone(),
                    backend: signed_in.backend.clone(),
                    session: signed_in.session.clone(),
                },
            )
        });
        let title_edited = cx.subscribe(&title, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.title_error = None;
                cx.notify();
            }
        });
        let base_edited = cx.subscribe(&base_branch, |_, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        let template_task = if has_draft {
            Task::ready(())
        } else {
            load_template(&project, &repository, window, cx)
        };
        let mut this = Self {
            signed_in,
            workspace,
            project: project.downgrade(),
            repository,
            route,
            base,
            base_branch,
            title,
            body,
            description,
            draft: draft.draft,
            issue,
            closes_issue: draft.closes_issue,
            visibility: None,
            lookup_error: None,
            default_branch: None,
            pushes_to_default: false,
            already_open: Vec::new(),
            title_error: None,
            error: None,
            writing: None,
            submitting: false,
            askpass: None,
            created: false,
            filled_in,
            replaced: None,
            lookup_task: Task::ready(()),
            template_task,
            submit_task: None,
            _subscriptions: vec![title_edited, base_edited],
        };
        this.look_up(window, cx);
        this
    }

    /// Whether it opened with what was typed into an earlier one.
    pub(crate) fn has_draft(&self) -> bool {
        self.filled_in.is_none()
    }

    fn texts(&self, cx: &App) -> (String, String) {
        (self.title.read(cx).text(cx), self.body.read(cx).text(cx))
    }

    /// Whether the texts are still those the dialog came up with.
    fn is_untouched(&self, cx: &App) -> bool {
        self.filled_in.as_ref() == Some(&self.texts(cx))
    }

    fn draft_key(&self, cx: &App) -> (PathBuf, String) {
        draft_key(&self.repository, &self.route, cx)
    }

    /// Reads who can see the base repository, its default branch, whether this
    /// branch has a pull request there, and whether it may be pushed.
    pub(super) fn look_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visibility = None;
        self.lookup_error = None;
        self.already_open.clear();
        let backend = self.signed_in.backend.clone();
        let base = self.base.clone();
        let route = self.route.clone();
        self.lookup_task = cx.spawn_in(window, async move |this, cx| {
            let head_default = async {
                if route.needs_push {
                    backend.default_branch(&route.head).await.map(Some)
                } else {
                    Ok(None)
                }
            };
            let (visibility, default_branch, head_default, open) = futures::join!(
                backend.repository_visibility(&base),
                backend.default_branch(&base),
                head_default,
                backend.open_pull_requests_for(&base, &route.head, &route.branch),
            );
            this.update_in(cx, |this, window, cx| {
                match visibility {
                    Ok(visibility) => this.visibility = Some(visibility),
                    Err(error) => this.lookup_failed(error, cx),
                }
                match default_branch {
                    Ok(branch) => this.fill_base_branch(branch, window, cx),
                    Err(error) => this.lookup_failed(error, cx),
                }
                match head_default {
                    Ok(branch) => {
                        this.pushes_to_default =
                            branch.is_some_and(|branch| this.route.pushes_to_default(&branch));
                    }
                    Err(error) => this.lookup_failed(error, cx),
                }
                match open {
                    Ok(open) => this.already_open = open,
                    Err(error) => this.lookup_failed(error, cx),
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn lookup_failed(&mut self, error: GithubError, cx: &mut Context<Self>) {
        report_if_revoked(&error, &self.signed_in.session, cx);
        self.lookup_error = Some(format!("{error:#}"));
    }

    /// Leaves a branch the user typed alone.
    fn fill_base_branch(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.base_branch.read(cx).text(cx);
        if typed.is_empty() || Some(&typed) == self.default_branch.as_ref() {
            self.base_branch
                .update(cx, |editor, cx| editor.set_text(branch.clone(), window, cx));
        }
        self.default_branch = Some(branch);
    }

    pub(crate) fn set_base(
        &mut self,
        base: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.submitting || base == self.base {
            return;
        }
        self.base = base;
        // The other repository's, until this one's is known.
        let is_filled_in = self
            .default_branch
            .take()
            .is_some_and(|branch| branch == self.base_branch.read(cx).text(cx));
        if is_filled_in {
            self.base_branch
                .update(cx, |editor, cx| editor.clear(window, cx));
        }
        self.look_up(window, cx);
    }

    pub(super) fn base_branch_text(&self, cx: &App) -> String {
        self.base_branch.read(cx).text(cx).trim().to_string()
    }

    /// The open pull request this one would repeat.
    pub(super) fn repeated(&self, cx: &App) -> Option<&PullRequestLink> {
        let base_branch = self.base_branch_text(cx);
        self.already_open
            .iter()
            .find(|open| open.base == base_branch)
    }

    /// Why the branches chosen make no pull request, if they don't.
    pub(super) fn branch_problem(&self, cx: &App) -> Option<String> {
        let base_branch = self.base_branch_text(cx);
        if base_branch.is_empty() {
            return None;
        }
        if self.route.is_own_base(&self.base, &base_branch) {
            return Some(tr!(
                "The checkout is on {base_branch} itself. Make a branch for the change first.",
                base_branch
            ));
        }
        if self.pushes_to_default {
            return Some(default_branch_problem(&self.route));
        }
        validate_branch_name(&base_branch)
            .err()
            .map(|error| error.0)
    }

    pub(crate) fn can_create(&self, cx: &App) -> bool {
        !self.submitting
            && self.writing.is_none()
            && self.visibility.is_some()
            && !self.base_branch_text(cx).is_empty()
            && !self.title.read(cx).text(cx).trim().is_empty()
            && self.branch_problem(cx).is_none()
            && self.repeated(cx).is_none()
    }

    /// Has the commit box's agent write the title and description. What the
    /// user types while it writes is kept.
    pub(crate) fn write_with_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        if self.writing.take().is_some() {
            self.fill_in_template(window, cx);
            cx.notify();
            return;
        }
        self.error = None;
        let Some(written) =
            write_pull_request_description(&self.project, self.repository.clone(), cx)
        else {
            self.error = Some(
                t("Choose an agent with the commit box's Generate Commit Message button first.")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        self.template_task = Task::ready(());
        let before = self.texts(cx);
        self.writing = Some(cx.spawn_in(window, async move |this, cx| {
            let written = written.await;
            this.update_in(cx, |this, window, cx| {
                this.writing = None;
                let now = this.texts(cx);
                match written {
                    Ok(_) if now != before => {
                        this.error = Some(
                            t("The agent finished after you had started to type, so your text was \
                             kept.")
                                .to_string(),
                        );
                    }
                    Ok(draft) => {
                        this.fill_in(draft.title, draft.body, window, cx);
                    }
                    Err(error) => {
                        this.error = Some(git_error_shown(&error));
                        this.fill_in_template(window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Not the user's words: another time they are written anew, from what is
    /// committed by then.
    fn fill_in(
        &mut self,
        title: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_untouched(cx) {
            self.replaced = Some(self.texts(cx));
        }
        self.filled_in = Some((title.clone(), body.clone()));
        self.title
            .update(cx, |editor, cx| editor.set_text(title, window, cx));
        self.body
            .update(cx, |editor, cx| editor.set_text(body, window, cx));
    }

    /// What the agent was to write in the place of.
    fn fill_in_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.project.upgrade() {
            self.template_task = load_template(&project, &self.repository, window, cx);
        }
    }

    /// Pushes the branch when it needs it and opens the pull request, once. On
    /// failure the dialog stays open with everything typed, and says why.
    pub(crate) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        let title = self.title.read(cx).text(cx).trim().to_string();
        if title.is_empty() {
            self.title_error = Some(translate(TITLE_REQUIRED));
            cx.notify();
            return;
        }
        if !self.can_create(cx) {
            return;
        }
        if !is_live_session(&self.signed_in.session, cx) {
            self.error = Some(session_ended_message("dialog"));
            cx.notify();
            return;
        }
        let mut body = self.body.read(cx).text(cx);
        if let Some(issue) = &self.issue {
            if !self.closes_issue && closes(&body, issue, &self.base) {
                self.error = Some(tr!(
                    "The description says that it closes {base}. Take that out of it, or tick the box.",
                    base = issue_reference(issue, &self.base)
                ));
                cx.notify();
                return;
            }
            body = body_with_issue(&body, issue, self.closes_issue, &self.base);
        }
        let pull_request = NewPullRequest {
            title,
            body,
            head: String::new(),
            head_repository: None,
            base: self.base_branch_text(cx),
            draft: self.draft,
        };
        let askpass = askpass_delegate_for_view(
            cx.weak_entity(),
            window.window_handle(),
            format!("git push ({})", self.route.branch).into(),
            |this, askpass, window, cx| this.show_askpass(askpass, window, cx),
            cx,
        );
        self.submitting = true;
        self.error = None;
        let signed_in = self.signed_in.clone();
        let repository = self.repository.clone();
        let (route, base) = (self.route.clone(), self.base.clone());
        self.submit_task = Some(cx.spawn_in(window, async move |this, cx| {
            let sent = send(
                signed_in,
                repository,
                route,
                base,
                pull_request,
                askpass,
                cx,
            )
            .await;
            this.update_in(cx, |this, window, cx| this.sent(sent, window, cx))
                .ok();
        }));
        cx.notify();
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

    fn sent(&mut self, sent: Result<Sent>, window: &mut Window, cx: &mut Context<Self>) {
        self.submitting = false;
        self.askpass = None;
        match sent {
            Ok(Sent::Created(link)) => {
                self.created = true;
                self.open_in_app(&link, window, cx);
                cx.emit(DismissEvent);
            }
            Ok(Sent::AlreadyOpen(link)) => self.already_open.push(link),
            Err(error) => {
                if let Some(error) = error.downcast_ref::<GithubError>() {
                    report_if_revoked(error, &self.signed_in.session, cx);
                }
                self.error = Some(clean_text(&git_error_shown(&error)));
            }
        }
        cx.notify();
    }

    /// Opens the pull request in its own tab, once this dialog is done with
    /// the workspace.
    pub(super) fn open_in_app(
        &self,
        link: &PullRequestLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = DetailKey {
            repository: self.base.clone(),
            number: link.number,
        };
        let workspace = self.workspace.clone();
        let SignedIn {
            backend,
            session,
            holder,
        } = self.signed_in.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    // The sign-in ends with the tab that holds it, so it goes
                    // where the user can see it.
                    if let Some(holder) = holder
                        && workspace.pane_for(&holder).is_none()
                    {
                        workspace.add_item_to_active_pane(
                            Box::new(holder),
                            None,
                            false,
                            window,
                            cx,
                        );
                    }
                    open_pull_request_detail(workspace, backend, session, key, window, cx);
                })
                .ok();
        });
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

fn draft_key(repository: &Entity<Repository>, route: &Route, cx: &App) -> (PathBuf, String) {
    let directory = repository.read(cx).work_directory_abs_path.to_path_buf();
    (directory, route.branch.clone())
}

/// The issue's title when the work is for one, else the last commit's.
fn first_title(issue: &Option<LinkedIssue>, repository: &Entity<Repository>, cx: &App) -> String {
    if let Some(issue) = issue {
        return clean_text(&issue.title);
    }
    repository
        .read(cx)
        .head_commit
        .as_ref()
        .and_then(|commit| commit.message.lines().next())
        .map(|subject| subject.trim().to_string())
        .unwrap_or_default()
}

/// Puts the repository's pull request template in the description, unless
/// something is there by the time it is read.
fn load_template(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<CreatePullRequestDialog>,
) -> Task<()> {
    let found = TEMPLATES.iter().find_map(|template| {
        let path = RepoPath::new(template).ok()?;
        let path = repository.read(cx).repo_path_to_project_path(&path, cx)?;
        let project = project.read(cx);
        // The text is about to be published, and a link in a repository
        // somebody else wrote may lead to a file of the user's.
        let is_plain = path.path.ancestors().all(|ancestor| {
            let ancestor = ProjectPath {
                worktree_id: path.worktree_id,
                path: ancestor.into(),
            };
            project
                .entry_for_path(&ancestor, cx)
                .is_some_and(|entry| !entry.is_external && entry.canonical_path.is_none())
        });
        is_plain.then_some(path)
    });
    let Some(path) = found else {
        return Task::ready(());
    };
    let buffer = project.update(cx, |project, cx| project.open_buffer(path, cx));
    cx.spawn_in(window, async move |this, cx| {
        let Some(buffer) = buffer.await.log_err() else {
            return;
        };
        let text = buffer.read_with(cx, |buffer, _| buffer.text());
        this.update_in(cx, |this, window, cx| {
            if this.body.read(cx).text(cx).is_empty() {
                if let Some((_, body)) = &mut this.filled_in {
                    *body = text.clone();
                }
                this.body
                    .update(cx, |body, cx| body.set_text(text, window, cx));
            }
        })
        .ok();
    })
}

#[cfg(test)]
#[path = "create_modal_tests.rs"]
mod tests;
