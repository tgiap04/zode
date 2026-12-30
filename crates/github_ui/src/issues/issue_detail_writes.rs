//! What an issue's tab writes: its title and description, its state, a
//! comment, labels, assignees and the milestone. Labels and assignees go
//! through GitHub's add/remove calls, never a whole-set replacement, so a
//! change someone made meanwhile is kept. After each write the issue is read
//! back and whatever GitHub silently ignored is said.

use std::collections::HashSet;
use std::future::Future;

use editor::Editor;
use futures::channel::oneshot;
use github::{
    Comment, GithubError, GithubFuture, GithubResult, GithubUser, Issue, IssueState, IssueUpdate,
    StateReason,
};
use gpui::{App, AppContext as _, Context, Entity, Window};
use workspace::notifications::NotificationId;
use workspace::{MultiWorkspace, Toast};

use crate::github_view::DetailKey;
use crate::github_view_session::{is_live_session, report_if_revoked, session_ended_message};
use crate::issues::IssueDetailView;
use crate::issues::assignee_picker::{AssigneePicker, AssigneePickerEvent, AssigneeSource};
use crate::issues::issue_detail_view::{IssueComment, IssueEdit};
use crate::issues::issue_editor::{beside_doubt, markdown_editor, single_line_editor};
use crate::issues::paged_reads::{MAX_OPTION_PAGES, options_note, read_pages};
use crate::markdown_composer::{MarkdownComposer, PreviewSource};
use crate::untrusted_text::reveal_hidden_characters;
use i18n::{mark, t, tr, translate};

pub(crate) const EDIT_CONFLICT: &str = mark(
    "Someone changed this issue on GitHub after you started editing. \
     It has been reloaded; your text is still here. Save again to replace their version.",
);

const SENT_COMMENT_AFTER_OLDER: &str = mark(
    "Your comment was sent. It shows after the older comments, once \
     “Load more comments” has read them.",
);

/// What a save came to.
enum SaveAnswer {
    /// The check found the issue changed, or could not be made.
    Stopped(GithubResult<Issue>),
    SessionEnded,
    Saved(GithubResult<Issue>),
}

/// Runs a write to its end even when the tab that asked for it is closed: the
/// task the tab keeps only waits for the answer. With the tab gone nobody
/// waits, and `unheard` is given the answer instead.
pub(crate) fn outliving_the_tab<T: 'static>(
    write: impl Future<Output = T> + 'static,
    unheard: impl FnOnce(T, &mut App) + 'static,
    cx: &Context<IssueDetailView>,
) -> oneshot::Receiver<T> {
    let (answer, answered) = oneshot::channel();
    cx.spawn(async move |tab, cx| {
        let result = write.await;
        // A closed tab's task is dropped only when the executor next comes to
        // it, so it can still be there to take an answer it will never show.
        let unsent = if tab.upgrade().is_none() {
            Some(result)
        } else {
            answer.send(result).err()
        };
        if let Some(result) = unsent {
            cx.update(|cx| unheard(result, cx));
        }
    })
    .detach();
    answered
}

impl DetailKey {
    /// Says why a write of a tab that has since been closed did not happen.
    pub(crate) fn report_closed_tab_failure(&self, message: &str, cx: &mut App) {
        let message = format!("{}#{}: {message}", self.repository, self.number);
        log::error!("{message}");
        let id = NotificationId::named(message.clone().into());
        for window in cx.windows() {
            let Some(window) = window.downcast::<MultiWorkspace>() else {
                continue;
            };
            let shown = window.update(cx, |multi_workspace, _, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    workspace.show_toast(Toast::new(id.clone(), message.clone()), cx);
                });
            });
            if let Err(error) = shown {
                log::error!("could not show that a write failed: {error:#}");
            }
        }
    }
}

