use github::{Comment, GithubError, Issue, IssueState, StateReason};
use gpui::{Context, IntoElement, Render, Window, px};
use i18n::{t, tr, tr_plural};
use time::OffsetDateTime;
use ui::{Callout, Tooltip, design_metrics::github as metrics, prelude::*};

use crate::avatar::render_avatar;
use crate::detail_ui::{
    CardHeader, Tone, header_button, render_beside, render_body_card, render_comment_card,
    render_login, render_state_pill, render_title,
};
use crate::github_view_session::session_ended_message;
use crate::issues::issue_detail_view::{IssueComment, IssueDetailView};
use crate::issues::issue_detail_write_render::callout;
use crate::issues::issue_editor_render::render_target;
use crate::issues::issue_list_render::updated_label;
use crate::issues::issue_row_render::{render_assignee_faces, render_plain_label_chip, state_icon};
use crate::issues::issue_type_picker::render_type_chip;
use crate::issues::issue_worktree::create_worktree;
use crate::untrusted_text::reveal_hidden_characters;

fn error_callout(error: &GithubError) -> AnyElement {
    Callout::new()
        .severity(Severity::Warning)
        .description(format!("{error:#}"))
        .into_any_element()
}

fn login(login: Option<&str>) -> String {
    login.map_or(t("a deleted account").to_string(), |login| {
        format!("@{}", reveal_hidden_characters(login))
    })
}

/// Open is green; closed as completed is purple; closed otherwise is muted.
pub(crate) fn issue_tone(issue: &Issue) -> Tone {
    match (issue.state, issue.state_reason) {
        (IssueState::Open, _) => Tone::Success,
        (IssueState::Closed, Some(StateReason::NotPlanned | StateReason::Duplicate)) => Tone::Muted,
        (IssueState::Closed, _) => Tone::Merged,
    }
}

/// The words a comment's header carries after the time: `Author` for the one
/// who opened the issue, `bot` for an automated account.
pub(crate) fn comment_badges(issue: &Issue, comment: &Comment) -> Vec<&'static str> {
    let mut badges = Vec::new();
    if comment.author.is_some() && comment.author == issue.author {
        badges.push(t("Author"));
    }
    if comment.author_is_bot {
        badges.push("bot");
    }
    badges
}

/// The words after the author's login in an issue header: `opened 2 days ago
/// · 1 comment`.
pub(crate) fn opened_summary(created_at: &str, comment_count: u64, now: OffsetDateTime) -> String {
    tr_plural!(
        comment_count,
        "opened {time} · {count} comment",
        "opened {time} · {count} comments",
        time = updated_label(created_at, now)
    )
}

impl IssueDetailView {
    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_open = self
            .issue
            .as_ref()
            .is_some_and(|issue| issue.state == IssueState::Open);
        h_flex()
            .gap_1()
            .when(is_open, |row| {
                row.child(
                    Button::new("github-issue-worktree", t("New worktree"))
                        .label_size(LabelSize::Small)
                        .start_icon(Icon::new(IconName::GitWorktree).size(IconSize::Small))
                        .tooltip(Tooltip::text(
                            t("Work on this issue in a worktree of its own, with an agent if you like"),
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(issue) = &this.issue {
                                create_worktree(&this.key, issue, window, cx);
                            }
                        })),
                )
            })
            .child(
                Button::new("github-issue-copy-link", t("Copy link"))
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _window, cx| this.copy_link(cx))),
            )
            .child(
                IconButton::new("github-issue-reload", IconName::RotateCw)
                    .tooltip(Tooltip::text(t("Reload")))
                    .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
            )
    }

    fn render_summary(
        &self,
        issue: &Issue,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (icon, _, meaning) = state_icon(issue);
        let open_on_github =
            cx.listener(|this, _: &gpui::ClickEvent, _window, cx| this.open_on_github(cx));
        v_flex()
            .w_full()
            .gap(px(10.))
            .child(render_title(&issue.title, issue.number, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .flex_wrap()
                    .child(render_state_pill(meaning, icon, issue_tone(issue), cx))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(render_avatar(
                                issue.author.as_deref().unwrap_or("?"),
                                None,
                                issue.author_avatar_url.as_deref(),
                                px(18.),
                                cx,
                            ))
                            .child(render_login(issue.author.as_deref().unwrap_or("ghost"), cx))
                            .child(
                                Label::new(opened_summary(
                                    &issue.created_at,
                                    issue.comment_count,
                                    now,
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                    )
                    .when_some(issue.issue_type.as_deref(), |row, name| {
                        row.child(render_type_chip(name, &self.issue_types))
                    })
                    .children(render_assignee_faces(
                        "github-issue-detail-assignees",
                        issue,
                        cx,
                    ))
                    .child(div().flex_1())
                    .child(
                        h_flex().gap(px(6.)).flex_wrap().children(
                            issue
                                .labels
                                .iter()
                                .map(|label| render_plain_label_chip(label, cx)),
                        ),
                    )
                    .child(header_button(
                        "github-issue-open",
                        "GitHub",
                        px(metrics::ACTION_BUTTON_HEIGHT),
                        open_on_github,
                    )),
            )
            .when_some(issue.milestone.as_ref(), |column, milestone| {
                column.child(
                    Label::new(tr!(
                        "Milestone: {title}",
                        title = reveal_hidden_characters(&milestone.title)
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
            })
    }

    fn render_comment(
        &self,
        comment: &IssueComment,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let author = comment.comment.author.as_deref();
        let badges = self
            .issue
            .as_ref()
            .map(|issue| comment_badges(issue, &comment.comment))
            .unwrap_or_default();
        let header = CardHeader {
            avatar: None,
            login: login(author),
            time: updated_label(&comment.comment.created_at, now),
            badges,
        };
        render_beside(
            render_avatar(
                author.unwrap_or("?"),
                None,
                comment.comment.author_avatar_url.as_deref(),
                px(metrics::COMMENT_AVATAR),
                cx,
            ),
            render_comment_card(header, comment.body.clone(), cx),
        )
    }
}

impl IssueDetailView {
    /// Who writes where, so a tab opened from a link into another
    /// repository is never mistaken for one of the picked repository.
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let error = self.visibility_error.as_ref().map(ToString::to_string);
        let failed = error.is_some();
        h_flex()
            .gap_1()
            .child(render_target(self.target_line(), error))
            .when(failed, |row| {
                row.child(
                    Button::new("github-issue-retry-visibility", t("Retry"))
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, _window, cx| this.retry_visibility(cx))),
                )
            })
    }

    fn render_session_ended(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_1()
            .child(callout(Severity::Warning, session_ended_message("issue")))
            .child(
                h_flex().child(
                    Button::new("github-issue-reopen-tab", t("Reopen"))
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reopen_in_current_session(window, cx)
                        })),
                ),
            )
    }
}

