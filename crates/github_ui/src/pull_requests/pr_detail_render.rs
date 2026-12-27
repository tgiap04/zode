use github::{Comment, GithubError, PullRequest};
use gpui::{Context, IntoElement, Render, Window, px};
use i18n::{mark, t, tr};
use time::OffsetDateTime;
use ui::{Callout, design_metrics::github as metrics, prelude::*};

use crate::avatar::render_avatar;
use crate::detail_ui::{
    CardHeader, footer_primary_button, footer_secondary_button, render_comment_card,
    render_composer_card, render_composer_footer, render_reaction_bar,
};
use crate::github_view_session::session_ended_message;
use crate::issues::{callout, editor_field, updated_label};
use crate::pull_requests::pr_detail_checkout::CheckoutState;
use crate::pull_requests::pr_detail_view::{
    PullRequestComment, PullRequestDetailView, PullRequestTab,
};
use crate::pull_requests::pr_labels::{StateAction, login_label, short_oid};
use crate::untrusted_text::reveal_hidden_characters;

fn error_callout(error: &GithubError) -> AnyElement {
    Callout::new()
        .severity(Severity::Warning)
        .description(format!("{error:#}"))
        .into_any_element()
}

fn small(text: impl Into<SharedString>, color: Color) -> Label {
    Label::new(text).size(LabelSize::Small).color(color)
}

/// The words a comment's header carries after the time.
fn comment_badges(comment: &Comment) -> Vec<&'static str> {
    if comment.author_is_bot {
        vec!["bot"]
    } else {
        Vec::new()
    }
}

impl PullRequestDetailView {
    pub(crate) fn comment_header(
        &self,
        author: Option<&str>,
        avatar_url: Option<&str>,
        written_at: &str,
        badges: Vec<&'static str>,
        now: OffsetDateTime,
        cx: &App,
    ) -> CardHeader {
        CardHeader {
            avatar: Some(render_avatar(
                author.unwrap_or("?"),
                None,
                avatar_url,
                px(20.),
                cx,
            )),
            login: login_label(author),
            time: updated_label(written_at, now),
            badges,
        }
    }

    /// A comment's card with the reactions of `subject_id` under its text.
    /// They are left out until they were read.
    pub(crate) fn render_reactable_card(
        &self,
        header: CardHeader,
        body: AnyElement,
        subject_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let may_react = !self.session_ended(cx);
        let bar = self.reactions.shown(subject_id).and_then(|reactions| {
            let this = cx.weak_entity();
            let subject = subject_id.to_string();
            render_reaction_bar(subject_id, &reactions, may_react, move |content, _, cx| {
                this.update(cx, |this, cx| this.toggle_reaction(&subject, content, cx))
                    .ok();
            })
        });
        let error = self.reactions.error(subject_id).map(str::to_string);
        let body = v_flex()
            .w_full()
            .gap_2()
            .child(body)
            .children(bar)
            .when_some(error, |column, error| {
                column.child(callout(Severity::Error, error))
            });
        render_comment_card(header, body, cx)
    }

