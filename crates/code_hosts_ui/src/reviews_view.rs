//! The tab's state: which connection, which project, and the pages of reviews
//! read so far. Nothing is read again unless the user asks.

use std::sync::Arc;

use code_hosts::{
    CodeHost, Connection, HostError, HostKind, ProjectPath, ReviewQuery, ReviewScope, ReviewState,
    ReviewSummary, typed_project,
};
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};
use i18n::{mark, t};
use project::Project;
use ui::IconName;
use workspace::Workspace;
use workspace::item::Item;

use crate::connect_form::{ConnectForm, ConnectFormEvent};
use crate::connections::Connections;
use crate::create_review::{CreateReviewModal, CreateTarget};
use crate::projects;
use crate::review_view::open_review_tab;

pub struct ReviewsView {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) workspace_project: Entity<Project>,
    pub(crate) connections: Entity<Connections>,
    pub(crate) selected: Option<String>,
    pub(crate) host: Option<Arc<dyn CodeHost>>,
    pub(crate) form: Option<Entity<ConnectForm>>,
    /// Whose account the selected connection is.
    pub(crate) account: Option<String>,
    /// The projects of the workspace's remotes on the selected connection.
    pub(crate) projects: Vec<ProjectPath>,
    /// Hosts of the workspace's remotes that are not connected.
    pub(crate) offers: Vec<(Option<HostKind>, String)>,
    pub(crate) project: Option<ProjectPath>,
    pub(crate) project_editor: Entity<Editor>,
    pub(crate) project_error: Option<String>,
    pub(crate) query: ReviewQuery,
    pub(crate) reviews: Vec<ReviewSummary>,
    pub(crate) next: Option<String>,
    pub(crate) loading: bool,
    pub(crate) error: Option<HostError>,
    pub(crate) disconnect_error: Option<String>,
    /// Why a review cannot be opened from here.
    pub(crate) create_problem: Option<String>,
    load_task: Option<Task<()>>,
    select_task: Option<Task<()>>,
    form_subscription: Option<Subscription>,
    _connections_changed: Subscription,
}

