//! How the tab is drawn. Every word a host sent is shown with its hidden
//! characters made visible.

use code_hosts::{HostKind, ReviewScope, ReviewState, ReviewSummary};
use github_ui::{reveal_hidden_characters, updated_label};
use gpui::{AnyElement, Context, IntoElement, Render, Window};
use i18n::{t, tr};
use time::OffsetDateTime;
use ui::{ContextMenu, DropdownMenu, DropdownStyle, IconPosition, Tooltip, prelude::*};

use crate::reviews_view::ReviewsView;

pub(crate) fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// `merge request` as a title of a button or a heading.
pub(crate) fn title_case(words: &str) -> String {
    words
        .split(' ')
        .map(|word| {
            let mut characters = word.chars();
            match characters.next() {
                Some(first) => first.to_uppercase().chain(characters).collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<String>>()
        .join(" ")
}

impl ReviewsView {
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
                DropdownMenu::new("code-host-connection", current.name, menu)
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
                Button::new("add-code-host", t("Add Connection"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_form(window, cx))),
            )
            .child(
                Button::new("disconnect-code-host", t("Disconnect"))
                    .tooltip(Tooltip::text(t("Deletes the saved token")))
                    .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx))),
            )
            .into_any_element()
    }

    fn render_offers(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.offers
            .iter()
            .enumerate()
            .map(|(index, (kind, site))| {
                let (kind, site) = (*kind, site.clone());
                h_flex()
                    .gap_2()
                    .child(muted(tr!(
                        "A remote of this project is on {site}, which is not connected.",
                        site = reveal_hidden_characters(&site)
                    )))
                    .child(
                        Button::new(("connect-offer", index), t("Connect"))
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.connect_offer(kind, &site, window, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_projects(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut projects = self.projects.clone();
        if let Some(project) = &self.project
            && !projects.contains(project)
        {
            projects.push(project.clone());
        }
        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .flex_wrap()
                    .children(projects.into_iter().enumerate().map(|(index, project)| {
                        Button::new(
                            ("code-host-project", index),
                            reveal_hidden_characters(&project.to_string()).into_owned(),
                        )
                        .toggle_state(Some(&project) == self.project.as_ref())
                        .on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.set_project(project.clone(), cx)
                            }),
                        )
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(rems(14.))
                            .px_2()
                            .py_1()
                            .border_1()
                            .rounded_md()
                            .border_color(cx.theme().colors().border)
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                this.open_typed_project(window, cx)
                            }))
                            .child(self.project_editor.clone()),
                    ),
            )
            .children(self.project_error.clone().map(|error| {
                Label::new(reveal_hidden_characters(&error).into_owned()).color(Color::Error)
            }))
            .into_any_element()
    }

    fn render_filters(&self, kind: HostKind, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .gap_1()
            .flex_wrap()
            .children(ReviewState::ALL.into_iter().map(|state| {
                Button::new(state.label(), state.label())
                    .toggle_state(self.query.state == state)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_state(state, cx)))
            }))
            .child(muted("·"))
            .children(ReviewScope::ALL.into_iter().map(|scope| {
                Button::new(scope.label(), scope.label())
                    .toggle_state(self.query.scope == scope)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_scope(scope, cx)))
            }))
            .child(div().flex_1())
            .child(
                Button::new("refresh-reviews", t("Refresh"))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                Button::new(
                    "new-review",
                    tr!("New {review}", review = title_case(kind.review_name())),
                )
                .style(ButtonStyle::Filled)
                .disabled(self.host.is_none() || self.project.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.new_review(window, cx))),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        index: usize,
        kind: HostKind,
        review: &ReviewSummary,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = review.number;
        let mut facts = vec![reveal_hidden_characters(&review.author).into_owned()];
        if review.draft {
            facts.push(t("Draft").to_string());
        }
        if let (Some(source), Some(target)) = (&review.source_branch, &review.target_branch) {
            facts.push(format!(
                "{} → {}",
                reveal_hidden_characters(source),
                reveal_hidden_characters(target)
            ));
        }
        facts.push(updated_label(&review.updated_at, now));
        v_flex()
            .id(("code-host-review", index))
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|row| row.bg(cx.theme().colors().element_hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_review(number, window, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .child(muted(format!("{}{number}", kind.number_mark())))
                    .child(div().flex_1().min_w_0().child(
                        Label::new(reveal_hidden_characters(&review.title).into_owned()).truncate(),
                    )),
            )
            .child(muted(facts.join(" · ")))
            .into_any_element()
    }

    fn render_list(&self, kind: HostKind, cx: &mut Context<Self>) -> AnyElement {
        let now = OffsetDateTime::now_utc();
        v_flex()
            .w_full()
            .children(
                self.reviews
                    .iter()
                    .enumerate()
                    .map(|(index, review)| self.render_row(index, kind, review, now, cx))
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
                            Button::new("retry-reviews", t("Retry"))
                                .style(ButtonStyle::Outlined)
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                        ),
                    )
            }))
            .when(self.loading, |list| list.child(muted(t("Loading…"))))
            .when(self.project.is_none() && !self.loading, |list| {
                list.child(muted(t(
                    "No remote of this workspace is on this connection. Type a project above.",
                )))
            })
            .when(
                self.project.is_some()
                    && !self.loading
                    && self.error.is_none()
                    && self.reviews.is_empty(),
                |list| {
                    list.child(muted(tr!(
                        "No {review}s here.",
                        review = kind.review_name()
                    )))
                },
            )
            .when(self.next.is_some() && !self.loading, |list| {
                list.child(
                    h_flex().child(
                        Button::new("more-reviews", t("Load More"))
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                    ),
                )
            })
            .into_any_element()
    }
}

impl Render for ReviewsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(window, cx);
        let offers = self.render_offers(cx);
        let kind = self.connection(cx).map(|connection| connection.kind);
        let body = match (&self.form, kind) {
            (Some(form), _) => form.clone().into_any_element(),
            (None, Some(kind)) => v_flex()
                .w_full()
                .gap_2()
                .child(self.render_projects(cx))
                .child(self.render_filters(kind, cx))
                .children(
                    self.create_problem
                        .clone()
                        .map(|problem| Label::new(problem).color(Color::Warning)),
                )
                .child(self.render_list(kind, cx))
                .into_any_element(),
            (None, None) => div().into_any_element(),
        };
        v_flex()
            .id("code-host-reviews")
            .key_context("CodeHosts")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .bg(cx.theme().colors().editor_background)
            .child(header)
            .children(offers)
            .children(self.disconnect_error.clone().map(|error| {
                Label::new(reveal_hidden_characters(&error).into_owned()).color(Color::Error)
            }))
            .child(body)
    }
}
