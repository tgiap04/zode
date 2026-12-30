mod file_diffs;
mod file_diffs_render;
mod lifecycle;
mod pending_review;
mod pending_review_render;
mod reactions;
mod review_threads;
mod review_threads_render;

use std::collections::HashSet;
use std::sync::Arc;

use editor::Editor;
use futures::channel::oneshot;
use github::{
    Comment, GithubBackend, GithubError, PullRequestDetails, Reactions, RepositoryVisibility,
};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Task, WeakEntity, Window,
};
use i18n::{mark, t, tr};
use language::LanguageRegistry;
use project::Project;
use ui::IconName;
use workspace::Workspace;
use workspace::item::Item;

use ui::design_metrics::github::CARD_BODY_TEXT_SIZE;

use crate::github_markdown::GithubMarkdown;
use crate::github_view::{DetailKey, ProjectAccess};
use crate::github_view_session::{
    SessionStamp, is_live_session, observe_session, replace_stale_tab, report_if_revoked,
    session_ended_message,
};
use crate::issues::issue_editor::beside_doubt;
use crate::issues::{markdown_editor, target_line};
use crate::markdown_composer::{MarkdownComposer, PreviewSource};
use crate::pull_requests::merge_modal::{
    MergeAvailability, MergeDialog, merge_availability, merge_request,
};
use crate::pull_requests::pr_labels::short_oid;
use crate::untrusted_text::reveal_hidden_characters;

pub(crate) use lifecycle::Change;

use file_diffs::FileDiffs;
use github::PullRequestStack;
use lifecycle::StateChange;
use pending_review::PendingReview;
use reactions::ReactionBoard;
use review_threads::ReviewThreads;

/// The page of the pull request a tab strip shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PullRequestTab {
    #[default]
    Conversation,
    Commits,
    Checks,
    Files,
}

pub(crate) struct PullRequestComment {
    pub comment: Comment,
    pub body: Entity<GithubMarkdown>,
}

/// One pull request in its own tab: found again by its [`DetailKey`], never
/// restored at start-up. Comments are read a page at a time.
pub struct PullRequestDetailView {
    pub(crate) key: DetailKey,
    pub(crate) backend: Arc<dyn GithubBackend>,
    pub(crate) project: WeakEntity<Project>,
    pub(crate) access: ProjectAccess,
    pub(crate) focus_handle: FocusHandle,
    /// The signed-in account, named in the header and the merge dialog.
    pub(crate) login: Option<SharedString>,
    pub(crate) visibility: Option<RepositoryVisibility>,
    pub(crate) visibility_error: Option<String>,
    visibility_task: Option<Task<()>>,
    /// The sign-in this tab was opened under, as its opener had it; once it
    /// ends, the backend held here is not the account the GitHub tab shows.
    pub(crate) session: SessionStamp,
    _session_subscription: gpui::Subscription,
    pub(crate) details: Option<PullRequestDetails>,
    pub(crate) body: Option<Entity<GithubMarkdown>>,
    pub(crate) error: Option<GithubError>,
    pub(crate) comments: Vec<PullRequestComment>,
    pub(crate) next_comment_cursor: Option<String>,
    pub(crate) comments_error: Option<GithubError>,
    pub(crate) loading_comments: bool,
    pub(crate) reactions: ReactionBoard,
    pub(crate) review_threads: ReviewThreads,
    pub(crate) file_diffs: FileDiffs,
    pub(crate) review: PendingReview,
    load_counter: u64,
    awaited_details: u64,
    awaited_comments: u64,
    details_task: Option<Task<()>>,
    comments_task: Option<Task<()>>,
    login_task: Option<Task<()>>,
    pub(crate) languages: Option<Arc<LanguageRegistry>>,
    pub(crate) comment_editor: Option<Entity<Editor>>,
    /// Write and Preview tabs and the toolbar, around `comment_editor`.
    pub(crate) comment_composer: Option<Entity<MarkdownComposer>>,
    pub(crate) comment_error: Option<String>,
    /// What a comment failed with when GitHub may have it all the same,
    /// until one goes through: it goes with the text to a tab that replaces
    /// this one.
    pub(crate) comment_in_doubt: Option<String>,
    pub(crate) sending_comment: bool,
    pub(crate) comment_task: Option<Task<()>>,
    pub(crate) tab: PullRequestTab,
    state_change: StateChange,
    /// Why the last close or reopen did not happen.
    pub(crate) state_error: Option<String>,
    pub(crate) lifecycle_error: Option<String>,
    stack: Option<PullRequestStack>,
    pub(crate) stack_error: Option<String>,
    stack_task: Option<Task<()>>,
    state_task: Option<Task<()>>,
    pub(crate) checkout: crate::pull_requests::pr_detail_checkout::CheckoutState,
    pub(crate) branch_editor: Option<Entity<Editor>>,
    pub(crate) checkout_task: Option<Task<()>>,
    /// Reading the failing checks' logs for an agent.
    pub(crate) fixing_checks: Option<Task<()>>,
    /// The head commit shown when the fork warning was accepted: the code the
    /// user agreed to run, whatever a reload shows afterwards.
    pub(crate) accepted_fork_head: Option<String>,
    /// Where git's password prompt is shown during a checkout's fetch.
    pub(crate) workspace: WeakEntity<Workspace>,
    /// How wide the page was last drawn: too narrow for the sidebar beside
    /// the conversation, it goes below.
    pub(crate) page_width: crate::measured_width::MeasuredWidth,
}

