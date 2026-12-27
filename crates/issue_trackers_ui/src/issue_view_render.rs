//! How an issue's tab is drawn.

use github_ui::{reveal_hidden_characters, updated_label};
use gpui::{AnyElement, Context, IntoElement, Render, Window};
use i18n::{t, tr};
use issue_trackers::{IssueDetail, IssueLink};
use time::OffsetDateTime;
use ui::{ContextMenu, DropdownMenu, DropdownStyle, prelude::*};

use crate::issue_view::{Field, IssueView};

fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

fn error_label(text: impl AsRef<str>) -> Label {
    Label::new(shown(text.as_ref()))
        .size(LabelSize::Small)
        .color(Color::Error)
}

fn shown(text: &str) -> String {
    reveal_hidden_characters(text).into_owned()
}

fn boxed_editor(editor: impl IntoElement, cx: &App) -> Div {
    div()
        .w_full()
        .px_2()
        .py_1()
        .border_1()
        .rounded_md()
        .border_color(cx.theme().colors().border)
        .child(editor)
}

impl IssueView {
    fn render_edit(&self, field: Field, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.edit.as_ref().filter(|edit| edit.field == field)?;
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .child(boxed_editor(edit.editor.clone(), cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("save-edit", t("Save"))
                                .style(ButtonStyle::Filled)
                                .disabled(self.writing)
                                .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx))),
                        )
                        .child(
                            Button::new("cancel-edit", t("Cancel"))
                                .disabled(self.writing)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_status(
        &self,
        detail: &IssueDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let transitions = self.transitions.clone();
        let this = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for transition in &transitions {
                let this = this.clone();
                let id = transition.id.clone();
                let mut label = format!(
                    "{} → {}",
                    shown(&transition.name),
                    shown(&transition.status.name)
                );
                if !transition.required_fields.is_empty() {
                    label = tr!(
                        "{label} (needs {fields}; opens the browser)",
                        label,
                        fields = shown(&transition.required_fields.join(", "))
                    );
                }
                menu = menu.entry(label, None, move |window, cx| {
                    this.update(cx, |this, cx| this.transition_to(&id, window, cx))
                        .ok();
                });
            }
            menu
        });
        DropdownMenu::new("issue-status", shown(&detail.summary.status.name), menu)
            .style(DropdownStyle::Outlined)
            .disabled(!self.can_change() || self.transitions.is_empty())
            .into_any_element()
    }

    fn render_assignee(&self, detail: &IssueDetail, cx: &mut Context<Self>) -> AnyElement {
        let assignee = detail.summary.assignee.as_ref();
        let name = assignee.map_or_else(|| t("Unassigned").to_string(), |who| shown(&who.name));
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(muted(tr!("Assignee: {name}", name)))
                    .child(
                        Button::new("assign-me", t("Assign to Me"))
                            .disabled(!self.can_change())
                            .on_click(cx.listener(|this, _, _, cx| this.assign_to_me(cx))),
                    )
                    .child(
                        Button::new("assign-other", t("Assign…"))
                            .disabled(!self.can_change())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_person(window, cx)),
                            ),
                    )
                    .when(assignee.is_some(), |row| {
                        row.child(
                            Button::new("unassign", t("Unassign"))
                                .disabled(!self.can_change())
                                .on_click(cx.listener(|this, _, _, cx| this.assign(None, cx))),
                        )
                    }),
            )
            .children(self.people.as_ref().map(|people| {
                v_flex()
                    .w_full()
                    .gap_1()
                    .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.search_people(cx)))
                    .child(boxed_editor(people.editor.clone(), cx))
                    .children(
                        people
                            .error
                            .as_ref()
                            .map(|error| error_label(format!("{error:#}"))),
                    )
                    .children(
                        people
                            .found
                            .as_ref()
                            .is_some_and(Vec::is_empty)
                            .then(|| muted(t("No one matches."))),
                    )
                    .children(
                        people
                            .found
                            .iter()
                            .flatten()
                            .enumerate()
                            .map(|(index, person)| {
                                let id = person.id.clone();
                                h_flex().child(
                                    Button::new(("person", index), shown(&person.name)).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.assign(Some(id.clone()), cx)
                                        }),
                                    ),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    fn render_link(&self, index: usize, link: &IssueLink, cx: &mut Context<Self>) -> AnyElement {
        let id = link.id.clone();
        let mut label = format!("{} {}", shown(&link.key), shown(&link.title));
        if let Some(status) = &link.status {
            label = format!("{label} · {}", shown(status));
        }
        h_flex()
            .child(Button::new(("related-issue", index), label).on_click(
                cx.listener(move |this, _, window, cx| this.open_related(id.clone(), window, cx)),
            ))
            .into_any_element()
    }

    fn render_family(&self, detail: &IssueDetail, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .gap_1()
            .when_some(detail.parent.as_ref(), |column, parent| {
                column
                    .child(muted(t("Parent")))
                    .child(self.render_link(0, parent, cx))
            })
            .map(|column| match &detail.children {
                Ok(children) if children.is_empty() => column,
                Ok(children) => column
                    .child(muted(t("Children")))
                    .children(
                        children
                            .iter()
                            .enumerate()
                            .map(|(index, child)| self.render_link(index + 1, child, cx))
                            .collect::<Vec<_>>(),
                    )
                    .when(detail.has_more_children, |column| {
                        column.child(muted(t("There are more; open the issue in the browser.")))
                    }),
                Err(error) => column.child(error_label(tr!(
                    "The child issues could not be read: {error}",
                    error
                ))),
            })
            .into_any_element()
    }

    fn render_description(&self, detail: &IssueDetail, cx: &mut Context<Self>) -> AnyElement {
        let editing = self.render_edit(Field::Description, cx);
        let is_editing = editing.is_some();
        v_flex()
            .w_full()
            .gap_1()
            .child(h_flex().gap_2().child(muted(t("Description"))).when(
                !is_editing && detail.editable_description.is_some(),
                |row| {
                    row.child(
                        Button::new("edit-description", t("Edit")).on_click(cx.listener(
                            |this, _, window, cx| this.start_edit(Field::Description, window, cx),
                        )),
                    )
                },
            ))
            .when(detail.editable_description.is_none(), |column| {
                column.child(muted(t(
                    "Edit this description in the browser: Zode cannot keep its formatting.",
                )))
            })
            .map(|column| match editing {
                Some(editing) => column.child(editing),
                None => match &self.body {
                    Some(body) => column.child(body.clone()),
                    None => column.child(muted(t("No description."))),
                },
            })
            .into_any_element()
    }

    fn render_comments(&self, cx: &mut Context<Self>) -> AnyElement {
        let now = OffsetDateTime::now_utc();
        v_flex()
            .w_full()
            .gap_2()
            .child(muted(t("Comments")))
            .children(self.comments.iter().map(|comment| {
                v_flex()
                    .w_full()
                    .gap_1()
                    .p_2()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().colors().border_variant)
                    .child(muted(format!(
                        "{} · {}",
                        shown(&comment.comment.author),
                        updated_label(&comment.comment.created_at, now)
                    )))
                    .child(comment.body.clone())
            }))
            .children(
                self.comments_error.as_ref().map(|error| {
                    error_label(tr!("The comments could not be read: {error}", error))
                }),
            )
            .when(self.next_comments.is_some(), |column| {
                column.child(
                    h_flex().child(
                        Button::new("more-comments", t("Load More Comments"))
                            .on_click(cx.listener(|this, _, _, cx| this.load_more_comments(cx))),
                    ),
                )
            })
            .child(boxed_editor(self.composer.clone(), cx))
            .child(
                h_flex().child(
                    Button::new(
                        "send-comment",
                        if self.writing {
                            t("Sending…")
                        } else {
                            t("Comment")
                        },
                    )
                    .style(ButtonStyle::Filled)
                    .disabled(!self.can_change())
                    .on_click(cx.listener(|this, _, _, cx| this.send_comment(cx))),
                ),
            )
            .into_any_element()
    }

    fn render_issue(
        &self,
        detail: &IssueDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut facts = Vec::new();
        if let Some(priority) = &detail.summary.priority {
            facts.push(tr!("Priority: {priority}", priority = shown(priority)));
        }
        if !detail.labels.is_empty() {
            facts.push(tr!(
                "Labels: {labels}",
                labels = shown(&detail.labels.join(", "))
            ));
        }
        let title = self.render_edit(Field::Title, cx);
        v_flex()
            .w_full()
            .max_w(rems(56.))
            .gap_3()
            .map(|column| match title {
                Some(editing) => column.child(editing),
                None => {
                    column.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_start()
                            .child(div().flex_1().min_w_0().child(
                                Label::new(shown(&detail.summary.title)).size(LabelSize::Large),
                            ))
                            .child(
                                Button::new("edit-title", t("Edit Title")).on_click(cx.listener(
                                    |this, _, window, cx| this.start_edit(Field::Title, window, cx),
                                )),
                            ),
                    )
                }
            })
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(muted(shown(&detail.summary.key)))
                    .child(self.render_status(detail, window, cx))
                    .child(Button::new("open-in-browser", t("Open in Browser")).on_click(
                        cx.listener(|this, _, window, cx| this.open_in_browser(window, cx)),
                    ))
                    .child(
                        Button::new("new-worktree", t("New Worktree"))
                            .tooltip(ui::Tooltip::text(
                                t("Make a worktree to work on this issue in, with an agent if you like"),
                            ))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_worktree(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("reload-issue", t("Reload"))
                            .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                    ),
            )
            .children(
                self.transitions_error.as_ref().map(|error| {
                    error_label(tr!("The status changes could not be read: {error}", error))
                }),
            )
            .child(self.render_assignee(detail, cx))
            .children((!facts.is_empty()).then(|| muted(facts.join(" · "))))
            .child(self.render_family(detail, cx))
            .child(self.render_description(detail, cx))
            .child(self.render_comments(cx))
            .into_any_element()
    }
}

impl Render for IssueView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let issue = self
            .detail
            .clone()
            .map(|detail| self.render_issue(&detail, window, cx));
        v_flex()
            .id("tracker-issue-tab")
            .key_context("IssueTrackerIssue")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .bg(cx.theme().colors().editor_background)
            .when(self.is_disconnected(cx), |this| {
                this.child(muted(t(
                    "This connection was disconnected. Nothing more is read or changed from here.",
                )))
            })
            .children(self.write_error.clone().map(error_label))
            .children(
                self.error
                    .as_ref()
                    .map(|error| error_label(format!("{error:#}"))),
            )
            .children((issue.is_none() && self.error.is_none()).then(|| muted(t("Loading…"))))
            .children(issue)
    }
}
