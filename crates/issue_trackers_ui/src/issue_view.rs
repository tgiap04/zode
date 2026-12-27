//! One issue in its own tab: what was read, and the changes the user makes.
//!
//! A write is sent once. When its answer is lost the tab says it may have been
//! applied, keeps what was typed and reads the issue again.

use std::sync::Arc;

use editor::Editor;
use futures::FutureExt as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};
use i18n::{t, tr};
use issue_trackers::{
    Comment, IssueDetail, IssueTracker, Person, TrackerError, TrackerFuture, Transition,
};
use ui::IconName;
use workspace::item::Item;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};
use zode_actions::{IssueReference, WorktreeIssue};

use git_ui::branch_panel::create_worktree_for_issue;
use github_ui::reveal_hidden_characters;

use crate::connections::Connections;
use crate::remote_markdown::{RemoteMarkdown, open_link};

/// Opens `id` in its own tab, or brings the tab it already has forward.
pub(crate) fn open_issue_tab(
    connection_id: String,
    tracker: Arc<dyn IssueTracker>,
    id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    // The caller is usually the active tab, which opening another reaches
    // back into.
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| {
            let existing = workspace.items_of_type::<IssueView>(cx).find(|view| {
                let view = view.read(cx);
                view.connection_id == connection_id && view.id == id
            });
            if let Some(existing) = existing {
                workspace.activate_item(&existing, true, true, window, cx);
                return;
            }
            let view = cx.new(|cx| IssueView::new(connection_id, tracker, id, window, cx));
            workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
        });
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    Description,
}

pub(crate) struct IssueComment {
    pub(crate) comment: Comment,
    pub(crate) body: Entity<RemoteMarkdown>,
}

pub(crate) struct Edit {
    pub(crate) field: Field,
    pub(crate) editor: Entity<Editor>,
    /// The text the edit started from, to notice someone else's change
    /// before overwriting it.
    base: String,
}

pub(crate) struct PeopleSearch {
    pub(crate) editor: Entity<Editor>,
    pub(crate) found: Option<Vec<Person>>,
    pub(crate) error: Option<TrackerError>,
    task: Option<Task<()>>,
}

pub struct IssueView {
    pub(crate) focus_handle: FocusHandle,
    connections: Entity<Connections>,
    connection_id: String,
    /// Dropped, with the secret it holds, when the connection is.
    tracker: Option<Arc<dyn IssueTracker>>,
    id: String,
    pub(crate) detail: Option<IssueDetail>,
    pub(crate) error: Option<TrackerError>,
    pub(crate) body: Option<Entity<RemoteMarkdown>>,
    pub(crate) comments: Vec<IssueComment>,
    pub(crate) next_comments: Option<String>,
    pub(crate) comments_error: Option<TrackerError>,
    pub(crate) transitions: Vec<Transition>,
    pub(crate) transitions_error: Option<TrackerError>,
    pub(crate) composer: Entity<Editor>,
    pub(crate) edit: Option<Edit>,
    pub(crate) people: Option<PeopleSearch>,
    pub(crate) writing: bool,
    pub(crate) write_error: Option<String>,
    load_task: Option<Task<()>>,
    more_task: Option<Task<()>>,
    _connections_changed: Subscription,
}

fn text_editor(
    lines: usize,
    placeholder: &str,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = if lines > 1 {
            let mut editor = Editor::auto_height(lines, 20, window, cx);
            editor.set_soft_wrap();
            editor
        } else {
            Editor::single_line(window, cx)
        };
        editor.set_placeholder_text(placeholder, window, cx);
        editor.set_text(text, window, cx);
        editor
    })
}

