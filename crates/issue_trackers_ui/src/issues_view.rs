//! The tab's state: which connection, which list, and the pages read so far.
//! Nothing is read again unless the user asks.

use std::sync::Arc;

use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};
use i18n::{mark, t};
use issue_trackers::{
    Container, IssueList, IssueQuery, IssueSummary, IssueTracker, TrackerError, TrackerKind,
};
use ui::IconName;
use workspace::Workspace;
use workspace::item::Item;

use crate::connect_form::{ConnectForm, ConnectFormEvent};
use crate::connections::Connections;
use crate::create_issue::CreateIssueModal;
use crate::issue_view::open_issue_tab;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListChoice {
    AssignedToMe,
    ReportedByMe,
    RecentlyUpdated,
}

impl ListChoice {
    pub(crate) const ALL: [Self; 3] = [
        Self::AssignedToMe,
        Self::ReportedByMe,
        Self::RecentlyUpdated,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::AssignedToMe => t("Assigned to Me"),
            Self::ReportedByMe => t("Reported by Me"),
            Self::RecentlyUpdated => t("Recently Updated"),
        }
    }
}

pub struct IssuesView {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) connections: Entity<Connections>,
    pub(crate) selected: Option<String>,
    pub(crate) tracker: Option<Arc<dyn IssueTracker>>,
    pub(crate) form: Option<Entity<ConnectForm>>,
    /// Whose account the selected connection is.
    pub(crate) account: Option<String>,
    pub(crate) list: ListChoice,
    /// The words or JQL last searched for, in place of `list`.
    pub(crate) searched: Option<String>,
    /// Jira only: the search box holds JQL, sent as typed.
    pub(crate) jql: bool,
    pub(crate) search_editor: Entity<Editor>,
    pub(crate) container: Option<Container>,
    pub(crate) containers: Vec<Container>,
    pub(crate) containers_error: Option<TrackerError>,
    pub(crate) issues: Vec<IssueSummary>,
    pub(crate) next: Option<String>,
    pub(crate) loading: bool,
    pub(crate) error: Option<TrackerError>,
    pub(crate) disconnect_error: Option<String>,
    load_task: Option<Task<()>>,
    select_task: Option<Task<()>>,
    containers_task: Option<Task<()>>,
    form_subscription: Option<Subscription>,
    _connections_changed: Subscription,
}

