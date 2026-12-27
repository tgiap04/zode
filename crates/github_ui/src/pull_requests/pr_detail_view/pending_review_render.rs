//! The review being written, as the Files page draws it: the comments waiting,
//! the line's comment box, and the form that submits them.

use editor::actions::Newline;
use github::{DiffSide, ReviewEvent};
use gpui::{Context, IntoElement, Window, px};
use i18n::{t, tr, tr_plural, translate};
use ui::prelude::*;

use super::PullRequestDetailView;
use super::file_diffs::{DiffContent, DiffRow};
use super::pending_review::{LineComposer, OWN_PULL_REQUEST, PendingComment, line_of};
use crate::detail_ui::{
    card_frame, footer_primary_button, footer_secondary_button, render_composer_card,
    render_composer_footer,
};
use crate::issues::callout;
use crate::pull_requests::pr_detail_tabs_render::muted;
use crate::pull_requests::pr_labels::short_oid;

fn comment_count(count: usize) -> String {
    tr_plural!(count, "{count} pending comment", "{count} pending comments")
}

impl PullRequestDetailView {
    /// Whether the open comment box is drawn under its line in a diff. When it
    /// is not, the review panel holds it, so what was typed stays in sight.
    fn composer_is_inline(&self, open: &LineComposer) -> bool {
        let anchor = &open.anchor;
        let shown = self
            .details
            .as_ref()
            .is_some_and(|details| details.files.iter().any(|file| file.path == anchor.path));
        shown
            && self.file_diffs.open.contains(&anchor.path)
            && self.file_diffs.head.as_ref() == Some(&anchor.commit)
            && matches!(
                self.file_diffs.loaded.get(&anchor.path).map(|diff| &diff.content),
                Some(DiffContent::Rows(rows)) if rows
                    .iter()
                    .any(|row| line_of(row, anchor.side) == Some(anchor.last_line()))
            )
    }

    /// The pending comments and the open box that belong under `row`.
    /// The row of `rows`, the diff of `path`, under which the comment box is.
    pub(super) fn row_with_composer(&self, path: &str, rows: &[DiffRow]) -> Option<usize> {
        let open = self.review.line_composer.as_ref()?;
        let anchor = &open.anchor;
        if anchor.path != path || !self.composer_is_inline(open) {
            return None;
        }
        rows.iter()
            .position(|row| line_of(row, anchor.side) == Some(anchor.last_line()))
    }