pub enum PullRequestDetailEvent {}

impl EventEmitter<PullRequestDetailEvent> for PullRequestDetailView {}

impl Focusable for PullRequestDetailView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for PullRequestDetailView {
    type Event = PullRequestDetailEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        match &self.details {
            Some(details) => format!(
                "#{} {}",
                details.pull_request.number,
                reveal_hidden_characters(&details.pull_request.title)
            )
            .into(),
            None => format!("#{}", self.key.number).into(),
        }
    }

    fn tab_tooltip_text(&self, _cx: &App) -> Option<SharedString> {
        Some(format!("{}#{}", self.key.repository, self.key.number).into())
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<ui::Icon> {
        Some(ui::Icon::new(IconName::GitBranch))
    }

    /// Closing drops the tab, and with it the tasks of its writes: it is held
    /// until they have ended, and what they could not do is said outside it.
    fn on_removed(&self, cx: &mut Context<Self>) {
        if !self.is_writing() {
            return;
        }
        let tab = cx.entity();
        let mut already_shown = self.write_failures();
        let (ended, end) = oneshot::channel();
        let mut ended = Some(ended);
        let subscription = cx.observe_self(move |this, _| {
            if !this.is_writing()
                && let Some(ended) = ended.take()
            {
                ended.send(()).ok();
            }
        });
        cx.spawn(async move |_, cx| {
            end.await.ok();
            drop(subscription);
            cx.update(|cx| {
                // Moved to another pane, it was taken out of one and is
                // still there to say it.
                let open = tab
                    .read(cx)
                    .workspace
                    .upgrade()
                    .is_some_and(|workspace| workspace.read(cx).pane_for(&tab).is_some());
                if open {
                    return;
                }
                let key = tab.read(cx).key.clone();
                // Counted off rather than looked up: a write that was still
                // on its way may fail in the words of one already shown.
                for failure in tab.read(cx).write_failures() {
                    match already_shown.iter().position(|shown| *shown == failure) {
                        Some(shown) => {
                            already_shown.swap_remove(shown);
                        }
                        None => key.report_closed_tab_failure(&failure, cx),
                    }
                }
            });
        })
        .detach();
    }
}

/// Brings the pull request's tab forward, or opens one under `session`, the
/// opener's, and reads it.
pub fn open_pull_request_detail(
    workspace: &mut Workspace,
    backend: Arc<dyn GithubBackend>,
    session: SessionStamp,
    key: DetailKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<PullRequestDetailView> {
    // Collected first: `items_of_type` borrows the workspace and
    // `activate_item` needs it back.
    let existing = workspace
        .items_of_type::<PullRequestDetailView>(cx)
        .find(|view| view.read(cx).key == key);
    // A write on its way when the sign-in ended is waited for in its own tab.
    if let Some(existing) = &existing
        && (!existing.read(cx).session_ended(cx) || existing.read(cx).is_writing())
    {
        workspace.activate_item(existing, true, true, window, cx);
        return existing.clone();
    }
    let project = workspace.project().clone();
    let access = ProjectAccess::of(project.read(cx));
    let languages = project.read(cx).languages().clone();
    let workspace_handle = cx.entity().downgrade();
    let view = cx.new(|cx| {
        let mut view =
            PullRequestDetailView::new(key, backend, session, project.downgrade(), access, cx);
        view.languages = Some(languages);
        view.workspace = workspace_handle;
        if let Some(previous) = &existing {
            view.take_draft(previous, window, cx);
        }
        view.reload(cx);
        view
    });
    match existing {
        Some(stale) => replace_stale_tab(workspace, &stale, &view, window, cx),
        None => workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx),
    }
    view
}

