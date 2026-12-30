//! The review being written in a pull request's tab: line comments gathered
//! until it is submitted, its summary, and submitting it once.

use editor::Editor;
use github::{DiffSide, GithubError, NewReview, ReviewEvent, ReviewLineComment};
use gpui::{AppContext as _, Context, Entity, Focusable as _, Task, Window};

use super::PullRequestDetailView;
use super::file_diffs::{DiffContent, DiffRow};
use crate::github_view_session::session_ended_message;
use crate::issues::markdown_editor;
use crate::markdown_composer::{MarkdownComposer, PreviewSource};
use crate::pull_requests::pr_labels::short_oid;
use i18n::{mark, t, tr, translate};

/// The lines a comment is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LineAnchor {
    /// The commit whose diff the lines were picked in.
    pub commit: String,
    pub path: String,
    pub side: DiffSide,
    /// A range cannot leave its hunk.
    pub hunk: usize,
    /// The line picked first, which a range grows from.
    pub pivot: u64,
    pub end: u64,
}

impl LineAnchor {
    pub(crate) fn first_line(&self) -> u64 {
        self.pivot.min(self.end)
    }

    pub(crate) fn last_line(&self) -> u64 {
        self.pivot.max(self.end)
    }

    pub(crate) fn covers(&self, path: &str, side: DiffSide, line: u64) -> bool {
        self.path == path
            && self.side == side
            && (self.first_line()..=self.last_line()).contains(&line)
    }

    /// `src/lib.rs:12`, `src/lib.rs:10-12`, with `(before)` for the old side.
    pub(crate) fn place(&self) -> String {
        let path = crate::untrusted_text::reveal_hidden_characters(&self.path);
        let lines = if self.pivot == self.end {
            self.end.to_string()
        } else {
            format!("{}-{}", self.first_line(), self.last_line())
        };
        match self.side {
            DiffSide::Left => tr!("{place} (before)", place = format!("{path}:{lines}")),
            DiffSide::Right => format!("{path}:{lines}"),
        }
    }

    fn comment(&self, body: String) -> ReviewLineComment {
        ReviewLineComment {
            path: self.path.clone(),
            side: self.side,
            line: self.last_line(),
            start_line: (self.pivot != self.end).then(|| self.first_line()),
            body,
        }
    }
}

/// Whether `row` can be commented on as `line` of `side`.
pub(crate) fn line_of(row: &DiffRow, side: DiffSide) -> Option<u64> {
    match side {
        DiffSide::Left => row.old_line,
        DiffSide::Right => row.new_line,
    }
}

pub(crate) struct PendingComment {
    pub id: u64,
    pub anchor: LineAnchor,
    pub body: String,
}

pub(crate) struct LineComposer {
    pub anchor: LineAnchor,
    /// The pending comment being changed; `None` for a new one.
    pub editing: Option<u64>,
    pub editor: Entity<Editor>,
    pub composer: Entity<MarkdownComposer>,
}

pub(crate) struct SummaryBox {
    pub editor: Entity<Editor>,
    pub composer: Entity<MarkdownComposer>,
}

/// A review that was not sent because the pull request's head had moved.
pub(crate) struct MovedHead {
    /// The commit the review is of.
    pub commit: String,
    pub head: String,
    pub event: ReviewEvent,
}

/// What one submission carried, so that only that leaves the draft. Whatever
/// was written after it was sent is the start of the next review.
#[derive(Clone)]
pub(crate) struct SentDraft {
    comment_ids: Vec<u64>,
    summary: String,
}

#[derive(Default)]
pub(crate) struct PendingReview {
    pub comments: Vec<PendingComment>,
    next_id: u64,
    pub line_composer: Option<LineComposer>,
    pub summary: Option<SummaryBox>,
    /// Whether the summary and the verdict buttons are shown.
    pub form_open: bool,
    pub sending: Option<Task<()>>,
    pub error: Option<String>,
    pub moved: Option<MovedHead>,
    /// The last send, when it may have reached GitHub. Nothing is sent again
    /// until the user says what they found there.
    pub unclear: Option<SentDraft>,
    /// The last send went through.
    pub sent: bool,
}