impl IssueView {
    fn new(
        connection_id: String,
        tracker: Arc<dyn IssueTracker>,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let connections = Connections::global(cx);
        let changed = cx.observe(&connections, |this, connections, cx| {
            if connections.read(cx).get(&this.connection_id).is_none() {
                this.tracker = None;
                this.load_task = None;
                this.more_task = None;
                this.people = None;
            }
            cx.notify();
        });
        let placeholder = tr!(
            "Write a comment ({markup})",
            markup = connections.read(cx).markup(&connection_id)
        );
        let composer = text_editor(3, &placeholder, "", window, cx);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            connections,
            connection_id,
            tracker: Some(tracker),
            id,
            detail: None,
            error: None,
            body: None,
            comments: Vec::new(),
            next_comments: None,
            comments_error: None,
            transitions: Vec::new(),
            transitions_error: None,
            composer,
            edit: None,
            people: None,
            writing: false,
            write_error: None,
            load_task: None,
            more_task: None,
            _connections_changed: changed,
        };
        this.load(cx);
        this
    }

    #[cfg(test)]
    pub(crate) fn issue_id(&self) -> &str {
        &self.id
    }

    /// Reads the issue, its first comments and its transitions.
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        let Some(tracker) = self.tracker.clone() else {
            return;
        };
        self.error = None;
        self.more_task = None;
        let detail = tracker.issue(self.id.clone());
        let comments = tracker.comments(self.id.clone(), None);
        let transitions = tracker.transitions(self.id.clone());
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let (detail, comments, transitions) = futures::join!(detail, comments, transitions);
            this.update(cx, |this, cx| {
                match detail {
                    Ok(detail) => {
                        this.body = (!detail.description.trim().is_empty())
                            .then(|| cx.new(|cx| RemoteMarkdown::new(&detail.description, cx)));
                        this.detail = Some(detail);
                    }
                    Err(error) => this.error = Some(error),
                }
                match comments {
                    Ok(page) => {
                        this.comments.clear();
                        this.comments_error = None;
                        this.add_comments(page.items, cx);
                        this.next_comments = page.next;
                    }
                    Err(error) => this.comments_error = Some(error),
                }
                match transitions {
                    Ok(transitions) => {
                        this.transitions = transitions;
                        this.transitions_error = None;
                    }
                    Err(error) => this.transitions_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn add_comments(&mut self, comments: Vec<Comment>, cx: &mut Context<Self>) {
        for comment in comments {
            // A later page can hold a comment already sent from here.
            if self.comments.iter().any(|one| one.comment.id == comment.id) {
                continue;
            }
            let body = cx.new(|cx| RemoteMarkdown::new(&comment.body, cx));
            self.comments.push(IssueComment { comment, body });
        }
    }

    pub(crate) fn load_more_comments(&mut self, cx: &mut Context<Self>) {
        let (Some(tracker), Some(cursor)) = (self.tracker.clone(), self.next_comments.clone())
        else {
            return;
        };
        let page = tracker.comments(self.id.clone(), Some(cursor));
        self.comments_error = None;
        self.more_task = Some(cx.spawn(async move |this, cx| {
            let page = page.await;
            this.update(cx, |this, cx| {
                match page {
                    Ok(page) => {
                        this.add_comments(page.items, cx);
                        this.next_comments = page.next;
                    }
                    Err(error) => this.comments_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn is_disconnected(&self, cx: &App) -> bool {
        self.connections.read(cx).get(&self.connection_id).is_none()
    }

    pub(crate) fn can_change(&self) -> bool {
        !self.writing && self.tracker.is_some()
    }

    /// Sends one change, once. Further changes wait until it is answered.
    fn write<T: 'static>(
        &mut self,
        operation: impl FnOnce(Arc<dyn IssueTracker>, String) -> TrackerFuture<T>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.writing {
            return;
        }
        let Some(tracker) = self.tracker.clone() else {
            self.write_error =
                Some(t("This connection was disconnected, so nothing was sent.").to_string());
            cx.notify();
            return;
        };
        self.writing = true;
        self.write_error = None;
        let request = operation(tracker, self.id.clone());
        // Detached: a change on its way is not dropped with the tab.
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.writing = false;
                match result {
                    Ok(value) => done(this, value, cx),
                    Err(error) => {
                        this.write_error = Some(format!("{error:#}"));
                        if error.may_have_been_applied() {
                            this.load(cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn send_comment(&mut self, cx: &mut Context<Self>) {
        let sent = self.composer.read(cx).text(cx);
        let body = sent.trim().to_string();
        if body.is_empty() {
            return;
        }
        self.write(
            |tracker, id| tracker.add_comment(id, body),
            move |this, comment, cx| {
                this.add_comments(vec![comment], cx);
                // Kept when more was typed while it was on its way.
                let buffer = this.composer.read(cx).buffer().read(cx).as_singleton();
                if this.composer.read(cx).text(cx) == sent
                    && let Some(buffer) = buffer
                {
                    buffer.update(cx, |buffer, cx| {
                        buffer.set_text("", cx);
                    });
                }
            },
            cx,
        );
    }

    /// A transition that wants fields filled in is left to the browser.
    pub(crate) fn transition_to(
        &mut self,
        transition: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let needs_fields = self
            .transitions
            .iter()
            .any(|one| one.id == transition && !one.required_fields.is_empty());
        if needs_fields {
            self.open_in_browser(window, cx);
            return;
        }
        let transition = transition.to_string();
        self.write(
            |tracker, id| tracker.transition(id, transition),
            |this, (), cx| this.load(cx),
            cx,
        );
    }

    pub(crate) fn open_in_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(detail) = &self.detail {
            open_link(&Default::default(), &detail.url, window, cx);
        }
    }

    /// Opens the form for a worktree to work on this issue in. No tracker says
    /// which repository an issue is about, so it is made from the one in use.
    pub(crate) fn new_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(detail), Some(workspace)) = (&self.detail, Workspace::for_window(window, cx))
        else {
            return;
        };
        let Some(tracker) = self
            .connections
            .read(cx)
            .get(&self.connection_id)
            .map(|connection| connection.kind.service().to_string())
        else {
            return;
        };
        let issue = WorktreeIssue {
            reference: IssueReference::Tracker {
                tracker,
                key: reveal_hidden_characters(&detail.summary.key).into_owned(),
            },
            title: reveal_hidden_characters(&detail.summary.title).into_owned(),
            url: detail.url.clone(),
            body: detail.description.clone(),
        };
        // The form reads this view's window, which is being updated.
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                let repository = workspace.project().read(cx).active_repository(cx);
                match repository {
                    Some(repository) => {
                        create_worktree_for_issue(workspace, &repository, issue, window, cx)
                    }
                    None => {
                        struct NoRepository;
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<NoRepository>(),
                                t("This project has no Git repository. Open one to make a worktree \
                                 for the issue."),
                            ),
                            cx,
                        );
                    }
                }
            });
        });
    }

    /// Opens a parent or child of this issue.
    pub(crate) fn open_related(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tracker) = self.tracker.clone() else {
            return;
        };
        open_issue_tab(self.connection_id.clone(), tracker, id, window, cx);
    }

    pub(crate) fn assign_to_me(&mut self, cx: &mut Context<Self>) {
        self.write(
            |tracker, id| {
                async move {
                    let me = tracker.viewer().await?;
                    tracker.assign(id, Some(me.id)).await
                }
                .boxed()
            },
            |this, (), cx| this.load(cx),
            cx,
        );
    }

    pub(crate) fn assign(&mut self, person: Option<String>, cx: &mut Context<Self>) {
        self.write(
            |tracker, id| tracker.assign(id, person),
            |this, (), cx| {
                this.people = None;
                this.load(cx);
            },
            cx,
        );
    }

    pub(crate) fn choose_person(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = text_editor(1, t("Name, then press Enter"), "", window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        self.people = Some(PeopleSearch {
            editor,
            found: None,
            error: None,
            task: None,
        });
        cx.notify();
    }

    pub(crate) fn search_people(&mut self, cx: &mut Context<Self>) {
        let (Some(tracker), Some(people)) = (self.tracker.clone(), &mut self.people) else {
            return;
        };
        let query = people.editor.read(cx).text(cx).trim().to_string();
        let found = tracker.find_people(self.id.clone(), query);
        people.error = None;
        people.task = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            this.update(cx, |this, cx| {
                if let Some(people) = &mut this.people {
                    match found {
                        Ok(found) => people.found = Some(found),
                        Err(error) => people.error = Some(error),
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(crate) fn start_edit(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        // The answer to a save closes whatever edit is open.
        if self.writing {
            return;
        }
        let Some(detail) = &self.detail else {
            return;
        };
        let base = match field {
            Field::Title => detail.summary.title.clone(),
            Field::Description => match &detail.editable_description {
                Some(description) => description.clone(),
                None => return,
            },
        };
        let lines = match field {
            Field::Title => 1,
            Field::Description => 6,
        };
        let editor = text_editor(lines, "", &base, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        self.edit = Some(Edit {
            field,
            editor,
            base,
        });
        self.write_error = None;
        cx.notify();
    }

    pub(crate) fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        self.write_error = None;
        cx.notify();
    }

    /// Reads the issue first, and saves only over the text the edit began
    /// with.
    pub(crate) fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &self.edit else {
            return;
        };
        let field = edit.field;
        let base = edit.base.clone();
        let text = edit.editor.read(cx).text(cx);
        let text = match field {
            Field::Title => text.trim().to_string(),
            Field::Description => text,
        };
        if field == Field::Title && text.is_empty() {
            self.write_error = Some(t("A title is required.").to_string());
            cx.notify();
            return;
        }
        self.write(
            |tracker, id| {
                async move {
                    let current = tracker.issue(id.clone()).await?;
                    let now = match field {
                        Field::Title => Some(current.summary.title),
                        Field::Description => current.editable_description,
                    };
                    if now.as_deref() != Some(base.as_str()) {
                        return Err(TrackerError::InvalidInput {
                            message: t("It changed on the tracker since you started, so nothing \
                                      was saved. Copy your text, cancel and edit the new one.")
                            .to_string(),
                        });
                    }
                    match field {
                        Field::Title => tracker.set_title(id, text).await,
                        Field::Description => tracker.set_description(id, text).await,
                    }
                }
                .boxed()
            },
            |this, (), cx| {
                this.edit = None;
                this.load(cx);
            },
            cx,
        );
    }
}

impl EventEmitter<()> for IssueView {}

impl Focusable for IssueView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for IssueView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        match &self.detail {
            Some(detail) => format!(
                "{} {}",
                reveal_hidden_characters(&detail.summary.key),
                reveal_hidden_characters(&detail.summary.title)
            )
            .into(),
            None => t("Issue").into(),
        }
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<ui::Icon> {
        Some(ui::Icon::new(IconName::ListTodo))
    }
}