    pub(crate) fn render_checkout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.checkout.clone();
        let element = match state {
            CheckoutState::Idle => return None,
            CheckoutState::ForkWarning => small(
                t("Waiting for the fork warning to be answered…"),
                Color::Muted,
            )
            .into_any_element(),
            CheckoutState::Naming { error } => {
                let editor = self.branch_editor(window, cx);
                let worktree = self.checkout_worktree_path(cx);
                v_flex()
                    .gap_1()
                    .when_some(worktree, |column, worktree| {
                        column.child(small(
                            tr!("Switches the branch of {worktree}", worktree),
                            Color::Muted,
                        ))
                    })
                    .child(editor_field(t("Local branch name"), &editor, cx))
                    .when_some(error, |column, error| {
                        column.child(callout(Severity::Error, error))
                    })
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("github-pr-checkout-confirm", t("Check out"))
                                    .style(ButtonStyle::Filled)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_checkout(false, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("github-pr-checkout-cancel", t("Cancel")).on_click(
                                    cx.listener(|this, _, _window, cx| this.cancel_checkout(cx)),
                                ),
                            ),
                    )
                    .into_any_element()
            }
            CheckoutState::BranchExists { branch } => v_flex()
                .gap_1()
                .child(Label::new(tr!(
                    "A local branch {branch} already exists.",
                    branch = reveal_hidden_characters(&branch)
                )))
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("github-pr-checkout-reuse", t("Switch to it")).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.confirm_checkout(true, window, cx)
                                }),
                            ),
                        )
                        .child(
                            Button::new("github-pr-checkout-rename", t("Use another name"))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.rename_checkout_branch(cx)
                                })),
                        ),
                )
                .into_any_element(),
            CheckoutState::Running => small(t("Checking out…"), Color::Muted).into_any_element(),
            CheckoutState::Finished(text) => callout(Severity::Success, text),
            CheckoutState::PullRequestChanged(fetched) => v_flex()
                .gap_1()
                .child(callout(
                    Severity::Warning,
                    tr!(
                        "The pull request changed since it was shown: its head is now {fetched}. \
                         Nothing was checked out. Reload it, look again, then check out.",
                        fetched = short_oid(&fetched)
                    ),
                ))
                .child(h_flex().child(
                    Button::new("github-pr-checkout-reload", t("Reload")).on_click(cx.listener(
                        |this, _, _window, cx| {
                            this.checkout = CheckoutState::Idle;
                            this.reload(cx);
                        },
                    )),
                ))
                .into_any_element(),
            CheckoutState::Failed(text) => callout(Severity::Error, text),
        };
        Some(element)
    }

    /// The text of the pull request itself, in a card headed by who wrote it
    /// and when.
    fn render_description(
        &self,
        pull_request: &PullRequest,
        created_at: Option<&str>,
        avatar_url: Option<&str>,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.comment_header(
            pull_request.author.as_deref(),
            avatar_url,
            created_at.unwrap_or(&pull_request.updated_at),
            Vec::new(),
            now,
            cx,
        );
        let body = match &self.body {
            Some(body) => div()
                .debug_selector(|| "github-pr-description-text".into())
                .child(body.clone())
                .into_any_element(),
            None => small(t("No description provided."), Color::Muted).into_any_element(),
        };
        div()
            .debug_selector(|| "github-pr-description".into())
            .child(self.render_reactable_card(header, body, &pull_request.id, cx))
            .into_any_element()
    }

    fn render_comment(
        &self,
        comment: &PullRequestComment,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.comment_header(
            comment.comment.author.as_deref(),
            comment.comment.author_avatar_url.as_deref(),
            &comment.comment.created_at,
            comment_badges(&comment.comment),
            now,
            cx,
        );
        self.render_reactable_card(
            header,
            comment.body.clone().into_any_element(),
            &comment.comment.node_id,
            cx,
        )
    }

    fn render_comment_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let composer = self.comment_composer(window, cx);
        let focused = composer
            .as_ref()
            .is_some_and(|composer| composer.read(cx).is_editing_focused(window, cx));
        let busy = self.is_changing() || self.session_ended(cx);
        let secondary = self
            .details
            .as_ref()
            .and_then(|details| StateAction::of(&details.pull_request))
            .map(|action| {
                footer_secondary_button(
                    "github-pr-state-action",
                    action.label(),
                    busy,
                    cx.listener(move |this, _, _window, cx| match action {
                        StateAction::Close => this.close_pull_request(cx),
                        StateAction::Reopen => this.reopen_pull_request(cx),
                    }),
                )
            });
        let primary = footer_primary_button(
            "github-pr-send-comment",
            if self.sending_comment {
                t("Sending…")
            } else {
                t("Comment")
            },
            self.sending_comment || self.session_ended(cx),
            cx.listener(|this, _, window, cx| this.send_comment(window, cx)),
        );
        let card = composer.map(|composer| {
            render_composer_card(
                composer,
                render_composer_footer(t("Markdown supported"), secondary, primary, cx),
                focused,
                cx,
            )
        });
        v_flex()
            .key_context("GithubPullRequestComment")
            // Same keys as the issue tab: ⌘↩ arrives as SecondaryConfirm on
            // macOS, Ctrl-↩ is caught as the editor's newline elsewhere.
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.send_comment(window, cx)
            }))
            .capture_action(
                cx.listener(|this, _: &editor::actions::Newline, window, cx| {
                    if window.modifiers().secondary() {
                        this.send_comment(window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .gap_1()
            .children(card)
            .when_some(self.comment_error.clone(), |column, error| {
                column.child(callout(Severity::Error, error))
            })
            .when_some(self.state_error.clone(), |column, error| {
                column.child(callout(Severity::Error, error))
            })
            .into_any_element()
    }

    fn render_conversation(
        &mut self,
        details: &github::PullRequestDetails,
        window: &mut Window,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let description = self.render_description(
            &details.pull_request,
            details.created_at.as_deref(),
            details.author_avatar_url.as_deref(),
            now,
            cx,
        );
        let comments = self
            .comments
            .iter()
            .map(|comment| self.render_comment(comment, now, cx))
            .collect::<Vec<_>>();
        let review_threads = self.render_review_threads(now, window, cx);
        let comment_box = self.render_comment_box(window, cx);
        v_flex()
            .w_full()
            .gap(px(14.))
            .child(description)
            .children(comments)
            .when_some(self.comments_error.as_ref(), |column, error| {
                column.child(error_callout(error))
            })
            .when_some(self.reactions.read_error(), |column, error| {
                column.child(callout(
                    Severity::Warning,
                    tr!("Could not read the comments' reactions: {error}", error),
                ))
            })
            .when(self.has_more_comments(), |column| {
                column.child(
                    Button::new(
                        "github-pr-more-comments",
                        if self.loading_comments {
                            t("Loading…")
                        } else {
                            t("Load more comments")
                        },
                    )
                    .disabled(self.loading_comments)
                    .on_click(cx.listener(|this, _, _window, cx| this.load_more_comments(cx))),
                )
            })
            .children(review_threads)
            .child(comment_box)
            .into_any_element()
    }
}

impl Render for PullRequestDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = OffsetDateTime::now_utc();
        let details = self.details.clone();
        let mut notices = Vec::new();
        if self.session_ended(cx) {
            notices.push(callout(
                Severity::Warning,
                session_ended_message(mark("pull request")),
            ));
        }
        notices.extend(self.render_checkout(window, cx));
        if let Some(error) = &self.error {
            notices.push(error_callout(error));
        }
        if details.is_none() && self.error.is_none() {
            notices.push(
                Label::new(t("Loading the pull request…"))
                    .color(Color::Muted)
                    .into_any_element(),
            );
        }
        notices.extend(self.render_auto_merge(cx));
        if let Some(error) = &self.lifecycle_error {
            notices.push(callout(Severity::Error, error.clone()));
        }
        let header = self.render_header_zone(notices, cx);
        let (main, sidebar) = match &details {
            None => (None, None),
            Some(details) => {
                let main = match self.tab {
                    PullRequestTab::Conversation => {
                        self.render_conversation(details, window, now, cx)
                    }
                    PullRequestTab::Commits => self.render_commits_page(details, now, cx),
                    PullRequestTab::Checks => self.render_checks_page(details, cx),
                    PullRequestTab::Files => self.render_files_page(details, window, cx),
                };
                (Some(main), Some(self.render_sidebar(details, cx)))
            }
        };
        let stacked = self.sidebar_stacked();
        v_flex()
            .id("github-pull-request-detail")
            .key_context("GithubPullRequestDetail")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(header)
            .child(
                div()
                    .id("github-pull-request-page")
                    .relative()
                    .flex()
                    .map(|page| {
                        if stacked {
                            page.flex_col()
                        } else {
                            page.flex_row()
                        }
                    })
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .items_start()
                    .gap(px(metrics::PR_COLUMN_GAP))
                    .px(px(metrics::PR_HEADER_PADDING_X))
                    .py(px(18.))
                    .child(self.page_width.probe())
                    .child(
                        div()
                            .debug_selector(|| "github-pr-main".into())
                            .map(|main| {
                                if stacked {
                                    main.w_full()
                                } else {
                                    main.flex_1()
                                }
                            })
                            .min_w_0()
                            .children(main),
                    )
                    .children(sidebar.map(|sidebar| {
                        div()
                            .flex_none()
                            .when(stacked, |column| column.w_full())
                            .child(sidebar)
                    })),
            )
    }
}