impl PendingReview {
    /// The commit the gathered comments were written on.
    pub(crate) fn comments_commit(&self) -> Option<&str> {
        self.comments
            .first()
            .map(|comment| comment.anchor.commit.as_str())
    }
}

impl PullRequestDetailView {
    /// The commit a review submitted now is of: the one its line comments
    /// were written on, else the one shown.
    pub(crate) fn review_commit(&self) -> Option<String> {
        self.review
            .comments_commit()
            .map(str::to_string)
            .or_else(|| self.shown_head())
    }

    pub(crate) fn is_own_pull_request(&self) -> bool {
        let author = self
            .details
            .as_ref()
            .and_then(|details| details.pull_request.author.as_deref());
        match (author, &self.login) {
            (Some(author), Some(login)) => author.eq_ignore_ascii_case(login),
            _ => false,
        }
    }

    pub(super) fn preview_source(&self) -> PreviewSource {
        PreviewSource {
            repository: self.key.repository.clone(),
            backend: self.backend.clone(),
            session: self.session.clone(),
        }
    }

    fn review_editor(
        &self,
        placeholder: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, Entity<MarkdownComposer>) {
        let languages = self.languages.clone();
        let editor = markdown_editor(3, placeholder, text, languages, window, cx);
        let source = self.preview_source();
        let composer = cx.new(|_| MarkdownComposer::new(editor.clone(), source).unframed());
        (editor, composer)
    }

    /// `false`, saying why, when comments of another commit are waiting: one
    /// review is of one commit.
    fn may_comment_on(&mut self, commit: &str) -> bool {
        match self.review.comments_commit() {
            Some(written_on) if written_on != commit => {
                self.review.error = Some(tr!(
                    "Your pending comments are on commit {written_on}. Submit or remove them before \
                     commenting on {commit}.",
                    written_on = short_oid(written_on),
                    commit = short_oid(commit)
                ));
                false
            }
            _ => true,
        }
    }