impl Render for IssueDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session_ended(cx) {
            return v_flex()
                .id("github-issue-detail")
                .key_context("GithubIssueDetail")
                .track_focus(&self.focus_handle)
                .size_full()
                .p_3()
                .bg(cx.theme().colors().editor_background)
                .child(self.render_session_ended(cx))
                .into_any_element();
        }
        let now = OffsetDateTime::now_utc();
        let comments = self
            .comments
            .iter()
            .map(|comment| self.render_comment(comment, now, cx))
            .collect::<Vec<_>>();
        let issue = self.issue.clone();
        let write_actions = issue
            .as_ref()
            .map(|issue| self.render_write_actions(issue, window, cx));
        let edit_form = self.render_edit_form(cx);
        let editing = edit_form.is_some();
        let triage = issue
            .as_ref()
            .map(|issue| self.render_triage(issue, window, cx));
        let type_picker = self.render_type_picker(window, cx);
        let epic = issue
            .as_ref()
            .and_then(|issue| self.render_epic(issue, window, cx));
        let comment_box = issue.is_some().then(|| self.render_comment_box(window, cx));
        v_flex()
            .id("github-issue-detail")
            .key_context("GithubIssueDetail")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .gap(px(metrics::DETAIL_GAP))
            .px(px(metrics::DETAIL_PADDING_X))
            .pt(px(metrics::DETAIL_PADDING_TOP))
            .pb(px(metrics::DETAIL_PADDING_TOP))
            .bg(cx.theme().colors().editor_background)
            .child(self.render_header(cx))
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(self.render_actions(cx))
                    .children(write_actions),
            )
            .when_some(self.issue_error.as_ref(), |column, error| {
                column.child(error_callout(error))
            })
            .when_some(self.write_error.clone(), |column, error| {
                column.child(callout(Severity::Error, error))
            })
            .when_some(self.write_notice.clone(), |column, notice| {
                column.child(callout(Severity::Warning, notice))
            })
            .children(edit_form)
            .map(|column| match &issue {
                Some(_) if editing => column,
                Some(issue) => column.child(self.render_summary(issue, now, cx)),
                None if self.issue_error.is_none() => {
                    column.child(Label::new(t("Loading the issue…")).color(Color::Muted))
                }
                None => column,
            })
            .children(triage)
            .children(type_picker)
            .children(epic)
            .when(!editing, |column| {
                column.when_some(self.body.clone(), |column, body| {
                    column.child(render_body_card(body, cx))
                })
            })
            .children(comments)
            .when_some(self.comments_error.as_ref(), |column, error| {
                column.child(error_callout(error))
            })
            .when(self.has_more_comments(), |column| {
                column.child(
                    Button::new(
                        "github-issue-more-comments",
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
            .children(comment_box)
            .into_any_element()
    }
}