impl PullRequestDetailView {
    /// Silent until [`Self::reload`].
    pub fn new(
        key: DetailKey,
        backend: Arc<dyn GithubBackend>,
        session: SessionStamp,
        project: WeakEntity<Project>,
        access: ProjectAccess,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            key,
            backend,
            project,
            access,
            focus_handle: cx.focus_handle(),
            login: None,
            visibility: None,
            visibility_error: None,
            visibility_task: None,
            session,
            _session_subscription: observe_session(cx),
            details: None,
            body: None,
            error: None,
            comments: Vec::new(),
            next_comment_cursor: None,
            comments_error: None,
            loading_comments: false,
            reactions: Default::default(),
            review_threads: Default::default(),
            file_diffs: Default::default(),
            review: Default::default(),
            load_counter: 0,
            awaited_details: 0,
            awaited_comments: 0,
            details_task: None,
            comments_task: None,
            login_task: None,
            languages: None,
            comment_editor: None,
            comment_composer: None,
            comment_error: None,
            comment_in_doubt: None,
            sending_comment: false,
            comment_task: None,
            tab: PullRequestTab::default(),
            state_change: StateChange::default(),
            state_error: None,
            lifecycle_error: None,
            stack: None,
            stack_error: None,
            stack_task: None,
            state_task: None,
            checkout: Default::default(),
            branch_editor: None,
            checkout_task: None,
            fixing_checks: None,
            accepted_fork_head: None,
            workspace: WeakEntity::new_invalid(),
            page_width: Default::default(),
        }
    }

    pub fn key(&self) -> &DetailKey {
        &self.key
    }

    /// A write asked for from this tab has not been answered.
    fn is_writing(&self) -> bool {
        self.sending_comment
            || self.state_change == StateChange::Sending
            || self.review.sending.is_some()
            || self.reactions.is_writing()
            || !self.file_diffs.marking.is_empty()
            || self
                .review_threads
                .controls
                .values()
                .any(|controls| controls.sending.is_some() || controls.resolving.is_some())
    }

    /// What the tab says its writes could not do.
    fn write_failures(&self) -> Vec<String> {
        // A review held back because the head moved sets no error: the page
        // shows both commits, which a closed tab has to say in words.
        let moved = self.review.moved.as_ref().map(|moved| {
            tr!(
                "Nothing was sent. The pull request moved on: its head is now {head}, and \
                 your review is of {commit}.",
                head = short_oid(&moved.head),
                commit = short_oid(&moved.commit)
            )
        });
        [
            &self.comment_error,
            &self.state_error,
            &self.lifecycle_error,
            &self.review.error,
        ]
        .into_iter()
        .flatten()
        .chain(
            self.review_threads
                .controls
                .values()
                .filter_map(|controls| controls.error.as_ref()),
        )
        .chain(self.reactions.errors())
        .chain(self.file_diffs.mark_errors.values())
        .cloned()
        .chain(moved)
        .collect()
    }

    pub fn details(&self) -> Option<&PullRequestDetails> {
        self.details.as_ref()
    }

    pub fn comments(&self) -> impl Iterator<Item = &Comment> {
        self.comments.iter().map(|comment| &comment.comment)
    }

    pub fn has_more_comments(&self) -> bool {
        self.next_comment_cursor.is_some()
    }

    pub fn comment_error(&self) -> Option<&str> {
        self.comment_error.as_deref()
    }

    /// Why the last close or reopen did not happen.
    pub fn state_error(&self) -> Option<&str> {
        self.state_error.as_deref()
    }

    /// Built from the key rather than taken from the answer.
    pub fn page_url(&self) -> String {
        format!(
            "https://github.com/{}/pull/{}",
            self.key.repository, self.key.number
        )
    }

    pub fn open_on_github(&self, cx: &mut App) {
        cx.open_url(&self.page_url());
    }

    /// `@login → owner/repo (visibility)`: who writes, and where, from this
    /// tab's comment, merge and checkout. A link can open a pull request of
    /// a repository other than the one picked in the GitHub tab.
    pub fn target_line(&self) -> Option<String> {
        let login = self.login.as_deref()?;
        Some(target_line(login, &self.key.repository, self.visibility))
    }

    /// The account this tab was opened under is gone: signed out, refused,
    /// or replaced by another.
    pub fn session_ended(&self, cx: &App) -> bool {
        !is_live_session(&self.session, cx)
    }

    /// Hands a refused token to the GitHub tab.
    pub(crate) fn note_error(&self, error: &GithubError, cx: &mut App) {
        report_if_revoked(error, &self.session, cx);
    }

    /// `false`, with the reason shown, once the session is over.
    fn check_session(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.session_ended(cx) {
            return true;
        }
        self.comment_error = Some(beside_doubt(
            session_ended_message(mark("pull request")),
            self.comment_in_doubt.as_deref(),
        ));
        cx.notify();
        false
    }

    fn read_visibility(&mut self, cx: &mut Context<Self>) {
        self.visibility_error = None;
        let backend = self.backend.clone();
        let repository = self.key.repository.clone();
        self.visibility_task = Some(cx.spawn(async move |this, cx| {
            let visibility = backend.repository_visibility(&repository).await;
            this.update(cx, |this, cx| {
                match visibility {
                    Ok(visibility) => this.visibility = Some(visibility),
                    Err(error) => {
                        this.note_error(&error, cx);
                        this.visibility_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn merge_availability(&self) -> Option<MergeAvailability> {
        self.details.as_ref().map(merge_availability)
    }

    /// The pull request, its first page of comments, its review threads, and
    /// who is signed in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_details(cx);
        self.fetch_comments(None, cx);
        self.reload_review_threads(cx);
        if self.visibility.is_none() {
            self.read_visibility(cx);
        }
        if self.login.is_none() && self.login_task.is_none() {
            let backend = self.backend.clone();
            self.login_task = Some(cx.spawn(async move |this, cx| {
                let viewer = backend.viewer().await;
                this.update(cx, |this, cx| {
                    match viewer {
                        Ok(viewer) => this.login = Some(viewer.login.into()),
                        Err(error) => {
                            this.note_error(&error, cx);
                            log::info!("could not read the signed-in account: {error}");
                        }
                    }
                    this.login_task = None;
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    /// A read of the pull request's details is out.
    pub(crate) fn is_reloading(&self) -> bool {
        self.details_task.is_some()
    }

    fn reload_details(&mut self, cx: &mut Context<Self>) {
        let load = self.next_load();
        self.awaited_details = load;
        let since = self.reactions.now();
        let backend = self.backend.clone();
        let key = self.key.clone();
        self.details_task = Some(cx.spawn(async move |this, cx| {
            let details = backend
                .pull_request_details(&key.repository, key.number)
                .await;
            this.update(cx, |this, cx| {
                if this.awaited_details != load {
                    return;
                }
                this.details_task = None;
                match details {
                    Ok(details) => {
                        let unchanged_body = this
                            .details
                            .as_ref()
                            .is_some_and(|shown| shown.body == details.body);
                        if !unchanged_body {
                            this.body = Some(this.body_markdown(&details.body, cx));
                        }
                        this.reactions.merge(
                            &details.pull_request.id,
                            details.reactions.clone(),
                            since,
                        );
                        this.details = Some(details);
                        this.error = None;
                        if this.state_change == StateChange::Unread {
                            this.state_change = StateChange::Idle;
                        }
                        this.sync_file_diffs(cx);
                        this.reload_stack(cx);
                    }
                    Err(error) => {
                        this.note_error(&error, cx);
                        this.error = Some(error);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn load_more_comments(&mut self, cx: &mut Context<Self>) {
        if let Some(cursor) = self.next_comment_cursor.clone()
            && !self.loading_comments
        {
            self.fetch_comments(Some(cursor), cx);
        }
    }

    fn next_load(&mut self) -> u64 {
        self.load_counter = self.load_counter.wrapping_add(1).max(1);
        self.load_counter
    }

    pub(crate) fn markdown(&self, source: &str, cx: &mut Context<Self>) -> Entity<GithubMarkdown> {
        let repository = self.key.repository.clone();
        let backend = self.backend.clone();
        let session = self.session.clone();
        cx.new(|cx| GithubMarkdown::new(source, &repository, backend, session, cx))
    }

    /// The text of the issue or pull request itself, set a little larger than
    /// a comment.
    pub(crate) fn body_markdown(
        &self,
        source: &str,
        cx: &mut Context<Self>,
    ) -> Entity<GithubMarkdown> {
        let repository = self.key.repository.clone();
        let backend = self.backend.clone();
        let session = self.session.clone();
        cx.new(|cx| {
            GithubMarkdown::new(source, &repository, backend, session, cx)
                .with_text_size(CARD_BODY_TEXT_SIZE)
        })
    }

    fn fetch_comments(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        let load = self.next_load();
        self.awaited_comments = load;
        self.loading_comments = true;
        let appending = cursor.is_some();
        let backend = self.backend.clone();
        let key = self.key.clone();
        self.comments_task = Some(cx.spawn(async move |this, cx| {
            let page = backend
                .list_comments(&key.repository, key.number, cursor)
                .await;
            this.update(cx, |this, cx| {
                if this.awaited_comments != load {
                    return;
                }
                this.loading_comments = false;
                match page {
                    Ok(page) => {
                        if !appending {
                            this.comments.clear();
                        }
                        let mut known = this
                            .comments
                            .iter()
                            .map(|known| known.comment.id)
                            .collect::<HashSet<_>>();
                        for comment in page.items {
                            if known.insert(comment.id) {
                                let body = this.markdown(&comment.body, cx);
                                this.comments.push(PullRequestComment { comment, body });
                            }
                        }
                        this.next_comment_cursor = page.next_cursor;
                        this.comments_error = None;
                        this.read_comment_reactions(cx);
                    }
                    Err(error) => {
                        this.note_error(&error, cx);
                        this.comments_error = Some(error);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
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

    /// Sends what is in the comment box, through the token's write queue.
    /// The box is emptied only once GitHub has the comment.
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
        self.comment_task = Some(cx.spawn_in(window, async move |this, cx| {
            let sent = backend.add_comment(&key.repository, key.number, text).await;
            this.update_in(cx, |this, window, cx| {
                this.sending_comment = false;
                match sent {
                    Ok(comment) => {
                        this.comment_in_doubt = None;
                        editor.update(cx, |editor, cx| editor.clear(window, cx));
                        if let Some(composer) = &this.comment_composer {
                            composer.update(cx, |composer, cx| composer.back_to_write(cx));
                        }
                        let body = this.markdown(&comment.body, cx);
                        // Nobody has reacted to it yet, and whoever may write
                        // a comment may react to it.
                        let reactions = Reactions {
                            viewer_can_react: true,
                            counts: Vec::new(),
                        };
                        let since = this.reactions.now();
                        this.reactions.merge(&comment.node_id, reactions, since);
                        this.comments.push(PullRequestComment { comment, body });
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

    /// Opens the merge dialog; nothing is sent until it is confirmed there.
    pub fn request_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(details), Some(login)) = (self.details.clone(), self.login.clone()) else {
            return;
        };
        if self.is_changing() {
            return;
        }
        let Some((mode, options)) = merge_request(&details) else {
            return;
        };
        if !self.check_session(cx) {
            return;
        }
        let session = self.session.clone();
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let key = self.key.clone();
        let backend = self.backend.clone();
        let detail = cx.weak_entity();
        // Asked for from a click while this tab is being updated; the dialog
        // opens once that is over.
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |_window, cx| {
                    MergeDialog::new(
                        key, login, backend, details, mode, options, detail, session, cx,
                    )
                });
            });
        });
    }
}

#[cfg(test)]
mod file_review_tests;
#[cfg(test)]
mod review_tests;
