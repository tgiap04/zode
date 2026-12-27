//! One review in its own tab: what was read of it and what can be done with
//! it. Everything is read again together, so that what is approved or merged
//! is what is on screen.

use std::sync::Arc;

use code_hosts::{
    Check, CodeHost, Comment, Connection, HostFuture, HostKind, MergeMethod, MergeOutcome,
    ProjectPath, ReviewDetail,
};
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel,
    SharedString, Task, Window,
};
use i18n::{mark, t, tr, translate};
use ui::IconName;
use workspace::Workspace;
use workspace::item::Item;

use crate::connections::Connections;
use crate::remote_markdown::RemoteMarkdown;
use crate::review_files::ReviewFiles;

const DISCONNECTED: &str = mark("This connection was disconnected.");

pub(crate) struct ShownComment {
    pub comment: Comment,
    pub body: Entity<RemoteMarkdown>,
}

pub struct ReviewView {
    pub(crate) focus_handle: FocusHandle,
    connections: Entity<Connections>,
    connection_id: String,
    pub(crate) kind: HostKind,
    pub(crate) host: Arc<dyn CodeHost>,
    pub(crate) project: ProjectPath,
    pub(crate) number: u64,
    pub(crate) detail: Option<ReviewDetail>,
    pub(crate) description: Option<Entity<RemoteMarkdown>>,
    pub(crate) comments: Vec<ShownComment>,
    pub(crate) comments_next: Option<String>,
    pub(crate) comments_error: Option<String>,
    /// `None` until they are read.
    pub(crate) checks: Option<Vec<Check>>,
    pub(crate) checks_error: Option<String>,
    pub(crate) files: ReviewFiles,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    pub(crate) composer: Entity<Editor>,
    pub(crate) line_composer: Entity<Editor>,
    /// A write is on its way; nothing else is sent until it is answered.
    pub(crate) writing: bool,
    pub(crate) write_error: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) method: Option<MergeMethod>,
    detail_task: Option<Task<()>>,
    comments_task: Option<Task<()>>,
    checks_task: Option<Task<()>>,
}