    /// Opens the comment box on a line of an open diff. With `extend`, the box
    /// that is open grows to a range ending there. What was typed stays in the
    /// box when it moves, but a comment being changed keeps its own line.
    pub fn comment_on_line(
        &mut self,
        path: &str,
        side: DiffSide,
        line: u64,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review.sending.is_some() {
            return;
        }
        let Some(commit) = self.file_diffs.head.clone() else {
            return;
        };
        let Some(DiffContent::Rows(rows)) =
            self.file_diffs.loaded.get(path).map(|diff| &diff.content)
        else {
            return;
        };
        let Some(hunk) = rows
            .iter()
            .find(|row| line_of(row, side) == Some(line))
            .map(|row| row.hunk)
        else {
            return;
        };
        if !self.may_comment_on(&commit) {
            cx.notify();
            return;
        }
        let anchor = LineAnchor {
            commit,
            path: path.to_string(),
            side,
            hunk,
            pivot: line,
            end: line,
        };
        let grows = extend
            && self.review.line_composer.as_ref().is_some_and(|open| {
                open.anchor.commit == anchor.commit
                    && open.anchor.path == anchor.path
                    && open.anchor.side == side
                    && open.anchor.hunk == hunk
            });
        if !grows
            && self
                .review
                .line_composer
                .as_ref()
                .is_some_and(|open| open.editing.is_some() && open.anchor != anchor)
        {
            self.review.error =
                Some(t("Save or cancel the comment you are changing first.").to_string());
            cx.notify();
            return;
        }
        self.review.error = None;
        self.review.sent = false;
        match &mut self.review.line_composer {
            Some(open) => {
                if grows {
                    open.anchor.end = line;
                } else {
                    open.anchor = anchor;
                }
            }
            None => {
                let (editor, composer) = self.review_editor(
                    t("Comment on this line (markdown). ⌘↩ or Ctrl-↩ adds it to your review."),
                    "",
                    window,
                    cx,
                );
                self.review.line_composer = Some(LineComposer {
                    anchor,
                    editing: None,
                    editor,
                    composer,
                });
            }
        }
        if let Some(open) = &self.review.line_composer {
            window.focus(&open.editor.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Puts what is in the line's box into the pending review. Nothing is
    /// sent.
    pub fn add_line_comment(&mut self, cx: &mut Context<Self>) {
        if self.review.sending.is_some() {
            return;
        }
        let Some(open) = &self.review.line_composer else {
            return;
        };
        let body = open.editor.read(cx).text(cx);
        if body.trim().is_empty() {
            return;
        }
        let (anchor, editing) = (open.anchor.clone(), open.editing);
        let only_this_one = self.review.comments.len() == 1
            && self.review.comments.first().map(|comment| comment.id) == editing;
        if !only_this_one && !self.may_comment_on(&anchor.commit) {
            cx.notify();
            return;
        }
        let existing = editing.and_then(|id| {
            self.review
                .comments
                .iter_mut()
                .find(|comment| comment.id == id)
        });
        match existing {
            Some(comment) => {
                comment.anchor = anchor;
                comment.body = body;
            }
            None => {
                self.review.next_id += 1;
                self.review.comments.push(PendingComment {
                    id: self.review.next_id,
                    anchor,
                    body,
                });
            }
        }
        self.review.line_composer = None;
        self.review.error = None;
        cx.notify();
    }

    /// Closes the line's box and drops what is in it. A pending comment being
    /// changed stays as it was.
    pub fn cancel_line_comment(&mut self, cx: &mut Context<Self>) {
        self.review.line_composer = None;
        self.review.error = None;
        cx.notify();
    }

    pub fn edit_pending_comment(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.sending.is_some() {
            return;
        }
        if self.review.line_composer.as_ref().is_some_and(|open| {
            open.editing != Some(id) && !open.editor.read(cx).text(cx).trim().is_empty()
        }) {
            self.review.error = Some(t("Add or cancel the open line comment first.").to_string());
            cx.notify();
            return;
        }
        let Some((anchor, body)) = self
            .review
            .comments
            .iter()
            .find(|comment| comment.id == id)
            .map(|comment| (comment.anchor.clone(), comment.body.clone()))
        else {
            return;
        };
        let (editor, composer) = self.review_editor(t("Comment on this line"), &body, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        self.review.line_composer = Some(LineComposer {
            anchor,
            editing: Some(id),
            editor,
            composer,
        });
        self.review.error = None;
        cx.notify();
    }

    pub fn remove_pending_comment(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.review.sending.is_some() {
            return;
        }
        self.review.comments.retain(|comment| comment.id != id);
        if let Some(open) = &mut self.review.line_composer
            && open.editing == Some(id)
        {
            open.editing = None;
        }
        self.review.error = None;
        cx.notify();
    }

    /// Takes over what was written in `previous`, the tab this one replaces:
    /// its review, its reply boxes, and what is in its comment box. The boxes
    /// are made again, for this tab's sign-in.
    pub(super) fn take_draft(
        &mut self,
        previous: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (tab, open, review, replies, comment, in_doubt) =
            previous.update(cx, |previous, cx| {
                let comment = previous
                    .comment_editor
                    .as_ref()
                    .map(|editor| editor.read(cx).text(cx))
                    .unwrap_or_default();
                let open = previous.file_diffs.open.clone();
                (
                    previous.tab,
                    open,
                    std::mem::take(&mut previous.review),
                    previous.review_threads.reply_drafts(cx),
                    comment,
                    previous.comment_in_doubt.clone(),
                )
            });
        self.tab = tab;
        self.file_diffs.open = open;
        let PendingReview {
            comments,
            next_id,
            line_composer,
            summary,
            form_open,
            unclear,
            error,
            sending: _,
            moved: _,
            sent: _,
        } = review;
        self.review.comments = comments;
        self.review.next_id = next_id;
        self.review.form_open = form_open;
        // Whether that review arrived is still to be looked up.
        self.review.error = error.filter(|_| unclear.is_some());
        self.review.unclear = unclear;
        self.review.line_composer = line_composer.map(|open| {
            let text = open.editor.read(cx).text(cx);
            let (editor, composer) =
                self.review_editor(t("Comment on this line"), &text, window, cx);
            LineComposer {
                anchor: open.anchor,
                editing: open.editing,
                editor,
                composer,
            }
        });
        self.review.summary = summary.map(|summary| {
            let text = summary.editor.read(cx).text(cx);
            let (editor, composer) = self.review_editor(t("Summary (markdown)"), &text, window, cx);
            SummaryBox { editor, composer }
        });
        self.take_reply_drafts(replies, window, cx);
        if !comment.is_empty() {
            self.comment_editor(window, cx)
                .update(cx, |editor, cx| editor.set_text(comment, window, cx));
            self.comment_error = in_doubt.clone();
            self.comment_in_doubt = in_doubt;
        }
    }

    /// Shows the summary box and the three verdicts.
    pub fn open_review_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.summary.is_none() {
            let (editor, composer) = self.review_editor(t("Summary (markdown)"), "", window, cx);
            self.review.summary = Some(SummaryBox { editor, composer });
        }
        self.review.form_open = true;
        self.review.sent = false;
        cx.notify();
    }

    /// Hides the form. The summary and the comments are kept.
    pub fn close_review_form(&mut self, cx: &mut Context<Self>) {
        self.review.form_open = false;
        cx.notify();
    }

    /// Submits the review, unless the pull request's head moved since its
    /// commit was shown; then it says so and waits.
    pub fn submit_review(
        &mut self,
        event: ReviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_review(event, false, window, cx);
    }

    /// Submits, for the commit it was written on, the review that was held
    /// back because the head moved.
    pub fn send_review_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(moved) = &self.review.moved else {
            return;
        };
        // Warned about one commit, never sent for another.
        if self.review_commit().as_ref() != Some(&moved.commit) {
            self.review.moved = None;
            cx.notify();
            return;
        }
        let event = moved.event;
        self.send_review(event, true, window, cx);
    }

    /// Why the review cannot be submitted as `event`.
    fn review_refusal(
        &self,
        event: ReviewEvent,
        summary: &str,
        cx: &Context<Self>,
    ) -> Option<String> {
        if self.session_ended(cx) {
            return Some(session_ended_message(mark("pull request")));
        }
        if self
            .review
            .line_composer
            .as_ref()
            .is_some_and(|open| !open.editor.read(cx).text(cx).trim().is_empty())
        {
            return Some(
                t("Add the open line comment to your review, or cancel it, first.").into(),
            );
        }
        let blank = summary.trim().is_empty();
        match event {
            ReviewEvent::Approve | ReviewEvent::RequestChanges if self.is_own_pull_request() => {
                Some(translate(OWN_PULL_REQUEST).to_string())
            }
            ReviewEvent::RequestChanges if blank => {
                Some(t("Request changes needs a summary of what to change.").to_string())
            }
            ReviewEvent::Comment if blank && self.review.comments.is_empty() => {
                Some(t("Write a summary or add a line comment first.").to_string())
            }
            _ => None,
        }
    }

    fn send_review(
        &mut self,
        event: ReviewEvent,
        head_checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review.sending.is_some() || self.review.unclear.is_some() {
            return;
        }
        let Some(commit) = self.review_commit() else {
            self.review.error = Some(
                t("Zode does not know which commit is shown. Reload the pull request.").to_string(),
            );
            cx.notify();
            return;
        };
        let summary = self
            .review
            .summary
            .as_ref()
            .map(|summary| summary.editor.read(cx).text(cx))
            .unwrap_or_default();
        self.review.sent = false;
        self.review.moved = None;
        self.review.error = self.review_refusal(event, &summary, cx);
        if self.review.error.is_some() {
            cx.notify();
            return;
        }
        let review = NewReview {
            commit_id: commit,
            event,
            body: if summary.trim().is_empty() {
                String::new()
            } else {
                summary.clone()
            },
            comments: self
                .review
                .comments
                .iter()
                .map(|comment| comment.anchor.comment(comment.body.clone()))
                .collect(),
        };
        let sent = SentDraft {
            comment_ids: self
                .review
                .comments
                .iter()
                .map(|comment| comment.id)
                .collect(),
            summary,
        };
        let head = (!head_checked).then(|| {
            self.backend
                .pull_request(&self.key.repository, self.key.number)
        });
        self.review.sending = Some(cx.spawn_in(window, async move |this, cx| {
            if let Some(head) = head {
                let head = head.await;
                let proceed = this.update(cx, |this, cx| {
                    this.head_checked_before_sending(
                        head.map(|head| head.head_ref_oid),
                        &review,
                        cx,
                    )
                });
                if !matches!(proceed, Ok(true)) {
                    return;
                }
            }
            // Asked for only now: a write holds its place in the queue from
            // the moment it is asked for.
            let Ok(answer) = this.update(cx, |this, cx| {
                if this.session_ended(cx) {
                    this.review.sending = None;
                    this.review.error = Some(session_ended_message(mark("pull request")));
                    cx.notify();
                    return None;
                }
                Some(
                    this.backend
                        .submit_review(&this.key.repository, this.key.number, review),
                )
            }) else {
                return;
            };
            let Some(answer) = answer else {
                return;
            };
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                this.review_answered(answer, sent, window, cx)
            })
            .ok();
        }));
        cx.notify();
    }

