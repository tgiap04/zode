//! How a review is drawn. Every word a host sent is shown with its hidden
//! characters made visible.

use code_hosts::{CheckState, ReviewDetail, ReviewState, Verdict};
use github_ui::{reveal_hidden_characters, updated_label};
use gpui::{AnyElement, Context, IntoElement, Render, Window};
use i18n::t;
use time::OffsetDateTime;
use ui::{ContextMenu, DropdownMenu, DropdownStyle, IconPosition, prelude::*};

use crate::review_view::ReviewView;
use crate::reviews_view_render::muted;

fn shown(text: &str) -> String {
    reveal_hidden_characters(text).into_owned()
}

fn error_label(text: impl AsRef<str>) -> Label {
    Label::new(shown(text.as_ref())).color(Color::Error)
}

impl ReviewView {
    fn render_state(&self, detail: &ReviewDetail) -> AnyElement {
        let mut facts = vec![detail.summary.state.label().to_string()];
        if detail.summary.draft {
            facts.push(t("Draft").to_string());
        }
        facts.push(shown(&detail.summary.author));
        if let (Some(source), Some(target)) =
            (&detail.summary.source_branch, &detail.summary.target_branch)
        {
            facts.push(format!("{} → {}", shown(source), shown(target)));
        }
        muted(facts.join(" · ")).into_any_element()
    }

    fn render_reviewers(&self, detail: &ReviewDetail) -> AnyElement {
        v_flex()
            .w_full()
            .child(Label::new(t("Reviewers")))
            .children(detail.reviewers.iter().map(|reviewer| {
                let verdict = match reviewer.verdict {
                    Verdict::Approved => t("Approved"),
                    Verdict::ChangesRequested => t("Changes requested"),
                    Verdict::Commented => t("Commented"),
                    Verdict::Waiting => t("Waiting"),
                };
                muted(format!("{} — {verdict}", shown(&reviewer.name)))
            }))
            .when(detail.reviewers.is_empty(), |list| {
                list.child(muted(t("No reviewers.")))
            })
            .children(detail.approvals.as_deref().map(|count| muted(shown(count))))
            .into_any_element()
    }

    fn render_checks(&self, cx: &mut Context<Self>) -> AnyElement {
        let checks = self.checks.as_deref().unwrap_or_default();
        v_flex()
            .w_full()
            .child(Label::new(t("Checks")))
            .children(checks.iter().enumerate().map(|(index, check)| {
                let (state, color) = match check.state {
                    CheckState::Passed => (t("Passed"), Color::Success),
                    CheckState::Failed => (t("Failed"), Color::Error),
                    CheckState::Running => (t("Running"), Color::Warning),
                    CheckState::Skipped => (t("Skipped"), Color::Muted),
                };
                h_flex()
                    .gap_2()
                    .child(Label::new(state).size(LabelSize::Small).color(color))
                    .child(muted(shown(&check.name)))
                    .children(check.url.clone().map(|url| {
                        Button::new(("check-link", index), t("Open")).on_click(
                            cx.listener(move |this, _, window, cx| this.open_url(&url, window, cx)),
                        )
                    }))
            }))
            .children(self.checks_error.clone().map(error_label))
            .when(
                self.checks.is_none() && self.checks_error.is_none(),
                |list| list.child(muted(t("Loading…"))),
            )
            .when(self.checks.as_ref().is_some_and(Vec::is_empty), |list| {
                list.child(muted(t("No checks or pipeline.")))
            })
            .into_any_element()
    }