    pub(super) fn render_below_row(
        &self,
        path: &str,
        row: &DiffRow,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ends_here = |commit: &str, side: DiffSide, line: u64| {
            self.file_diffs.head.as_deref() == Some(commit) && line_of(row, side) == Some(line)
        };
        let mut below = self
            .review
            .comments
            .iter()
            .filter(|comment| {
                let anchor = &comment.anchor;
                anchor.path == path && ends_here(&anchor.commit, anchor.side, anchor.last_line())
            })
            .filter(|comment| {
                // The one being changed is in the box.
                self.review
                    .line_composer
                    .as_ref()
                    .is_none_or(|open| open.editing != Some(comment.id))
            })
            .map(|comment| {
                div()
                    .w_full()
                    .px(px(14.))
                    .py(px(6.))
                    .child(self.render_pending_comment("inline", comment, cx))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        if let Some(open) = &self.review.line_composer
            && open.anchor.path == path
            && ends_here(
                &open.anchor.commit,
                open.anchor.side,
                open.anchor.last_line(),
            )
            && self.composer_is_inline(open)
        {
            below.push(
                div()
                    .w_full()
                    .p(px(8.))
                    .child(self.render_line_composer(open, window, cx))
                    .into_any_element(),
            );
        }
        below
    }

    fn render_pending_comment(
        &self,
        place: &'static str,
        comment: &PendingComment,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = comment.id;
        let sending = self.review.sending.is_some();
        card_frame(cx)
            .id((place, id as usize))
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_2()
                            .child(muted(tr!(
                                "Pending · {place}",
                                place = comment.anchor.place()
                            )))
                            .child(
                                Button::new("edit", t("Edit"))
                                    .label_size(LabelSize::XSmall)
                                    .disabled(sending)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_pending_comment(id, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("remove", t("Remove"))
                                    .label_size(LabelSize::XSmall)
                                    .disabled(sending)
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.remove_pending_comment(id, cx)
                                    })),
                            ),
                    )
                    .child(Label::new(comment.body.clone()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    fn render_line_composer(
        &self,
        open: &LineComposer,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused = open.composer.read(cx).is_editing_focused(window, cx);
        let sending = self.review.sending.is_some();
        let cancel = footer_secondary_button(
            "github-review-line-cancel",
            t("Cancel"),
            false,
            cx.listener(|this, _, _window, cx| this.cancel_line_comment(cx)),
        );
        let add = footer_primary_button(
            "github-review-line-add",
            if open.editing.is_some() {
                t("Save Comment")
            } else {
                t("Add to Review")
            },
            sending,
            cx.listener(|this, _, _window, cx| this.add_line_comment(cx)),
        );
        let card = render_composer_card(
            open.composer.clone(),
            render_composer_footer(t("Markdown supported"), Some(cancel), add, cx),
            focused,
            cx,
        );
        v_flex()
            .w_full()
            .gap_1()
            .font_ui(cx)
            // The same keys as the other comment boxes.
            .key_context("GithubPullRequestComment")
            .on_action(
                cx.listener(|this, _: &menu::SecondaryConfirm, _window, cx| {
                    this.add_line_comment(cx)
                }),
            )
            .capture_action(cx.listener(|this, _: &Newline, window, cx| {
                if window.modifiers().secondary() {
                    this.add_line_comment(cx);
                    cx.stop_propagation();
                }
            }))
            .child(muted(tr!(
                "Comment on {place}",
                place = open.anchor.place()
            )))
            .child(card)
            .into_any_element()
    }

    /// The top of the Files page.
    pub(super) fn render_review_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let review = &self.review;
        let count = review.comments.len();
        let stale = review
            .comments_commit()
            .zip(self.shown_head())
            .filter(|(written_on, head)| written_on != head)
            .map(|(written_on, head)| {
                tr!("The pull request is now at {head}. Your pending comments were written on {written_on}, and \
                     the review will be sent for that commit.", head = short_oid(&head), written_on = short_oid(written_on))
            });
        let show_comments = review.form_open;
        let comments = review
            .comments
            .iter()
            .filter(|_| show_comments || stale.is_some())
            .map(|comment| self.render_pending_comment("panel", comment, cx))
            .collect::<Vec<_>>();
        let elsewhere = review
            .line_composer
            .as_ref()
            .filter(|open| !self.composer_is_inline(open))
            .map(|open| self.render_line_composer(open, window, cx));
        let toggle = if review.form_open {
            Button::new("github-review-close", t("Close"))
                .on_click(cx.listener(|this, _, _window, cx| this.close_review_form(cx)))
        } else {
            Button::new("github-review-open", t("Review Changes"))
                .style(ButtonStyle::Filled)
                .on_click(cx.listener(|this, _, window, cx| this.open_review_form(window, cx)))
        };
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(muted(if count == 0 {
                        t("Click a line number to comment, Shift-click another for a range.")
                            .to_string()
                    } else {
                        comment_count(count)
                    }))
                    .child(
                        div()
                            .debug_selector(|| "github-review-toggle".into())
                            .child(toggle),
                    ),
            )
            .when_some(stale, |column, stale| {
                column.child(callout(Severity::Warning, stale))
            })
            .children(comments)
            .children(elsewhere)
            .when(review.form_open, |column| {
                column.child(self.render_review_form(window, cx))
            })
            .when_some(review.error.clone(), |column, error| {
                column.child(callout(Severity::Error, error))
            })
            .when(review.unclear.is_some(), |column| {
                column.child(self.render_unclear_actions(cx))
            })
            .children(self.render_moved_head(cx))
            .when(review.sent, |column| {
                column.child(callout(Severity::Success, t("Review sent.").to_string()))
            })
            .into_any_element()
    }

