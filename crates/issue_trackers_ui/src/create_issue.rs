//! The form that creates an issue: project or team, type, title, description.

use std::sync::Arc;

use editor::Editor;
use github_ui::reveal_hidden_characters;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, Render, Task, Window,
};
use i18n::{t, tr};
use issue_trackers::{Container, IssueTracker, IssueType, NewIssue};
use ui::{ContextMenu, DropdownMenu, DropdownStyle, prelude::*};
use workspace::{DismissDecision, ModalView};

use crate::connections::Connections;
use crate::issue_view::open_issue_tab;

pub struct CreateIssueModal {
    connection_id: String,
    tracker: Arc<dyn IssueTracker>,
    /// Jira asks for a type of issue; Linear has none.
    needs_type: bool,
    pub(crate) containers: Vec<Container>,
    container: Option<Container>,
    types: Vec<IssueType>,
    issue_type: Option<IssueType>,
    pub(crate) title: Entity<Editor>,
    description: Entity<Editor>,
    submitting: bool,
    pub(crate) error: Option<String>,
    load_task: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for CreateIssueModal {}

impl Focusable for CreateIssueModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.title.focus_handle(cx)
    }
}

impl ModalView for CreateIssueModal {
    /// Kept open while the issue is being created, so its answer has
    /// somewhere to go.
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(!self.submitting)
    }
}

impl CreateIssueModal {
    pub(crate) fn new(
        connection_id: String,
        tracker: Arc<dyn IssueTracker>,
        needs_type: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(t("Title"), window, cx);
            editor
        });
        let markup = Connections::global(cx).read(cx).markup(&connection_id);
        let description = cx.new(|cx| {
            let mut editor = Editor::auto_height(6, 16, window, cx);
            editor.set_soft_wrap();
            let placeholder = tr!("Description ({markup})", markup);
            editor.set_placeholder_text(&placeholder, window, cx);
            editor
        });
        let containers = tracker.containers();
        let load_task = cx.spawn(async move |this, cx| {
            let containers = containers.await;
            this.update(cx, |this, cx| {
                match containers {
                    Ok(containers) => this.containers = containers,
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        });
        Self {
            connection_id,
            tracker,
            needs_type,
            containers: Vec::new(),
            container: None,
            types: Vec::new(),
            issue_type: None,
            title,
            description,
            submitting: false,
            error: None,
            load_task: Some(load_task),
        }
    }

    pub(crate) fn choose_container(&mut self, container: Container, cx: &mut Context<Self>) {
        let id = container.id.clone();
        self.container = Some(container);
        self.types.clear();
        self.issue_type = None;
        self.error = None;
        if self.needs_type {
            let types = self.tracker.issue_types(id);
            self.load_task = Some(cx.spawn(async move |this, cx| {
                let types = types.await;
                this.update(cx, |this, cx| {
                    match types {
                        Ok(types) => {
                            this.issue_type = types.first().cloned();
                            this.types = types;
                        }
                        Err(error) => this.error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                })
                .ok();
            }));
        }
        cx.notify();
    }

    /// What is missing, or the issue to create.
    fn draft(&self, cx: &App) -> Result<NewIssue, &'static str> {
        let container = self
            .container
            .as_ref()
            .ok_or(t("Choose where the issue goes."))?;
        if self.needs_type && self.issue_type.is_none() {
            return Err(t("Choose a type for the issue."));
        }
        let title = self.title.read(cx).text(cx).trim().to_string();
        if title.is_empty() {
            return Err(t("A title is required."));
        }
        Ok(NewIssue {
            container: container.id.clone(),
            issue_type: self.issue_type.as_ref().map(|one| one.id.clone()),
            title,
            description: self.description.read(cx).text(cx),
        })
    }

    pub(crate) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        let draft = match self.draft(cx) {
            Ok(draft) => draft,
            Err(missing) => {
                self.error = Some(missing.to_string());
                cx.notify();
                return;
            }
        };
        let connections = Connections::global(cx);
        if connections.read(cx).get(&self.connection_id).is_none() {
            self.error =
                Some(t("This connection was disconnected, so nothing was sent.").to_string());
            cx.notify();
            return;
        }
        self.submitting = true;
        self.error = None;
        let created = self.tracker.create_issue(draft);
        cx.spawn_in(window, async move |this, cx| {
            let created = created.await;
            this.update_in(cx, |this, window, cx| {
                this.submitting = false;
                match created {
                    Ok(created) => {
                        cx.emit(DismissEvent);
                        open_issue_tab(
                            this.connection_id.clone(),
                            this.tracker.clone(),
                            created.id,
                            window,
                            cx,
                        );
                    }
                    // What was typed stays; nothing is sent again by itself.
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn render_choices(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let containers = self.containers.clone();
        let container_menu = ContextMenu::build(window, cx, {
            let this = this.clone();
            move |mut menu, _, _| {
                for container in containers {
                    let this = this.clone();
                    let name = format!(
                        "{} ({})",
                        reveal_hidden_characters(&container.name),
                        reveal_hidden_characters(&container.key)
                    );
                    menu = menu.entry(name, None, move |_, cx| {
                        this.update(cx, |this, cx| this.choose_container(container.clone(), cx))
                            .ok();
                    });
                }
                menu
            }
        });
        let container_label = self.container.as_ref().map_or_else(
            || {
                if self.needs_type {
                    t("Choose a project").to_string()
                } else {
                    t("Choose a team").to_string()
                }
            },
            |container| reveal_hidden_characters(&container.name).into_owned(),
        );
        let types = self.types.clone();
        let type_menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for kind in types {
                let this = this.clone();
                let name = reveal_hidden_characters(&kind.name).into_owned();
                menu = menu.entry(name, None, move |_, cx| {
                    this.update(cx, |this, cx| {
                        this.issue_type = Some(kind.clone());
                        cx.notify();
                    })
                    .ok();
                });
            }
            menu
        });
        h_flex()
            .gap_2()
            .child(
                DropdownMenu::new("new-issue-container", container_label, container_menu)
                    .style(DropdownStyle::Outlined),
            )
            .when(self.needs_type, |row| {
                let label = self.issue_type.as_ref().map_or_else(
                    || t("Type").to_string(),
                    |kind| reveal_hidden_characters(&kind.name).into_owned(),
                );
                row.child(
                    DropdownMenu::new("new-issue-type", label, type_menu)
                        .style(DropdownStyle::Outlined)
                        .disabled(self.types.is_empty()),
                )
            })
    }
}

impl Render for CreateIssueModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |editor: Entity<Editor>, cx: &App| {
            div()
                .w_full()
                .px_2()
                .py_1()
                .border_1()
                .rounded_md()
                .border_color(cx.theme().colors().border)
                .child(editor)
        };
        let choices = self.render_choices(window, cx);
        v_flex()
            .key_context("CreateIssueModal")
            .elevation_3(cx)
            .w(rems(34.))
            .p_4()
            .gap_2()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(Label::new(t("New Issue")))
            .child(choices)
            .child(field(self.title.clone(), cx))
            .child(field(self.description.clone(), cx))
            .children(self.error.clone().map(|error| {
                Label::new(reveal_hidden_characters(&error).into_owned())
                    .size(LabelSize::Small)
                    .color(Color::Error)
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-new-issue", t("Cancel"))
                            .disabled(self.submitting)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new(
                            "create-issue",
                            if self.submitting {
                                t("Creating…")
                            } else {
                                t("Create Issue")
                            },
                        )
                        .style(ButtonStyle::Filled)
                        .disabled(self.submitting)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}
