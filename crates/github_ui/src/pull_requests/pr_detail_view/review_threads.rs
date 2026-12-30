//! The review threads of a pull request's tab: reading them, answering them,
//! and marking them resolved or not.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use editor::Editor;
use github::{GithubError, GithubResult, ReviewThread, ReviewThreadComment};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, Task, Window};
use language::LanguageRegistry;

use super::PullRequestDetailView;
use crate::github_markdown::GithubMarkdown;
use crate::github_view_session::session_ended_message;
use crate::issues::issue_editor::beside_doubt;
use crate::issues::markdown_editor;
use crate::markdown_composer::{MarkdownComposer, PreviewSource};
use i18n::{mark, t, tr};

/// Pages read at once. The unresolved ones come first whatever page they are
/// on, so one page would hide some of them; the rest waits for a click.
const PAGES_PER_READ: usize = 4;

pub(crate) struct ShownThread {
    pub thread: ReviewThread,
    /// One for each comment, made only once the thread is shown whole.
    pub bodies: Vec<Entity<GithubMarkdown>>,
}

pub(crate) struct ReplyBox {
    pub editor: Entity<Editor>,
    pub composer: Entity<MarkdownComposer>,
    /// Closing the box keeps what was typed for when it opens again.
    pub open: bool,
}

/// A reply box, for the tab that replaces the one it is in.
pub(super) struct ReplyDraft {
    thread_id: String,
    text: String,
    open: bool,
    unfolded: bool,
    in_doubt: Option<String>,
}

fn new_reply_box(
    text: &str,
    open: bool,
    languages: Option<Arc<LanguageRegistry>>,
    source: PreviewSource,
    window: &mut Window,
    cx: &mut Context<PullRequestDetailView>,
) -> ReplyBox {
    let placeholder = t("Reply (markdown). ⌘↩ or Ctrl-↩ sends it.");
    let editor = markdown_editor(2, placeholder, text, languages, window, cx);
    let composer = cx.new(|_| MarkdownComposer::new(editor.clone(), source).unframed());
    ReplyBox {
        editor,
        composer,
        open,
    }
}

/// What the user has going on in a thread, kept apart from what GitHub says
/// so that reading the threads again does not lose it.
#[derive(Default)]
pub(crate) struct ThreadControls {
    pub reply: Option<ReplyBox>,
    pub sending: Option<Task<()>>,
    pub resolving: Option<Task<()>>,
    pub error: Option<String>,
    /// What a reply failed with when GitHub may have it all the same, until
    /// a reply goes through: a later refusal says nothing of that one, and
    /// sent again without this warning it could be posted twice.
    pub reply_in_doubt: Option<String>,
    /// A resolved thread that was opened to be read.
    pub unfolded: bool,
}

#[derive(Default)]
pub(crate) struct ReviewThreads {
    pub shown: Vec<ShownThread>,
    pub controls: HashMap<String, ThreadControls>,
    pub next_cursor: Option<String>,
    pub loading: bool,
    pub error: Option<GithubError>,
    awaited: u64,
    task: Option<Task<()>>,
}

impl ReviewThreads {
    pub(crate) fn is_folded(&self, thread: &ReviewThread) -> bool {
        thread.is_resolved
            && !self
                .controls
                .get(&thread.id)
                .is_some_and(|controls| controls.unfolded)
    }

    pub(crate) fn unresolved(&self) -> usize {
        self.shown
            .iter()
            .filter(|shown| !shown.thread.is_resolved)
            .count()
    }

    /// The reply boxes that are open, or closed over something typed.
    pub(super) fn reply_drafts(&self, cx: &App) -> Vec<ReplyDraft> {
        self.controls
            .iter()
            .filter_map(|(thread_id, controls)| {
                let reply = controls.reply.as_ref()?;
                let text = reply.editor.read(cx).text(cx);
                (reply.open || !text.is_empty()).then(|| ReplyDraft {
                    thread_id: thread_id.clone(),
                    text,
                    open: reply.open,
                    unfolded: controls.unfolded,
                    in_doubt: controls.reply_in_doubt.clone(),
                })
            })
            .collect()
    }

    fn thread(&self, id: &str) -> Option<&ReviewThread> {
        self.shown
            .iter()
            .map(|shown| &shown.thread)
            .find(|thread| thread.id == id)
    }

    fn thread_mut(&mut self, id: &str) -> Option<&mut ReviewThread> {
        self.shown
            .iter_mut()
            .map(|shown| &mut shown.thread)
            .find(|thread| thread.id == id)
    }

    fn controls_mut(&mut self, id: &str) -> &mut ThreadControls {
        self.controls.entry(id.to_string()).or_default()
    }

    /// Unresolved first, then by the newest reply. GitHub writes every time
    /// in the same format and zone, so their text sorts as they do.
    fn sort(&mut self) {
        self.shown.sort_by(|one, other| {
            let (one, other) = (&one.thread, &other.thread);
            one.is_resolved
                .cmp(&other.is_resolved)
                .then_with(|| other.latest_comment_at.cmp(&one.latest_comment_at))
        });
    }
}

