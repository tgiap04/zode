use github::ReviewThread;
use gpui::{Context, IntoElement, Window, px};
use i18n::{t, tr, tr_plural};
use time::OffsetDateTime;
use ui::{design_metrics::github as metrics, prelude::*};

use super::PullRequestDetailView;
use super::review_threads::{ReplyBox, ShownThread, ThreadControls};
use crate::detail_ui::{
    Tone, card_frame, footer_primary_button, footer_secondary_button, render_composer_card,
    render_composer_footer, render_soft_pill,
};
use crate::issues::callout;
use crate::untrusted_text::reveal_hidden_characters;

fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// `src/lib.rs:12`, or the file alone when the thread is on no line of it.
pub(super) fn thread_place(thread: &ReviewThread) -> String {
    let path = reveal_hidden_characters(&thread.path);
    match thread.line {
        Some(line) => format!("{path}:{line}"),
        None => path.into_owned(),
    }
}

fn comment_count(count: u64) -> String {
    tr_plural!(count, "{count} comment", "{count} comments")
}

fn button_id(what: &str, thread: &ReviewThread) -> SharedString {
    format!("github-review-{what}-{}", thread.id).into()
}

impl PullRequestDetailView {
    /// The review threads under the conversation's comments; nothing when
    /// the pull request has none.
    pub(crate) fn render_review_threads(
        &self,
        now: OffsetDateTime,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let threads = &self.review_threads;
        if threads.shown.is_empty() && threads.error.is_none() && !threads.loading {
            return None;
        }
        let unresolved = threads.unresolved();
        let cards = threads
            .shown
            .iter()
            .map(|shown| self.render_review_thread(shown, now, window, cx))
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .debug_selector(|| "github-pr-review-threads".into())
                .w_full()
                .gap(px(14.))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(t("Review threads")).size(LabelSize::Small))
                        .map(|title| {
                            if threads.shown.is_empty() && threads.loading {
                                title.child(muted(t("Loading…")))
                            } else {
                                title.child(muted(tr!("{unresolved} unresolved", unresolved)))
                            }
                        }),
                )
                .children(cards)
                .when_some(threads.error.as_ref(), |column, error| {
                    column.child(callout(
                        Severity::Warning,
                        tr!("Could not read the review threads: {error}", error),
                    ))
                })
                .when(threads.next_cursor.is_some(), |column| {
                    column.child(
                        Button::new(
                            "github-pr-more-review-threads",
                            if threads.loading {
                                t("Loading…")
                            } else {
                                t("Load more review threads")
                            },
                        )
                        .disabled(threads.loading)
                        .on_click(
                            cx.listener(|this, _, _window, cx| this.load_more_review_threads(cx)),
                        ),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_review_thread(
        &self,
        shown: &ShownThread,
        now: OffsetDateTime,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thread = &shown.thread;
        let folded = self.review_threads.is_folded(thread);
        let header = self.render_thread_header(thread, folded, cx);
        let body = (!folded).then(|| self.render_thread_body(shown, now, window, cx));
        let selector = format!("github-review-thread-{}", thread.id);
        card_frame(cx)
            .debug_selector(move || selector)
            .child(header)
            .children(body)
            .into_any_element()
    }

    fn render_thread_header(
        &self,
        thread: &ReviewThread,
        folded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let border = colors.border;
        let thread_id = thread.id.clone();
        h_flex()
            .id(button_id("fold", thread))
            .w_full()
            .gap_2()
            .px(px(metrics::CARD_HEADER_PADDING_X))
            .py(px(metrics::CARD_HEADER_PADDING_Y))
            .bg(colors.surface_background)
            .when(!folded, |strip| strip.border_b_1().border_color(border))
            .when(thread.is_resolved, |strip| {
                strip
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.toggle_review_thread(&thread_id, cx)
                    }))
                    .child(
                        Icon::new(if folded {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
            })
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(thread_place(thread))
                        .size(LabelSize::Small)
                        .buffer_font(cx)
                        .single_line()
                        .truncate(),
                ),
            )
            .when(thread.is_outdated, |strip| {
                strip.child(render_soft_pill(t("Outdated"), Tone::Muted, cx))
            })
            .when(thread.is_resolved, |strip| {
                strip.child(render_soft_pill(t("Resolved"), Tone::Success, cx))
            })
            .child(muted(comment_count(thread.comments_total)))
            .into_any_element()
    }

    fn render_thread_body(
        &self,
        shown: &ShownThread,
        now: OffsetDateTime,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thread = &shown.thread;
        let comments = thread
            .comments
            .iter()
            .zip(&shown.bodies)
            .map(|(comment, body)| {
                let mut badges = Vec::new();
                if comment.author_is_bot {
                    badges.push("bot");
                }
                if comment.is_pending {
                    badges.push("pending");
                }
                let header = self.comment_header(
                    comment.author.as_deref(),
                    comment.author_avatar_url.as_deref(),
                    &comment.created_at,
                    badges,
                    now,
                    cx,
                );
                self.render_reactable_card(header, body.clone().into_any_element(), &comment.id, cx)
            })
            .collect::<Vec<_>>();
        let left_out = thread
            .comments_total
            .saturating_sub(thread.comments.len() as u64);
        let controls = self.review_threads.controls.get(&thread.id);
        let error = controls.and_then(|controls| controls.error.clone());
        v_flex()
            .w_full()
            .gap_3()
            .p(px(12.))
            .children(comments)
            .when(left_out > 0, |column| {
                column.child(muted(tr!("and {left_out} more on GitHub", left_out)))
            })
            .child(self.render_thread_actions(thread, controls, window, cx))
            .when_some(error, |column, error| {
                column.child(callout(Severity::Error, error))
            })
            .into_any_element()
    }

    /// The reply box when it is open, else the buttons that open it and that
    /// resolve the thread.
    fn render_thread_actions(
        &self,
        thread: &ReviewThread,
        controls: Option<&ThreadControls>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let resolve = self.render_resolve_button(thread, controls, cx);
        let reply = controls
            .and_then(|controls| controls.reply.as_ref())
            .filter(|reply| reply.open && thread.viewer_can_reply);
        if let Some(reply) = reply {
            let sending = controls.is_some_and(|controls| controls.sending.is_some());
            return self.render_reply_box(thread, reply, sending, resolve, window, cx);
        }
        let thread_id = thread.id.clone();
        h_flex()
            .gap_2()
            .when(thread.viewer_can_reply, |row| {
                row.child(footer_secondary_button(
                    button_id("reply", thread),
                    t("Reply"),
                    self.session_ended(cx),
                    cx.listener(move |this, _, window, cx| {
                        this.start_reply(&thread_id, window, cx)
                    }),
                ))
            })
            .children(resolve)
            .into_any_element()
    }

    fn render_resolve_button(
        &self,
        thread: &ReviewThread,
        controls: Option<&ThreadControls>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let resolve = !thread.is_resolved;
        let allowed = if resolve {
            thread.viewer_can_resolve
        } else {
            thread.viewer_can_unresolve
        };
        let busy = controls.is_some_and(|controls| controls.resolving.is_some());
        let label = match (resolve, busy) {
            (true, false) => t("Resolve"),
            (true, true) => t("Resolving…"),
            (false, false) => t("Unresolve"),
            (false, true) => t("Unresolving…"),
        };
        let thread_id = thread.id.clone();
        allowed.then(|| {
            footer_secondary_button(
                button_id("resolve", thread),
                label,
                busy || self.session_ended(cx),
                cx.listener(move |this, _, _window, cx| {
                    this.set_review_thread_resolved(&thread_id, resolve, cx)
                }),
            )
        })
    }

    fn render_reply_box(
        &self,
        thread: &ReviewThread,
        reply: &ReplyBox,
        sending: bool,
        resolve: Option<AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused = reply.composer.read(cx).is_editing_focused(window, cx);
        let cancel = footer_secondary_button(button_id("cancel", thread), t("Cancel"), false, {
            let thread_id = thread.id.clone();
            cx.listener(move |this, _, _window, cx| this.close_reply(&thread_id, cx))
        });
        let send = footer_primary_button(
            button_id("send", thread),
            if sending { t("Sending…") } else { t("Reply") },
            sending || self.session_ended(cx),
            {
                let thread_id = thread.id.clone();
                cx.listener(move |this, _, window, cx| this.send_reply(&thread_id, window, cx))
            },
        );
        let secondary = h_flex()
            .gap_2()
            .child(cancel)
            .children(resolve)
            .into_any_element();
        let card = render_composer_card(
            reply.composer.clone(),
            render_composer_footer(t("Markdown supported"), Some(secondary), send, cx),
            focused,
            cx,
        );
        div()
            .w_full()
            .key_context("GithubPullRequestComment")
            // Same keys as the comment box.
            .on_action({
                let thread_id = thread.id.clone();
                cx.listener(move |this, _: &menu::SecondaryConfirm, window, cx| {
                    this.send_reply(&thread_id, window, cx)
                })
            })
            .capture_action({
                let thread_id = thread.id.clone();
                cx.listener(move |this, _: &editor::actions::Newline, window, cx| {
                    if window.modifiers().secondary() {
                        this.send_reply(&thread_id, window, cx);
                        cx.stop_propagation();
                    }
                })
            })
            .child(card)
            .into_any_element()
    }
}