    /// `true` when the head is still the review's commit.
    fn head_checked_before_sending(
        &mut self,
        head: Result<String, GithubError>,
        review: &NewReview,
        cx: &mut Context<Self>,
    ) -> bool {
        match head {
            Ok(head) if head == review.commit_id => return true,
            Ok(head) => {
                self.review.moved = Some(MovedHead {
                    commit: review.commit_id.clone(),
                    head,
                    event: review.event,
                });
            }
            Err(error) => {
                self.note_error(&error, cx);
                self.review.error = Some(tr!(
                    "Nothing was sent: could not check the pull request first. {error}",
                    error
                ));
            }
        }
        self.review.sending = None;
        cx.notify();
        false
    }

    fn review_answered(
        &mut self,
        answer: Result<(), GithubError>,
        sent: SentDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.review.sending = None;
        match answer {
            Ok(()) => {
                self.remove_sent(&sent, window, cx);
                self.review.sent = true;
                self.reload_details(cx);
                self.reload_review_threads(cx);
            }
            Err(error) => {
                self.note_error(&error, cx);
                if error.may_have_been_applied() {
                    self.review.unclear = Some(sent);
                    self.review.error = Some(tr!(
                        "The review may or may not have been sent. Look at the pull request on \
                         GitHub before sending it again. {error}",
                        error
                    ));
                } else {
                    self.review.error = Some(tr!("Could not send the review: {error}", error));
                }
            }
        }
        cx.notify();
    }

    fn remove_sent(&mut self, sent: &SentDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.review
            .comments
            .retain(|comment| !sent.comment_ids.contains(&comment.id));
        // Changed since it was sent, it is the start of another.
        if let Some(summary) = &self.review.summary
            && summary.editor.read(cx).text(cx) == sent.summary
        {
            summary
                .editor
                .update(cx, |editor, cx| editor.clear(window, cx));
            summary
                .composer
                .update(cx, |composer, cx| composer.back_to_write(cx));
        }
        self.review.form_open = false;
    }

    /// After an unclear send: the user looked, and it is not on GitHub.
    pub fn allow_sending_again(&mut self, cx: &mut Context<Self>) {
        self.review.unclear = None;
        self.review.error = None;
        cx.notify();
    }

    /// After an unclear send: the user looked, and it is on GitHub.
    pub fn discard_sent_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sent) = self.review.unclear.take() else {
            return;
        };
        self.remove_sent(&sent, window, cx);
        self.review.error = None;
        self.reload(cx);
        cx.notify();
    }
}

pub(crate) const OWN_PULL_REQUEST: &str =
    mark("You cannot approve or request changes on your own pull request.");