    fn render_actions(
        &self,
        detail: &ReviewDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = detail.summary.state == ReviewState::Open;
        let busy = self.writing || self.loading;
        let url = detail.web_url.clone();
        let methods = detail.merge_methods.clone();
        let this = cx.entity().downgrade();
        let chosen = self.method;
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for method in methods {
                let this = this.clone();
                menu = menu.toggleable_entry(
                    method.label(),
                    chosen == Some(method),
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        this.update(cx, |this, cx| this.set_method(method, cx)).ok();
                    },
                );
            }
            menu
        });
        h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .when(open, |row| {
                let button = if detail.approved_by_me {
                    Button::new("unapprove-review", t("Take Back Approval"))
                        .on_click(cx.listener(|this, _, window, cx| this.unapprove(window, cx)))
                } else {
                    Button::new("approve-review", t("Approve"))
                        .on_click(cx.listener(|this, _, window, cx| this.approve(window, cx)))
                };
                row.child(button.style(ButtonStyle::Outlined).disabled(busy))
            })
            .when_some(self.method.filter(|_| open), |row, method| {
                row.child(
                    DropdownMenu::new("merge-method", method.label(), menu)
                        .style(DropdownStyle::Outlined),
                )
                .child(
                    Button::new("merge-review", t("Merge"))
                        .style(ButtonStyle::Filled)
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.merge(window, cx))),
                )
            })
            .when(open, |row| {
                row.child(
                    Button::new("close-review", t("Close"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.close_review(window, cx))),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("open-review-in-browser", t("Open in Browser")).on_click(
                    cx.listener(move |this, _, window, cx| this.open_url(&url, window, cx)),
                ),
            )
            .child(
                Button::new("reload-review", t("Reload")).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.write_error = None;
                        this.notice = None;
                        this.load(cx)
                    },
                )),
            )
            .into_any_element()
    }

    fn render_comments(&self, cx: &mut Context<Self>) -> AnyElement {
        let now = OffsetDateTime::now_utc();
        v_flex()
            .w_full()
            .gap_2()
            .child(Label::new(t("Comments")))
            .children(self.comments.iter().map(|shown_comment| {
                let comment = &shown_comment.comment;
                // A list the host did not read whole is marked by a row that
                // nobody wrote, at no time.
                if comment.author.is_empty() && comment.created_at.is_empty() {
                    return div()
                        .debug_selector(|| "review-comments-note".into())
                        .child(muted(shown(&comment.body)))
                        .into_any_element();
                }
                let mut facts = vec![
                    shown(&comment.author),
                    updated_label(&comment.created_at, now),
                ];
                if let Some(place) = &comment.place {
                    facts.push(shown(place));
                }
                v_flex()
                    .w_full()
                    .p_2()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().colors().border_variant)
                    .child(muted(facts.join(" · ")))
                    .child(shown_comment.body.clone())
                    .into_any_element()
            }))
            .children(self.comments_error.clone().map(error_label))
            .children(self.comments_next.clone().map(|next| {
                h_flex().child(
                    Button::new("more-comments", t("More Comments"))
                        .style(ButtonStyle::Outlined)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.read_comments(Some(next.clone()), cx)
                        })),
                )
            }))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().colors().border)
                    .child(self.composer.clone()),
            )
            .child(
                h_flex().child(
                    Button::new("send-review-comment", t("Comment"))
                        .style(ButtonStyle::Outlined)
                        .disabled(self.writing || self.loading)
                        .on_click(cx.listener(|this, _, window, cx| this.send_comment(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_review(
        &self,
        detail: &ReviewDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .w_full()
            .max_w(rems(64.))
            .gap_3()
            .child(
                Label::new(format!(
                    "{}{} {}",
                    self.kind.number_mark(),
                    self.number,
                    shown(&detail.summary.title)
                ))
                .size(LabelSize::Large),
            )
            .child(self.render_state(detail))
            .child(self.render_actions(detail, window, cx))
            .children(
                detail
                    .blocker
                    .as_deref()
                    .map(|blocker| Label::new(shown(blocker)).color(Color::Warning)),
            )
            .children(
                self.description
                    .clone()
                    .filter(|_| !detail.description.is_empty()),
            )
            .when(detail.description.is_empty(), |column| {
                column.child(muted(t("No description.")))
            })
            .child(self.render_reviewers(detail))
            .child(self.render_checks(cx))
            .child(self.render_files(cx))
            .child(self.render_comments(cx))
            .into_any_element()
    }
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let review = self
            .detail
            .clone()
            .map(|detail| self.render_review(&detail, window, cx));
        v_flex()
            .id("code-host-review-tab")
            .key_context("CodeHostReview")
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
            .children(self.notice.clone().map(muted))
            .children(self.error.clone().map(error_label))
            .children((review.is_none() && self.error.is_none()).then(|| muted(t("Loading…"))))
            .children(review)
    }
}
