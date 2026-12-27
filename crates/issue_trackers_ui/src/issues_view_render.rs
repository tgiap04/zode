//! How the tab is drawn. Every word a tracker sent is shown with its hidden
//! characters made visible.

use github_ui::{reveal_hidden_characters, updated_label};
use gpui::{AnyElement, Context, IntoElement, Render, Window};
use i18n::{t, tr};
use issue_trackers::{Container, IssueSummary};
use time::OffsetDateTime;
use ui::{ContextMenu, DropdownMenu, DropdownStyle, IconPosition, Tooltip, prelude::*};

use crate::issues_view::{IssuesView, ListChoice};

fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

impl IssuesView {
    fn render_header(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let connections = self.connections.read(cx).list().to_vec();
        let current = connections
            .iter()
            .find(|connection| Some(&connection.id) == self.selected.as_ref())
            .cloned();
        let this = cx.entity().downgrade();
        let selected = self.selected.clone();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for connection in &connections {
                let this = this.clone();
                let id = connection.id.clone();
                menu = menu.toggleable_entry(
                    format!("{} ({})", connection.name, connection.kind.label()),
                    selected.as_ref() == Some(&connection.id),
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        this.update(cx, |this, cx| this.select(id.clone(), cx)).ok();
                    },
                );
            }
            menu
        });
        let Some(current) = current else {
            return div().into_any_element();
        };
        h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .child(
                DropdownMenu::new("tracker-connection", current.name, menu)
                    .style(DropdownStyle::Outlined),
            )
            .children(self.account.as_ref().map(|account| {
                muted(tr!(
                    "Connected as {account}",
                    account = reveal_hidden_characters(account)
                ))
            }))
            .child(div().flex_1())
            .child(
                Button::new("add-connection", t("Add Connection"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_form(window, cx))),
            )
            .child(
                Button::new("disconnect-tracker", t("Disconnect"))
                    .tooltip(Tooltip::text(t("Deletes the saved secret")))
                    .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx))),
            )
            .into_any_element()
    }

    fn render_container_filter(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let containers = self.containers.clone();
        let current = self.container.clone();
        let this = cx.entity().downgrade();
        let every = if self.is_jira(cx) {
            t("All Projects")
        } else {
            t("All Teams")
        };
        let label = current.as_ref().map_or(every.into(), |container| {
            reveal_hidden_characters(&container.name).into_owned()
        });
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let entry = |menu: ContextMenu, name: String, choice: Option<Container>| {
                let this = this.clone();
                let chosen = current == choice;
                menu.toggleable_entry(name, chosen, IconPosition::Start, None, move |_, cx| {
                    this.update(cx, |this, cx| this.set_container(choice.clone(), cx))
                        .ok();
                })
            };
            let mut menu = entry(menu, every.to_string(), None);
            for container in containers {
                let name = format!(
                    "{} ({})",
                    reveal_hidden_characters(&container.name),
                    reveal_hidden_characters(&container.key)
                );
                menu = entry(menu, name, Some(container));
            }
            menu
        });
        DropdownMenu::new("tracker-container", label, menu)
            .style(DropdownStyle::Outlined)
            .into_any_element()
    }

    fn render_filters(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let searching = self.searched.is_some();
        let jql = self.jql;
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .flex_wrap()
                    .children(ListChoice::ALL.into_iter().map(|choice| {
                        Button::new(choice.label(), choice.label())
                            .toggle_state(!searching && self.list == choice)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.search_editor
                                    .update(cx, |editor, cx| editor.clear(window, cx));
                                this.set_list(choice, cx);
                            }))
                    }))
                    .child(div().flex_1())
                    .child(self.render_container_filter(window, cx))
                    .child(
                        Button::new("refresh-issues", t("Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(
                        Button::new("new-issue", t("New Issue"))
                            .style(ButtonStyle::Filled)
                            .disabled(self.tracker.is_none())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_issue(window, cx)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .border_1()
                            .rounded_md()
                            .border_color(cx.theme().colors().border)
                            .child(self.search_editor.clone()),
                    )
                    .when(self.is_jira(cx), |row| {
                        row.child(
                            Button::new("tracker-jql", t("JQL"))
                                .toggle_state(jql)
                                .tooltip(Tooltip::text(t(
                                    "Send the search box as a JQL query, exactly as typed",
                                )))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.jql = !this.jql;
                                    if this.searched.is_some() {
                                        this.search(cx);
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(jql && searching && self.container.is_some(), |column| {
                column.child(muted(t(
                    "A JQL query is not limited to the chosen project.",
                )))
            })
            .into_any_element()
    }

    fn render_row(
        &self,
        index: usize,
        issue: &IssueSummary,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = issue.id.clone();
        let mut facts = vec![reveal_hidden_characters(&issue.status.name).into_owned()];
        if let Some(priority) = &issue.priority {
            facts.push(reveal_hidden_characters(priority).into_owned());
        }
        facts.push(issue.assignee.as_ref().map_or_else(
            || t("Unassigned").to_string(),
            |person| reveal_hidden_characters(&person.name).into_owned(),
        ));
        facts.push(updated_label(&issue.updated_at, now));
        v_flex()
            .id(("tracker-issue", index))
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|row| row.bg(cx.theme().colors().element_hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_issue(&id, window, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .child(muted(reveal_hidden_characters(&issue.key).into_owned()))
                    .child(div().flex_1().min_w_0().child(
                        Label::new(reveal_hidden_characters(&issue.title).into_owned()).truncate(),
                    )),
            )
            .child(muted(facts.join(" · ")))
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let now = OffsetDateTime::now_utc();
        v_flex()
            .w_full()
            .children(
                self.issues
                    .iter()
                    .enumerate()
                    .map(|(index, issue)| self.render_row(index, issue, now, cx))
                    .collect::<Vec<_>>(),
            )
            .children(self.error.as_ref().map(|error| {
                v_flex()
                    .gap_1()
                    .p_2()
                    .child(
                        Label::new(reveal_hidden_characters(&format!("{error:#}")).into_owned())
                            .color(Color::Error),
                    )
                    .child(
                        h_flex().child(
                            Button::new("retry-issues", t("Retry"))
                                .style(ButtonStyle::Outlined)
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                        ),
                    )
            }))
            .when(self.loading, |list| list.child(muted(t("Loading…"))))
            .when(
                !self.loading && self.error.is_none() && self.issues.is_empty(),
                |list| list.child(muted(t("No issues here."))),
            )
            .when(self.next.is_some() && !self.loading, |list| {
                list.child(
                    h_flex().child(
                        Button::new("more-issues", t("Load More"))
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                    ),
                )
            })
            .into_any_element()
    }
}

impl Render for IssuesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(window, cx);
        let body = match &self.form {
            Some(form) => form.clone().into_any_element(),
            None => v_flex()
                .w_full()
                .gap_2()
                .child(self.render_filters(window, cx))
                .children(
                    self.containers_error
                        .as_ref()
                        .map(|error| muted(tr!("The filter could not be read: {error}", error))),
                )
                .child(self.render_list(cx))
                .into_any_element(),
        };
        v_flex()
            .id("tracker-issues")
            .key_context("IssueTrackers")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .bg(cx.theme().colors().editor_background)
            .when(self.form.is_none(), |this| {
                this.on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.search(cx)))
            })
            .child(header)
            .children(self.disconnect_error.clone().map(|error| {
                Label::new(reveal_hidden_characters(&error).into_owned()).color(Color::Error)
            }))
            .child(body)
    }
}