impl IssueDetailView {
    pub(crate) fn report_unheard<T>(
        &self,
        describe: impl FnOnce(&GithubError) -> String + 'static,
    ) -> impl FnOnce(GithubResult<T>, &mut App) + 'static {
        let key = self.key.clone();
        let session = self.session.clone();
        move |result, cx| {
            if let Err(error) = result {
                report_if_revoked(&error, &session, cx);
                key.report_closed_tab_failure(&describe(&error), cx);
            }
        }
    }

    pub(crate) fn show_issue(&mut self, issue: Issue, cx: &mut Context<Self>) {
        let body = issue.body.clone().unwrap_or_default();
        self.body = Some(self.body_markdown(&body, cx));
        self.issue = Some(issue);
        self.issue_error = None;
        cx.notify();
    }

    /// The edit left open takes the issue's `updated_at` as its base, since
    /// this tab's own change moved it.
    pub(crate) fn rebase_edit(&mut self, issue: &Issue) {
        if let Some(edit) = &mut self.edit
            && !edit.saving
        {
            edit.base_updated_at = issue.updated_at.clone();
        }
    }

    /// What the label and milestone menus lack, when GitHub has more than
    /// were read.
    pub fn options_note(&self) -> Option<String> {
        options_note(
            self.labels_cut_short.then_some(self.labels.len()),
            self.milestones_cut_short.then_some(self.milestones.len()),
        )
    }

    pub fn write_error(&self) -> Option<&str> {
        self.write_error.as_deref()
    }

    pub fn write_notice(&self) -> Option<&str> {
        self.write_notice.as_deref()
    }

    pub fn comment_error(&self) -> Option<&str> {
        self.comment_error.as_deref()
    }

    pub fn edit_error(&self) -> Option<&str> {
        self.edit.as_ref().and_then(|edit| edit.error.as_deref())
    }

    /// A triage, state or type write, or the edit's save, is on its way;
    /// those controls wait for it.
    pub fn is_busy(&self) -> bool {
        self.writing || self.is_saving_edit()
    }

    pub fn is_saving_edit(&self) -> bool {
        self.edit.as_ref().is_some_and(|edit| edit.saving)
    }

    pub fn is_editing(&self) -> bool {
        self.edit.is_some()
    }

    /// The labels and milestones the menus offer. A failure leaves them
    /// empty; the issue itself reports errors.
    pub(crate) fn load_options(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let repository = self.key.repository.clone();
        self.options_task = Some(cx.spawn(async move |this, cx| {
            let labels = read_pages(MAX_OPTION_PAGES, usize::MAX, |cursor| {
                backend.list_labels(&repository, cursor)
            })
            .await;
            let milestones = read_pages(MAX_OPTION_PAGES, usize::MAX, |cursor| {
                backend.list_milestones(&repository, cursor)
            })
            .await;
            let viewer = backend.viewer().await;
            let permission = backend.repository_permission(&repository).await;
            let issue_types = backend.list_issue_types(&repository).await;
            this.update(cx, |this, cx| {
                for error in [
                    labels.as_ref().err(),
                    milestones.as_ref().err(),
                    viewer.as_ref().err(),
                    permission.as_ref().err(),
                    issue_types.as_ref().err(),
                ]
                .into_iter()
                .flatten()
                {
                    this.note_error(error, cx);
                }
                match permission {
                    Ok(permission) => this.permission = permission,
                    Err(error) => log::info!("could not read the account's role: {error}"),
                }
                match issue_types {
                    Ok(issue_types) => this.issue_types = issue_types,
                    Err(error) => {
                        log::info!("could not read the repository's issue types: {error}")
                    }
                }
                match viewer {
                    Ok(viewer) => this.login = Some(viewer.login.into()),
                    Err(error) => log::info!("could not read the signed-in account: {error}"),
                }
                match labels {
                    Ok(read) => {
                        this.labels = read.items;
                        this.labels_cut_short = read.cut_short;
                    }
                    Err(error) => log::info!("could not read the repository's labels: {error}"),
                }
                match milestones {
                    Ok(read) => {
                        this.milestones = read.items;
                        this.milestones_cut_short = read.cut_short;
                    }
                    Err(error) => log::info!("could not read the repository's milestones: {error}"),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(issue) = &self.issue else {
            return;
        };
        if self.edit.is_some() {
            return;
        }
        let body = issue.body.as_deref().unwrap_or_default();
        let edit = self.new_edit(&issue.title, body, issue.updated_at.clone(), window, cx);
        self.edit = Some(edit);
        cx.notify();
    }

    fn new_edit(
        &self,
        title: &str,
        body: &str,
        base_updated_at: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> IssueEdit {
        let languages = self.languages.clone();
        let body = markdown_editor(8, t("Description (markdown)"), body, languages, window, cx);
        let source = PreviewSource {
            repository: self.key.repository.clone(),
            backend: self.backend.clone(),
            session: self.session.clone(),
        };
        let description = cx.new(|_| MarkdownComposer::new(body.clone(), source));
        IssueEdit {
            title: single_line_editor(t("Title"), title, window, cx),
            body,
            description,
            base_updated_at,
            error: None,
            saving: false,
        }
    }

    /// A write asked for from this tab has not been answered. Replaced by
    /// another tab before then, what was written or changed could be sent a
    /// second time.
    pub(crate) fn is_writing(&self) -> bool {
        self.sending_comment || self.is_busy() || self.epic.writing
    }

    /// Takes over what was being written in `previous`, the tab this one
    /// replaces: the comment in its box, and the title and description of an
    /// open edit. The boxes are made again, for this tab's sign-in. The edit
    /// keeps the `updated_at` it was begun on, so that what someone changed
    /// meanwhile is still noticed before it is overwritten.
    pub(crate) fn take_draft(
        &mut self,
        previous: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = previous.read(cx);
        let comment = previous
            .comment_editor
            .as_ref()
            .map(|editor| editor.read(cx).text(cx))
            .filter(|comment| !comment.is_empty());
        let in_doubt = previous.comment_in_doubt.clone();
        let edit = previous.edit.as_ref().map(|edit| {
            (
                edit.title.read(cx).text(cx),
                edit.body.read(cx).text(cx),
                edit.base_updated_at.clone(),
            )
        });
        if let Some(comment) = comment {
            let editor = self.comment_editor(window, cx);
            editor.update(cx, |editor, cx| editor.set_text(comment, window, cx));
            self.comment_error = in_doubt.clone();
            self.comment_in_doubt = in_doubt;
        }
        if let Some((title, body, base_updated_at)) = edit {
            self.edit = Some(self.new_edit(&title, &body, base_updated_at, window, cx));
        }
    }

    pub fn cancel_editing(&mut self, cx: &mut Context<Self>) {
        if self.edit.as_ref().is_some_and(|edit| !edit.saving) {
            self.edit = None;
            cx.notify();
        }
    }

    /// Saves the title and description. Reads the issue first and stops if
    /// it changed since editing began: best effort, since GitHub has no
    /// conditional update, but it catches the common case without losing
    /// either side's text.
    pub fn save_edit(&mut self, cx: &mut Context<Self>) {
        if self.edit.as_ref().is_none_or(|edit| edit.saving) || !self.check_session(cx) {
            return;
        }
        let Some(edit) = &mut self.edit else {
            return;
        };
        let title = edit.title.read(cx).text(cx).trim().to_string();
        if title.is_empty() {
            edit.error = Some(t("A title is required.").to_string());
            cx.notify();
            return;
        }
        let body = edit.body.read(cx).text(cx);
        let base = edit.base_updated_at.clone();
        edit.saving = true;
        edit.error = None;
        let backend = self.backend.clone();
        let key = self.key.clone();
        let mark = self.supersede_issue_reads();
        let session = self.session.clone();
        let app = cx.to_async();
        let save = async move {
            let current = backend.issue(&key.repository, key.number).await;
            if !current
                .as_ref()
                .is_ok_and(|current| current.updated_at == base)
            {
                return SaveAnswer::Stopped(current);
            }
            // A sign-out may land while the issue is read again.
            if !app.update(|cx| is_live_session(&session, cx)) {
                return SaveAnswer::SessionEnded;
            }
            let update = IssueUpdate {
                title: Some(title),
                body: Some(body),
                ..IssueUpdate::default()
            };
            SaveAnswer::Saved(
                backend
                    .update_issue(&key.repository, key.number, update)
                    .await,
            )
        };
        let saved = outliving_the_tab(save, self.report_unheard_save(), cx);
        self.edit_task = Some(cx.spawn(async move |this, cx| {
            let Ok(answer) = saved.await else {
                return;
            };
            this.update(cx, |this, cx| match answer {
                SaveAnswer::Stopped(current) => this.edit_stopped(current, mark, cx),
                SaveAnswer::SessionEnded => {
                    if let Some(edit) = &mut this.edit {
                        edit.saving = false;
                        edit.error = Some(session_ended_message("issue"));
                        cx.notify();
                    }
                }
                SaveAnswer::Saved(Ok(issue)) => {
                    this.edit = None;
                    // What the save answered is newer than any Reload asked
                    // for before it landed.
                    this.supersede_issue_reads();
                    this.show_issue(issue, cx);
                }
                SaveAnswer::Saved(Err(error)) => {
                    this.note_error(&error, cx);
                    if let Some(edit) = &mut this.edit {
                        edit.saving = false;
                        edit.error = Some(tr!("Could not save: {error}", error));
                    }
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn report_unheard_save(&self) -> impl FnOnce(SaveAnswer, &mut App) + 'static {
        let key = self.key.clone();
        let session = self.session.clone();
        move |answer, cx| {
            let message = match answer {
                SaveAnswer::Stopped(Ok(_)) => {
                    t("Not saved: someone changed this issue on GitHub after you started editing.")
                        .to_string()
                }
                SaveAnswer::Stopped(Err(error)) => {
                    report_if_revoked(&error, &session, cx);
                    tr!("Could not check the issue before saving: {error}", error)
                }
                SaveAnswer::SessionEnded => tr!(
                    "Could not save: {error}",
                    error = session_ended_message("issue")
                ),
                SaveAnswer::Saved(Err(error)) => {
                    report_if_revoked(&error, &session, cx);
                    tr!("Could not save: {error}", error)
                }
                SaveAnswer::Saved(Ok(_)) => return,
            };
            key.report_closed_tab_failure(&message, cx);
        }
    }

    /// The edit could not go ahead: the check failed, or found the issue
    /// changed. The text being edited stays.
    fn edit_stopped(
        &mut self,
        current: github::GithubResult<Issue>,
        mark: u64,
        cx: &mut Context<Self>,
    ) {
        let message = match current {
            Ok(current) => {
                let updated_at = current.updated_at.clone();
                // A Reload asked for since the check is the newer answer.
                if self.is_latest_issue_read(mark) {
                    self.show_issue(current, cx);
                }
                if let Some(edit) = &mut self.edit {
                    edit.base_updated_at = updated_at;
                }
                translate(EDIT_CONFLICT).to_string()
            }
            Err(error) => {
                self.note_error(&error, cx);
                tr!("Could not check the issue before saving: {error}", error)
            }
        };
        if let Some(edit) = &mut self.edit {
            edit.saving = false;
            edit.error = Some(message);
        }
        cx.notify();
    }

    pub fn close(&mut self, reason: StateReason, window: &mut Window, cx: &mut Context<Self>) {
        self.set_state(IssueState::Closed, reason, window, cx);
    }

    pub fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_state(IssueState::Open, StateReason::Reopened, window, cx);
    }

    fn set_state(
        &mut self,
        state: IssueState,
        reason: StateReason,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let update = IssueUpdate {
            state: Some(state),
            state_reason: Some(reason),
            ..IssueUpdate::default()
        };
        if !self.ready_to_write(cx) {
            return;
        }
        let write = self
            .backend
            .update_issue(&self.key.repository, self.key.number, update);
        let what = match state {
            IssueState::Open => "reopening",
            IssueState::Closed => "closing",
        };
        self.write_and_read_back(write, None, window, cx, move |issue| {
            (issue.state != state).then(|| what.to_string())
        });
    }

    pub fn add_label(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready_to_write(cx) {
            return;
        }
        let write =
            self.backend
                .add_labels(&self.key.repository, self.key.number, vec![name.clone()]);
        self.write_and_read_back(write, None, window, cx, move |issue| {
            (!issue.labels.iter().any(|label| label.name == name))
                .then(|| tr!("the label “{name}”", name = reveal_hidden_characters(&name)))
        });
    }

    pub fn remove_label(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready_to_write(cx) {
            return;
        }
        let write = self
            .backend
            .remove_label(&self.key.repository, self.key.number, name.clone());
        self.write_and_read_back(write, None, window, cx, move |issue| {
            issue
                .labels
                .iter()
                .any(|label| label.name == name)
                .then(|| {
                    tr!(
                        "removing the label “{name}”",
                        name = reveal_hidden_characters(&name)
                    )
                })
        });
    }

    /// Assigns `user`, or unassigns them when the issue already has them.
    pub fn toggle_assignee(
        &mut self,
        user: GithubUser,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let assigned = self
            .issue
            .as_ref()
            .is_some_and(|issue| issue.assignees.contains(&user.login));
        if assigned {
            self.remove_assignee(user.login, window, cx);
        } else {
            self.add_assignees(vec![user.login], None, window, cx);
        }
    }

    pub fn add_assignees(
        &mut self,
        logins: Vec<String>,
        field: Option<Entity<Editor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready_to_write(cx) {
            return;
        }
        let write =
            self.backend
                .add_assignees(&self.key.repository, self.key.number, logins.clone());
        self.write_and_read_back(write, field, window, cx, move |issue| {
            let missing = logins
                .iter()
                .filter(|wanted| {
                    !issue
                        .assignees
                        .iter()
                        .any(|login| login.eq_ignore_ascii_case(wanted))
                })
                .map(|login| format!("@{}", reveal_hidden_characters(login)))
                .collect::<Vec<_>>();
            (!missing.is_empty()).then(|| tr!("assigning {people}", people = missing.join(", ")))
        });
    }

    pub fn remove_assignee(&mut self, login: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready_to_write(cx) {
            return;
        }
        let write = self.backend.remove_assignees(
            &self.key.repository,
            self.key.number,
            vec![login.clone()],
        );
        self.write_and_read_back(write, None, window, cx, move |issue| {
            issue.assignees.contains(&login).then(|| {
                tr!(
                    "unassigning @{login}",
                    login = reveal_hidden_characters(&login)
                )
            })
        });
    }

    /// `None` clears the milestone.
    pub fn set_milestone(
        &mut self,
        milestone: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready_to_write(cx) {
            return;
        }
        let write = self
            .backend
            .set_milestone(&self.key.repository, self.key.number, milestone);
        self.write_and_read_back(write, None, window, cx, move |issue| {
            (issue.milestone.as_ref().map(|milestone| milestone.number) != milestone)
                .then(|| t("the milestone").to_string())
        });
    }

    /// Runs one write, reads the issue back, and says what GitHub did not
    /// apply according to `not_applied`. `field` is emptied on success.
    pub(crate) fn write_and_read_back<T: Send + 'static>(
        &mut self,
        write: GithubFuture<T>,
        field: Option<Entity<Editor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        not_applied: impl FnOnce(&Issue) -> Option<String> + 'static,
    ) {
        self.writing = true;
        self.write_error = None;
        self.write_notice = None;
        let backend = self.backend.clone();
        let key = self.key.clone();
        let written =
            outliving_the_tab(write, self.report_unheard(|error| format!("{error:#}")), cx);
        self.write_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(written) = written.await else {
                return;
            };
            let read_back = match &written {
                // Any Reload still on its way was asked for before the
                // change landed; it is dropped, and one asked for from here
                // on is newer than the read-back.
                Ok(_) => match this.update(cx, |this, _| this.supersede_issue_reads()) {
                    Ok(mark) => Some((mark, backend.issue(&key.repository, key.number).await)),
                    Err(_) => None,
                },
                Err(_) => None,
            };
            this.update_in(cx, |this, window, cx| {
                this.writing = false;
                match (written, read_back) {
                    (Err(error), _) => {
                        this.note_error(&error, cx);
                        this.write_error = Some(format!("{error:#}"));
                    }
                    (Ok(_), Some((mark, Ok(issue)))) => {
                        // A refusal shown while this write was on its way is
                        // over.
                        this.write_error = None;
                        if let Some(field) = field {
                            field.update(cx, |field, cx| field.clear(window, cx));
                        }
                        this.write_notice = not_applied(&issue).map(|what| this.not_applied(&what));
                        // This tab's own change moved `updated_at`; an edit
                        // left open must not take it for someone else's.
                        this.rebase_edit(&issue);
                        if this.is_latest_issue_read(mark) {
                            this.show_issue(issue, cx);
                        }
                    }
                    (Ok(_), read_back) => {
                        let error = read_back.and_then(|(_, read_back)| read_back.err());
                        this.write_error = Some(match error {
                            Some(error) => {
                                this.note_error(&error, cx);
                                tr!("Saved, but could not read the issue back: {error}", error)
                            }
                            None => t("Saved, but could not read the issue back").to_string(),
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// One triage write at a time, since a second would race the first's
    /// read-back, and none once the session is over. The edit's save runs
    /// on its own task, so neither cancels the other; the controls still
    /// wait for it (see [`Self::is_busy`]).
    pub(crate) fn ready_to_write(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.check_session(cx) {
            return false;
        }
        if self.writing {
            self.write_error =
                Some(t("A change is still being saved. Try again once it finishes.").into());
            cx.notify();
            return false;
        }
        // The save reads the issue back over whatever this would change.
        if self.is_saving_edit() {
            self.write_error =
                Some(t("Wait until the title and description are saved, then try again.").into());
            cx.notify();
            return false;
        }
        true
    }

    fn not_applied(&self, what: &str) -> String {
        let who = self
            .login
            .as_ref()
            .map_or(t("This account").to_string(), |login| {
                format!("@{}", reveal_hidden_characters(login))
            });
        tr!(
            "GitHub did not apply {what}. {who} may not have permission to triage issues in {repository}.",
            what,
            who,
            repository = self.key.repository
        )
    }

    pub(crate) fn comment_editor(&mut self, window: &mut Window, cx: &mut App) -> Entity<Editor> {
        if let Some(editor) = &self.comment_editor {
            return editor.clone();
        }
        let placeholder = t("Leave a comment (markdown). ⌘↩ or Ctrl-↩ sends it.");
        let editor = markdown_editor(3, placeholder, "", self.languages.clone(), window, cx);
        let source = PreviewSource {
            repository: self.key.repository.clone(),
            backend: self.backend.clone(),
            session: self.session.clone(),
        };
        self.comment_composer =
            Some(cx.new(|_| MarkdownComposer::new(editor.clone(), source).unframed()));
        self.comment_editor = Some(editor.clone());
        editor
    }

    pub(crate) fn comment_composer(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<MarkdownComposer>> {
        self.comment_editor(window, cx);
        self.comment_composer.clone()
    }

    /// The assignee search, made on first draw since it needs a window.
    pub(crate) fn assignee_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AssigneePicker> {
        if let Some((picker, _)) = &self.assignee_picker {
            return picker.clone();
        }
        let source = AssigneeSource {
            backend: self.backend.clone(),
            repository: self.key.repository.clone(),
            session: self.session.clone(),
        };
        let picker = cx.new(|cx| AssigneePicker::new(source, window, cx));
        let subscription = cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &AssigneePickerEvent, window, cx| {
                let AssigneePickerEvent::Picked(user) = event;
                this.toggle_assignee(user.clone(), window, cx);
            },
        );
        self.assignee_picker = Some((picker.clone(), subscription));
        picker
    }

    /// Sends what is in the comment box. The box is emptied only once GitHub
    /// has the comment; on failure the text stays and the error shows under
    /// it.
    pub fn send_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.comment_editor.clone() else {
            return;
        };
        let text = editor.read(cx).text(cx);
        if self.sending_comment || text.trim().is_empty() || !self.check_session(cx) {
            return;
        }
        self.sending_comment = true;
        self.comment_error = None;
        let backend = self.backend.clone();
        let key = self.key.clone();
        let sent = outliving_the_tab(
            backend.add_comment(&key.repository, key.number, text.clone()),
            self.report_unheard(|error| tr!("Could not send the comment: {error}", error)),
            cx,
        );
        self.comment_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(sent) = sent.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.sending_comment = false;
                match sent {
                    Ok(comment) => {
                        this.comment_in_doubt = None;
                        // Typing went on while the comment was on its way:
                        // that text is not the comment just sent.
                        if editor.read(cx).text(cx) == text {
                            editor.update(cx, |editor, cx| editor.clear(window, cx));
                            if let Some(composer) = &this.comment_composer {
                                composer.update(cx, |composer, cx| composer.back_to_write(cx));
                            }
                        }
                        this.show_sent_comment(comment, cx);
                        // Commenting moved the issue's `updated_at`.
                        this.refresh_issue_after_own_write(cx);
                    }
                    Err(error) => {
                        this.note_error(&error, cx);
                        let message = tr!("Could not send the comment: {error}", error);
                        if error.may_have_been_applied() {
                            this.comment_in_doubt = Some(message.clone());
                        }
                        this.comment_error =
                            Some(beside_doubt(message, this.comment_in_doubt.as_deref()));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Puts a comment GitHub has just accepted where it belongs, last.
    fn show_sent_comment(&mut self, comment: Comment, cx: &mut Context<Self>) {
        if let Some(issue) = &mut self.issue {
            issue.comment_count += 1;
        }
        if self.loading_comments && self.loading_more_comments {
            // Reading the first page again would drop the pages read since;
            // the page on its way is let finish, and the comment placed after.
            self.sent_during_load_more.push(comment);
        } else if self.loading_comments {
            // The read on its way may have been made before the comment
            // existed; reading the first page again has it.
            self.fetch_comments(None, cx);
        } else if self.next_comment_cursor.is_some() {
            // Older comments are still unread: shown now, it would sit before
            // them. Load more reaches it in its place.
            self.write_notice = Some(translate(SENT_COMMENT_AFTER_OLDER).to_string());
        } else {
            let body = self.markdown(&comment.body, cx);
            self.comments.push(IssueComment { comment, body });
        }
    }

    /// A "Load more" that was on its way when comments were sent has landed:
    /// on the last page they come last, else they show once Load more
    /// reaches them.
    pub(crate) fn place_comments_sent_during_load_more(
        &mut self,
        known: &mut HashSet<u64>,
        cx: &mut Context<Self>,
    ) {
        if self.sent_during_load_more.is_empty() {
            return;
        }
        if self.next_comment_cursor.is_some() {
            self.sent_during_load_more.clear();
            self.write_notice = Some(translate(SENT_COMMENT_AFTER_OLDER).to_string());
            return;
        }
        for comment in std::mem::take(&mut self.sent_during_load_more) {
            if known.insert(comment.id) {
                let body = self.markdown(&comment.body, cx);
                self.comments.push(IssueComment { comment, body });
            }
        }
    }
}