impl PullRequestDetailView {
    pub(super) fn reload_review_threads(&mut self, cx: &mut Context<Self>) {
        self.fetch_review_threads(None, cx);
    }

    pub fn load_more_review_threads(&mut self, cx: &mut Context<Self>) {
        if let Some(cursor) = self.review_threads.next_cursor.clone()
            && !self.review_threads.loading
        {
            self.fetch_review_threads(Some(cursor), cx);
        }
    }

    fn fetch_review_threads(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        let load = self.next_load();
        self.review_threads.awaited = load;
        self.review_threads.loading = true;
        let appending = cursor.is_some();
        let since = self.reactions.now();
        let backend = self.backend.clone();
        let key = self.key.clone();
        self.review_threads.task = Some(cx.spawn(async move |this, cx| {
            let mut cursor = cursor;
            let mut read = Vec::new();
            let mut failure = None;
            let mut pages = 0;
            while pages < PAGES_PER_READ {
                let page = backend
                    .list_review_threads(&key.repository, key.number, cursor.clone())
                    .await;
                match page {
                    Ok(page) => {
                        pages += 1;
                        read.extend(page.items);
                        cursor = page.next_cursor;
                        if cursor.is_none() {
                            break;
                        }
                    }
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            this.update(cx, |this, cx| {
                if this.review_threads.awaited != load {
                    return;
                }
                this.review_threads.loading = false;
                if let Some(error) = &failure {
                    this.note_error(error, cx);
                }
                this.review_threads.error = failure;
                // A read that failed at its first page has nothing to put in
                // place of what is shown.
                if pages > 0 {
                    if !appending {
                        this.review_threads.shown.clear();
                    }
                    this.review_threads.next_cursor = cursor;
                    this.take_in_review_threads(read, since, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn take_in_review_threads(
        &mut self,
        threads: Vec<ReviewThread>,
        since: u64,
        cx: &mut Context<Self>,
    ) {
        let mut known = self
            .review_threads
            .shown
            .iter()
            .map(|shown| shown.thread.id.clone())
            .collect::<HashSet<_>>();
        for thread in threads {
            if !known.insert(thread.id.clone()) {
                continue;
            }
            for comment in &thread.comments {
                self.reactions
                    .merge(&comment.id, comment.reactions.clone(), since);
            }
            let bodies = if self.review_threads.is_folded(&thread) {
                Vec::new()
            } else {
                self.comment_bodies(&thread.comments, cx)
            };
            self.review_threads
                .shown
                .push(ShownThread { thread, bodies });
        }
        self.review_threads.sort();
    }

    fn comment_bodies(
        &self,
        comments: &[ReviewThreadComment],
        cx: &mut Context<Self>,
    ) -> Vec<Entity<GithubMarkdown>> {
        comments
            .iter()
            .map(|comment| self.markdown(&comment.body, cx))
            .collect()
    }

    /// Opens a resolved thread to read it, or folds it again.
    pub fn toggle_review_thread(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        let controls = self.review_threads.controls_mut(thread_id);
        controls.unfolded = !controls.unfolded;
        self.draw_missing_bodies(thread_id, cx);
        cx.notify();
    }

    fn draw_missing_bodies(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        let Some(position) = self
            .review_threads
            .shown
            .iter()
            .position(|shown| shown.thread.id == thread_id)
        else {
            return;
        };
        let missing = self
            .review_threads
            .shown
            .get(position)
            .map(|shown| {
                shown
                    .thread
                    .comments
                    .iter()
                    .skip(shown.bodies.len())
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let bodies = self.comment_bodies(&missing, cx);
        if let Some(shown) = self.review_threads.shown.get_mut(position) {
            shown.bodies.extend(bodies);
        }
    }

    /// Opens the thread's reply box, with what was typed there before.
    pub fn start_reply(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        let source = self.preview_source();
        let controls = self.review_threads.controls_mut(thread_id);
        let reply = controls
            .reply
            .get_or_insert_with(|| new_reply_box("", true, languages, source, window, cx));
        reply.open = true;
        window.focus(&reply.editor.focus_handle(cx), cx);
        cx.notify();
    }

    /// Makes the reply boxes of the tab this one replaces again.
    pub(super) fn take_reply_drafts(
        &mut self,
        drafts: Vec<ReplyDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for draft in drafts {
            let languages = self.languages.clone();
            let source = self.preview_source();
            let reply = new_reply_box(&draft.text, draft.open, languages, source, window, cx);
            let controls = self.review_threads.controls_mut(&draft.thread_id);
            controls.reply = Some(reply);
            controls.unfolded = draft.unfolded;
            controls.error = draft.in_doubt.clone();
            controls.reply_in_doubt = draft.in_doubt;
        }
    }

    pub fn close_reply(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        if let Some(reply) = &mut self.review_threads.controls_mut(thread_id).reply {
            reply.open = false;
        }
        cx.notify();
    }

    /// Sends what is in the thread's reply box, through the token's write
    /// queue. The box is emptied only once GitHub has the reply.
    pub fn send_reply(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let session_ended = self.session_ended(cx);
        let may_reply = self
            .review_threads
            .thread(thread_id)
            .is_some_and(|thread| thread.viewer_can_reply);
        let controls = self.review_threads.controls_mut(thread_id);
        let Some(reply) = &controls.reply else {
            return;
        };
        let text = reply.editor.read(cx).text(cx);
        if !may_reply || controls.sending.is_some() || text.trim().is_empty() {
            return;
        }
        if session_ended {
            controls.error = Some(beside_doubt(
                session_ended_message(mark("pull request")),
                controls.reply_in_doubt.as_deref(),
            ));
            cx.notify();
            return;
        }
        controls.error = None;
        let answer = self
            .backend
            .reply_to_review_thread(thread_id.to_string(), text.clone());
        let thread_id = thread_id.to_string();
        controls.sending = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                this.reply_answered(&thread_id, &text, answer, window, cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn reply_answered(
        &mut self,
        thread_id: &str,
        sent: &str,
        answer: GithubResult<ReviewThreadComment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = &answer {
            self.note_error(error, cx);
        }
        let controls = self.review_threads.controls_mut(thread_id);
        controls.sending = None;
        match answer {
            Err(error) => {
                let message = tr!("Could not send the reply: {error}", error);
                if error.may_have_been_applied() {
                    controls.reply_in_doubt = Some(message.clone());
                }
                controls.error = Some(beside_doubt(message, controls.reply_in_doubt.as_deref()));
            }
            Ok(comment) => {
                controls.reply_in_doubt = None;
                // Changed since it was sent, it is the start of another.
                if let Some(reply) = &mut controls.reply
                    && reply.editor.read(cx).text(cx) == sent
                {
                    reply.open = false;
                    reply
                        .editor
                        .update(cx, |editor, cx| editor.clear(window, cx));
                    reply
                        .composer
                        .update(cx, |composer, cx| composer.back_to_write(cx));
                }
                let since = self.reactions.now();
                self.reactions
                    .merge(&comment.id, comment.reactions.clone(), since);
                // A read that landed while the answer was on its way may have
                // brought the reply already.
                if let Some(thread) = self.review_threads.thread_mut(thread_id)
                    && !thread.comments.iter().any(|known| known.id == comment.id)
                {
                    thread.latest_comment_at = Some(comment.created_at.clone());
                    thread.comments_total += 1;
                    thread.comments.push(comment);
                }
                self.draw_missing_bodies(thread_id, cx);
                self.review_thread_changed(cx);
            }
        }
        cx.notify();
    }

    /// Marks the thread resolved, or not any more. It shows once GitHub has
    /// answered.
    pub fn set_review_thread_resolved(
        &mut self,
        thread_id: &str,
        resolved: bool,
        cx: &mut Context<Self>,
    ) {
        let session_ended = self.session_ended(cx);
        let allowed = self.review_threads.thread(thread_id).is_some_and(|thread| {
            thread.is_resolved != resolved
                && if resolved {
                    thread.viewer_can_resolve
                } else {
                    thread.viewer_can_unresolve
                }
        });
        let controls = self.review_threads.controls_mut(thread_id);
        if !allowed || controls.resolving.is_some() {
            return;
        }
        if session_ended {
            controls.error = Some(session_ended_message(mark("pull request")));
            cx.notify();
            return;
        }
        controls.error = None;
        let answer = self
            .backend
            .set_review_thread_resolved(thread_id.to_string(), resolved);
        let thread_id = thread_id.to_string();
        controls.resolving = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.resolution_answered(&thread_id, resolved, answer, cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn resolution_answered(
        &mut self,
        thread_id: &str,
        resolved: bool,
        answer: GithubResult<()>,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = &answer {
            self.note_error(error, cx);
        }
        let controls = self.review_threads.controls_mut(thread_id);
        controls.resolving = None;
        match answer {
            Err(error) => {
                controls.error = Some(if resolved {
                    tr!("Could not resolve the thread: {error}", error)
                } else {
                    tr!("Could not unresolve the thread: {error}", error)
                });
            }
            Ok(()) => {
                controls.unfolded = false;
                if let Some(thread) = self.review_threads.thread_mut(thread_id) {
                    thread.is_resolved = resolved;
                    // GitHub offers one or the other, and whoever did one may
                    // do the other.
                    thread.viewer_can_resolve = !resolved;
                    thread.viewer_can_unresolve = resolved;
                }
                self.review_thread_changed(cx);
            }
        }
        cx.notify();
    }

    /// A read that is still out may have begun before the change and would
    /// put the old thread back, so it starts over.
    fn review_thread_changed(&mut self, cx: &mut Context<Self>) {
        self.review_threads.sort();
        if self.review_threads.loading {
            self.reload_review_threads(cx);
        }
    }
}