impl IssuesView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let connections = Connections::global(cx);
        let changed = cx.observe_in(&connections, window, |this, connections, window, cx| {
            let gone = this
                .selected
                .as_deref()
                .is_some_and(|id| connections.read(cx).get(id).is_none());
            if gone {
                this.select_first(window, cx);
            }
            cx.notify();
        });
        let search_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(
                mark("Search issues, then press Enter"),
                window,
                cx,
            );
            editor
        });
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            connections,
            selected: None,
            tracker: None,
            form: None,
            account: None,
            list: ListChoice::AssignedToMe,
            searched: None,
            jql: false,
            search_editor,
            container: None,
            containers: Vec::new(),
            containers_error: None,
            issues: Vec::new(),
            next: None,
            loading: false,
            error: None,
            disconnect_error: None,
            load_task: None,
            select_task: None,
            containers_task: None,
            form_subscription: None,
            _connections_changed: changed,
        };
        this.select_first(window, cx);
        this
    }

    fn select_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.connections.read(cx).list().first() {
            Some(connection) => {
                let id = connection.id.clone();
                self.select(id, cx);
            }
            None => {
                self.forget_what_was_read();
                self.selected = None;
                self.account = None;
                self.show_form(window, cx);
            }
        }
    }

    fn forget_what_was_read(&mut self) {
        self.tracker = None;
        self.container = None;
        self.containers.clear();
        self.containers_error = None;
        self.issues.clear();
        self.next = None;
        self.searched = None;
        self.jql = false;
        self.error = None;
        self.disconnect_error = None;
        self.loading = false;
        self.load_task = None;
        self.select_task = None;
        self.containers_task = None;
    }

    pub(crate) fn show_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = cx.new(|cx| ConnectForm::new(window, cx));
        self.form_subscription =
            Some(
                cx.subscribe_in(&form, window, |this, _, event: &ConnectFormEvent, _, cx| {
                    match event {
                        ConnectFormEvent::Connected(id) => {
                            this.form = None;
                            this.select(id.clone(), cx);
                        }
                        // With nothing to go back to, the form stays.
                        ConnectFormEvent::Cancelled => {
                            if this.selected.is_some() {
                                this.form = None;
                            }
                        }
                    }
                    cx.notify();
                }),
            );
        self.form = Some(form);
        cx.notify();
    }

    pub(crate) fn select(&mut self, id: String, cx: &mut Context<Self>) {
        self.forget_what_was_read();
        self.form = None;
        self.account = self
            .connections
            .read(cx)
            .get(&id)
            .map(|connection| connection.account.clone())
            .filter(|account| !account.is_empty());
        self.selected = Some(id);
        self.connect_selected(cx);
    }

    /// Gets the selected connection's tracker, then reads its first page and
    /// its projects.
    fn connect_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let tracker = self
            .connections
            .update(cx, |connections, cx| connections.tracker(&id, cx));
        self.loading = true;
        self.error = None;
        cx.notify();
        self.select_task = Some(cx.spawn(async move |this, cx| {
            let tracker = tracker.await;
            this.update(cx, |this, cx| match tracker {
                Ok(tracker) => {
                    this.tracker = Some(tracker);
                    this.read_containers(cx);
                    this.reload(cx);
                }
                Err(error) => {
                    this.loading = false;
                    this.error = Some(error);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn read_containers(&mut self, cx: &mut Context<Self>) {
        let Some(tracker) = self.tracker.clone() else {
            return;
        };
        self.containers_error = None;
        let containers = tracker.containers();
        self.containers_task = Some(cx.spawn(async move |this, cx| {
            let containers = containers.await;
            this.update(cx, |this, cx| {
                match containers {
                    Ok(containers) => this.containers = containers,
                    Err(error) => this.containers_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn query(&self) -> IssueQuery {
        let list = match &self.searched {
            Some(jql) if self.jql => IssueList::Jql(jql.clone()),
            Some(words) => IssueList::Search(words.clone()),
            None => match self.list {
                ListChoice::AssignedToMe => IssueList::AssignedToMe,
                ListChoice::ReportedByMe => IssueList::ReportedByMe,
                ListChoice::RecentlyUpdated => IssueList::RecentlyUpdated,
            },
        };
        IssueQuery {
            list,
            container: self.container.as_ref().map(|one| one.id.clone()),
        }
    }

    /// Reads the first page again.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        if self.tracker.is_none() {
            self.connect_selected(cx);
            return;
        }
        if self.containers_error.is_some() {
            self.read_containers(cx);
        }
        self.issues.clear();
        self.next = None;
        self.read_page(None, cx);
    }

    pub(crate) fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(cursor) = self.next.clone()
        {
            self.read_page(Some(cursor), cx);
        }
    }

    fn read_page(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        let Some(tracker) = self.tracker.clone() else {
            return;
        };
        let page = tracker.issues(self.query(), cursor);
        self.loading = true;
        self.error = None;
        cx.notify();
        // Replacing the task drops the read it replaces.
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let page = page.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match page {
                    Ok(page) => {
                        this.issues.extend(page.items);
                        this.next = page.next;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn set_list(&mut self, list: ListChoice, cx: &mut Context<Self>) {
        self.list = list;
        self.searched = None;
        self.reload(cx);
    }

    pub(crate) fn set_container(&mut self, container: Option<Container>, cx: &mut Context<Self>) {
        self.container = container;
        self.reload(cx);
    }

    /// Searches for what the box holds; an empty box goes back to the list.
    pub(crate) fn search(&mut self, cx: &mut Context<Self>) {
        let text = self.search_editor.read(cx).text(cx).trim().to_string();
        self.searched = Some(text).filter(|text| !text.is_empty());
        self.reload(cx);
    }

    pub(crate) fn is_jira(&self, cx: &App) -> bool {
        self.selected
            .as_deref()
            .and_then(|id| self.connections.read(cx).get(id))
            .is_some_and(|connection| connection.kind != TrackerKind::Linear)
    }

    pub(crate) fn disconnect(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        self.disconnect_error = None;
        let done = self
            .connections
            .update(cx, |connections, cx| connections.disconnect(id, cx));
        cx.spawn(async move |this, cx| {
            if let Err(error) = done.await {
                this.update(cx, |this, cx| {
                    this.disconnect_error = Some(format!("{error:#}"));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn new_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(tracker), Some(connection_id)) = (self.tracker.clone(), self.selected.clone())
        else {
            return;
        };
        let needs_type = self.is_jira(cx);
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        // Opening a modal reaches back into the active tab, which is this one.
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    CreateIssueModal::new(connection_id, tracker, needs_type, window, cx)
                });
            });
        });
    }

    pub(crate) fn open_issue(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(tracker), Some(connection_id)) = (self.tracker.clone(), self.selected.clone())
        else {
            return;
        };
        open_issue_tab(connection_id, tracker, id.to_string(), window, cx);
    }
}

impl EventEmitter<()> for IssuesView {}

impl Focusable for IssuesView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for IssuesView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        t("Issues").into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<ui::Icon> {
        Some(ui::Icon::new(IconName::ListTodo))
    }
}