/// Brings the tab of a review forward, or opens one.
pub(crate) fn open_review_tab(
    workspace: &mut Workspace,
    connection: &Connection,
    host: Arc<dyn CodeHost>,
    project: ProjectPath,
    number: u64,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace.items_of_type::<ReviewView>(cx).find(|item| {
        let item = item.read(cx);
        item.connection_id == connection.id && item.project == project && item.number == number
    });
    if let Some(existing) = existing {
        workspace.activate_item(&existing, true, true, window, cx);
        return;
    }
    let (id, kind) = (connection.id.clone(), connection.kind);
    let view = cx.new(|cx| ReviewView::new(id, kind, host, project, number, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// Empties a composer whose text was sent, unless more was typed meanwhile.
pub(crate) fn clear_if_unchanged(
    composer: &Entity<Editor>,
    sent: &str,
    window: &mut Window,
    cx: &mut App,
) {
    composer.update(cx, |editor, cx| {
        if editor.text(cx) == sent {
            editor.clear(window, cx);
        }
    });
}

impl ReviewView {
    fn new(
        connection_id: String,
        kind: HostKind,
        host: Arc<dyn CodeHost>,
        project: ProjectPath,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let connections = Connections::global(cx);
        cx.observe(&connections, |_, _, cx| cx.notify()).detach();
        let mut composer = |placeholder: &str, window: &mut Window| {
            cx.new(|cx| {
                let mut editor = Editor::auto_height(2, 10, window, cx);
                editor.set_placeholder_text(placeholder, window, cx);
                editor
            })
        };
        let comment = composer(t("Write a comment"), window);
        let line = composer(t("Comment on this line"), window);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            connections,
            connection_id,
            kind,
            host,
            project,
            number,
            detail: None,
            description: None,
            comments: Vec::new(),
            comments_next: None,
            comments_error: None,
            checks: None,
            checks_error: None,
            files: ReviewFiles::default(),
            loading: false,
            error: None,
            composer: comment,
            line_composer: line,
            writing: false,
            write_error: None,
            notice: None,
            method: None,
            detail_task: None,
            comments_task: None,
            checks_task: None,
        };
        this.load(cx);
        this
    }

    pub(crate) fn is_disconnected(&self, cx: &App) -> bool {
        self.connections.read(cx).get(&self.connection_id).is_none()
    }

    /// Reads the review again, and with it everything that hangs on its head.
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        if self.is_disconnected(cx) {
            self.error = Some(translate(DISCONNECTED).to_string());
            cx.notify();
            return;
        }
        self.loading = true;
        self.error = None;
        self.comments.clear();
        self.comments_next = None;
        self.comments_error = None;
        self.checks = None;
        self.checks_error = None;
        self.files = ReviewFiles::default();
        self.comments_task = None;
        self.checks_task = None;
        cx.notify();
        let detail = self.host.clone().review(self.project.clone(), self.number);
        self.detail_task = Some(cx.spawn(async move |this, cx| {
            let detail = detail.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match detail {
                    Ok(detail) => {
                        this.description =
                            Some(cx.new(|cx| RemoteMarkdown::new(&detail.description, cx)));
                        if this
                            .method
                            .is_none_or(|method| !detail.merge_methods.contains(&method))
                        {
                            this.method = detail.merge_methods.first().copied();
                        }
                        this.detail = Some(detail);
                        this.read_comments(None, cx);
                        this.read_checks(cx);
                        this.read_files(None, cx);
                    }
                    Err(error) => {
                        // Its files, comments and checks were let go above, so
                        // what is left must not offer a merge.
                        this.detail = None;
                        this.description = None;
                        this.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn read_comments(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        if self.is_disconnected(cx) {
            return;
        }
        let first = cursor.is_none();
        let page = self
            .host
            .clone()
            .comments(self.project.clone(), self.number, cursor.clone());
        self.comments_error = None;
        self.comments_next = None;
        self.comments_task = Some(cx.spawn(async move |this, cx| {
            let page = page.await;
            this.update(cx, |this, cx| {
                match page {
                    Ok(page) => {
                        if first {
                            this.comments.clear();
                        }
                        for comment in page.items {
                            // One just sent is on the last page too.
                            if this
                                .comments
                                .iter()
                                .any(|shown| shown.comment.id == comment.id)
                            {
                                continue;
                            }
                            let body = cx.new(|cx| RemoteMarkdown::new(&comment.body, cx));
                            this.comments.push(ShownComment { comment, body });
                        }
                        this.comments_next = page.next;
                    }
                    Err(error) => {
                        this.comments_error = Some(format!("{error:#}"));
                        this.comments_next = cursor;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn read_checks(&mut self, cx: &mut Context<Self>) {
        let checks = self.host.clone().checks(self.project.clone(), self.number);
        self.checks_task = Some(cx.spawn(async move |this, cx| {
            let checks = checks.await;
            this.update(cx, |this, cx| {
                match checks {
                    Ok(checks) => this.checks = Some(checks),
                    Err(error) => this.checks_error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Whether a write may start now. Says why when the user could not tell.
    pub(crate) fn may_write(&mut self, cx: &mut Context<Self>) -> bool {
        if self.writing || self.loading {
            return false;
        }
        if self.is_disconnected(cx) {
            self.write_error = Some(translate(DISCONNECTED).to_string());
            cx.notify();
            return false;
        }
        true
    }

    /// Waits for a write that was just asked for. It is left to finish even
    /// if the tab is closed, and is never sent again by itself.
    pub(crate) fn finish_write<T: 'static>(
        &mut self,
        sent: HostFuture<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.writing = true;
        self.write_error = None;
        self.notice = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = sent.await;
            this.update_in(cx, |this, window, cx| {
                this.writing = false;
                match result {
                    Ok(value) => then(this, value, window, cx),
                    Err(error) => this.write_error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn send_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).text(cx);
        if body.trim().is_empty() || !self.may_write(cx) {
            return;
        }
        let sent = self
            .host
            .clone()
            .add_comment(self.project.clone(), self.number, body.clone());
        self.finish_write(sent, window, cx, move |this, comment, window, cx| {
            clear_if_unchanged(&this.composer, &body, window, cx);
            let body = cx.new(|cx| RemoteMarkdown::new(&comment.body, cx));
            this.comments.push(ShownComment { comment, body });
        });
    }

    /// The commit on screen, which a verdict or a merge is made for.
    fn shown_head(&self) -> Option<String> {
        self.detail.as_ref().map(|detail| detail.head.clone())
    }

    pub(crate) fn approve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(head) = self.shown_head() else {
            return;
        };
        if !self.may_write(cx) {
            return;
        }
        let sent = self
            .host
            .clone()
            .approve(self.project.clone(), self.number, head);
        self.finish_write(sent, window, cx, |this, (), _, cx| this.load(cx));
    }

    pub(crate) fn unapprove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_write(cx) {
            return;
        }
        let sent = self
            .host
            .clone()
            .unapprove(self.project.clone(), self.number);
        self.finish_write(sent, window, cx, |this, (), _, cx| this.load(cx));
    }

    /// Asks, then runs `write` if the answer is yes.
    fn confirm(
        &mut self,
        message: String,
        detail: Option<String>,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        write: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            detail.as_deref(),
            &[
                gpui::PromptButton::new(action),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| write(this, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub(crate) fn merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(detail), Some(method)) = (self.detail.as_ref(), self.method) else {
            return;
        };
        let mark = self.kind.number_mark();
        let number = self.number;
        let message = match &detail.summary.target_branch {
            Some(target) => tr!(
                "Merge {mark}{number} into {target}?",
                mark,
                number,
                target = github_ui::reveal_hidden_characters(target)
            ),
            None => tr!("Merge {mark}{number}?", mark, number),
        };
        // Taken now: what the question is about, whatever is read meanwhile.
        let head = detail.head.clone();
        if !self.may_write(cx) {
            return;
        }
        self.confirm(
            message,
            Some(tr!("Method: {method}", method = method.label())),
            "Merge",
            window,
            cx,
            move |this, window, cx| {
                if !this.may_write(cx) {
                    return;
                }
                let sent = this
                    .host
                    .clone()
                    .merge(this.project.clone(), number, method, head);
                this.finish_write(sent, window, cx, |this, outcome, _, cx| {
                    this.load(cx);
                    if outcome == MergeOutcome::Started {
                        this.notice = Some(
                            t(
                                "The host took the request and is still merging. Reload to see how \
                             it ended.",
                            )
                            .to_string(),
                        );
                    }
                });
            },
        );
    }

    pub(crate) fn close_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_write(cx) {
            return;
        }
        let message = tr!(
            "Close {mark}{number} without merging?",
            mark = self.kind.number_mark(),
            number = self.number
        );
        self.confirm(message, None, "Close", window, cx, |this, window, cx| {
            if !this.may_write(cx) {
                return;
            }
            let sent = this.host.clone().close(this.project.clone(), this.number);
            this.finish_write(sent, window, cx, |this, (), _, cx| this.load(cx));
        });
    }

    pub(crate) fn set_method(&mut self, method: MergeMethod, cx: &mut Context<Self>) {
        self.method = Some(method);
        cx.notify();
    }

    pub(crate) fn open_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        // The host wrote it, so it is checked like a link in a comment.
        crate::remote_markdown::open_link(&Default::default(), url, window, cx);
    }
}

impl EventEmitter<()> for ReviewView {}

impl Focusable for ReviewView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ReviewView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!("{}{}", self.kind.number_mark(), self.number).into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<ui::Icon> {
        Some(ui::Icon::new(IconName::PullRequest))
    }
}