impl ReviewsView {
    pub fn new(project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        let project_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(
                mark("Another project, then press Enter"),
                window,
                cx,
            );
            editor
        });
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            workspace_project: project,
            connections,
            selected: None,
            host: None,
            form: None,
            account: None,
            projects: Vec::new(),
            offers: Vec::new(),
            project: None,
            project_editor,
            project_error: None,
            query: ReviewQuery::default(),
            reviews: Vec::new(),
            next: None,
            loading: false,
            error: None,
            disconnect_error: None,
            create_problem: None,
            load_task: None,
            select_task: None,
            form_subscription: None,
            _connections_changed: changed,
        };
        this.select_first(window, cx);
        this
    }

    /// Takes a connection that one of the workspace's remotes is on, or else
    /// the first.
    fn select_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let remotes = projects::remotes(&self.workspace_project, cx);
        let list = self.connections.read(cx).list();
        let chosen = list
            .iter()
            .find(|connection| !projects::detected(&remotes, connection).is_empty())
            .or_else(|| list.first())
            .map(|connection| connection.id.clone());
        match chosen {
            Some(id) => self.select(id, cx),
            None => {
                self.forget_what_was_read();
                self.selected = None;
                self.account = None;
                self.projects.clear();
                self.find_projects(cx);
                self.show_form(window, cx);
            }
        }
    }

    fn forget_what_was_read(&mut self) {
        self.host = None;
        self.project = None;
        self.reviews.clear();
        self.next = None;
        self.error = None;
        self.project_error = None;
        self.disconnect_error = None;
        self.create_problem = None;
        self.loading = false;
        self.load_task = None;
        self.select_task = None;
    }

    pub(crate) fn connection<'a>(&self, cx: &'a App) -> Option<&'a Connection> {
        self.connections.read(cx).get(self.selected.as_deref()?)
    }

    fn find_projects(&mut self, cx: &mut Context<Self>) {
        let remotes = projects::remotes(&self.workspace_project, cx);
        self.projects = self
            .connection(cx)
            .map(|connection| projects::detected(&remotes, connection))
            .unwrap_or_default();
        self.offers = projects::unconnected(&remotes, self.connections.read(cx).list());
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

    /// Shows the form filled in for the host a remote points at.
    pub(crate) fn connect_offer(
        &mut self,
        kind: Option<HostKind>,
        site: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_form(window, cx);
        if let Some(form) = &self.form {
            form.update(cx, |form, cx| form.prefill(kind, site, window, cx));
        }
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
        self.find_projects(cx);
        self.project = self.projects.first().cloned();
        self.connect_selected(cx);
    }

    /// Gets the selected connection's host, then reads the first page.
    fn connect_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let host = self
            .connections
            .update(cx, |connections, cx| connections.host(&id, cx));
        self.loading = true;
        self.error = None;
        cx.notify();
        self.select_task = Some(cx.spawn(async move |this, cx| {
            let host = host.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match host {
                    Ok(host) => {
                        this.host = Some(host);
                        this.read_first_page(cx);
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Looks at the remotes again and reads the first page again.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.find_projects(cx);
        if self.project.is_none() {
            self.project = self.projects.first().cloned();
        }
        if self.host.is_none() {
            self.connect_selected(cx);
            return;
        }
        self.read_first_page(cx);
    }

    fn read_first_page(&mut self, cx: &mut Context<Self>) {
        self.reviews.clear();
        self.next = None;
        self.create_problem = None;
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
        let (Some(host), Some(project)) = (self.host.clone(), self.project.clone()) else {
            cx.notify();
            return;
        };
        let page = host.reviews(project, self.query, cursor);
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
                        this.reviews.extend(page.items);
                        this.next = page.next;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn set_state(&mut self, state: ReviewState, cx: &mut Context<Self>) {
        self.query.state = state;
        self.read_first_page(cx);
    }

    pub(crate) fn set_scope(&mut self, scope: ReviewScope, cx: &mut Context<Self>) {
        self.query.scope = scope;
        self.read_first_page(cx);
    }

    pub(crate) fn set_project(&mut self, project: ProjectPath, cx: &mut Context<Self>) {
        self.project = Some(project);
        self.project_error = None;
        self.read_first_page(cx);
    }

    /// Goes to the project typed in the box.
    pub(crate) fn open_typed_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.project_editor.read(cx).text(cx);
        if text.trim().is_empty() {
            return;
        }
        let Some(typed) = self
            .connection(cx)
            .map(|connection| typed_project(&text, connection))
        else {
            return;
        };
        match typed {
            Ok(project) => {
                self.project_editor
                    .update(cx, |editor, cx| editor.clear(window, cx));
                self.set_project(project, cx);
            }
            Err(error) => {
                self.project_error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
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

    /// Opens the form for the branch a checkout of the project is on, or says
    /// why it cannot.
    pub(crate) fn new_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(host), Some(project), Some(connection)) = (
            self.host.clone(),
            self.project.clone(),
            self.connection(cx).cloned(),
        ) else {
            return;
        };
        let target = CreateTarget::find(&self.workspace_project, &connection, &project, cx);
        let target = match target {
            Ok(target) => target,
            Err(problem) => {
                self.create_problem = Some(problem);
                cx.notify();
                return;
            }
        };
        self.create_problem = None;
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        // Opening a modal reaches back into the active tab, which is this one.
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                let weak_workspace = cx.weak_entity();
                workspace.toggle_modal(window, cx, |window, cx| {
                    CreateReviewModal::new(weak_workspace, host, connection, target, window, cx)
                });
            });
        });
    }

    pub(crate) fn open_review(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(host), Some(project), Some(connection)) = (
            self.host.clone(),
            self.project.clone(),
            self.connection(cx).cloned(),
        ) else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                open_review_tab(workspace, &connection, host, project, number, window, cx);
            });
        });
    }
}

impl EventEmitter<()> for ReviewsView {}

impl Focusable for ReviewsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ReviewsView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        t("Reviews").into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<ui::Icon> {
        Some(ui::Icon::new(IconName::PullRequest))
    }
}