    fn render_review_form(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(summary) = &self.review.summary else {
            return div().into_any_element();
        };
        let focused = summary.composer.read(cx).is_editing_focused(window, cx);
        let own = self.is_own_pull_request();
        let sending = self.review.sending.is_some();
        let blocked = sending || self.review.unclear.is_some() || self.session_ended(cx);
        let verdict = |id: &'static str, label: &'static str, event: ReviewEvent, off: bool| {
            div().debug_selector(move || id.into()).child(
                Button::new(id, label)
                    .style(ButtonStyle::Filled)
                    .disabled(blocked || off)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.submit_review(event, window, cx)
                    })),
            )
        };
        let buttons = h_flex()
            .flex_wrap()
            .gap_2()
            .child(verdict(
                "github-review-comment",
                t("Comment"),
                ReviewEvent::Comment,
                false,
            ))
            .child(verdict(
                "github-review-approve",
                t("Approve"),
                ReviewEvent::Approve,
                own,
            ))
            .child(verdict(
                "github-review-request-changes",
                t("Request Changes"),
                ReviewEvent::RequestChanges,
                own,
            ))
            .when(sending, |buttons| buttons.child(muted(t("Sending…"))));
        v_flex()
            .w_full()
            .gap_2()
            .children(self.review_commit().map(|commit| {
                muted(tr!(
                    "Review of commit {commit}",
                    commit = short_oid(&commit)
                ))
            }))
            .child(
                card_frame(cx).child(
                    div()
                        .w_full()
                        .when(focused, |editor| {
                            editor
                                .border_1()
                                .border_color(cx.theme().colors().border_focused)
                        })
                        .child(summary.composer.clone()),
                ),
            )
            .when(own, |column| {
                column.child(
                    div()
                        .debug_selector(|| "github-review-own".into())
                        .child(muted(translate(OWN_PULL_REQUEST))),
                )
            })
            .child(buttons)
            .into_any_element()
    }

    fn render_unclear_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .debug_selector(|| "github-review-unclear".into())
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("github-review-look", t("Open on GitHub"))
                    .on_click(cx.listener(|this, _, _window, cx| this.open_on_github(cx))),
            )
            .child(
                Button::new("github-review-was-sent", t("It Was Sent: Clear My Draft")).on_click(
                    cx.listener(|this, _, window, cx| this.discard_sent_review(window, cx)),
                ),
            )
            .child(
                Button::new(
                    "github-review-not-sent",
                    t("It Was Not Sent: Let Me Send Again"),
                )
                .on_click(cx.listener(|this, _, _window, cx| this.allow_sending_again(cx))),
            )
            .into_any_element()
    }

    fn render_moved_head(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let moved = self.review.moved.as_ref()?;
        if self.review_commit().as_ref() != Some(&moved.commit) {
            return None;
        }
        let commit = short_oid(&moved.commit);
        Some(
            v_flex()
                .debug_selector(|| "github-review-moved".into())
                .gap_1()
                .child(callout(
                    Severity::Warning,
                    tr!(
                        "Nothing was sent. The pull request moved on: its head is now {head}, and \
                         your review is of {commit}.",
                        head = short_oid(&moved.head),
                        commit
                    ),
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new(
                                "github-review-send-anyway",
                                tr!("Send for {commit} Anyway", commit),
                            )
                            .disabled(self.review.sending.is_some())
                            .on_click(cx.listener(
                                |this, _, window, cx| this.send_review_anyway(window, cx),
                            )),
                        )
                        .child(
                            Button::new("github-review-moved-reload", t("Reload"))
                                .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}
