//! The column at the right of a pull request's tab: merge, checks,
//! reviewers, labels and the issues it closes.

use github::{LinkedIssue, MergeQueueEntry, PullRequestDetails, RepositoryId};
use gpui::{FontWeight, Window, px};
use i18n::{t, tr};
use ui::{ButtonLike, Tooltip, design_metrics::github as metrics, prelude::*};

use crate::detail_ui::render_sidebar_card;
use crate::github_view::DetailKey;
use crate::issues::{open_issue_detail, render_plain_label_chip};
use crate::pull_requests::check_link::check_link_host;
use crate::pull_requests::merge_modal::MergeAvailability;
use crate::pull_requests::pr_detail_view::PullRequestDetailView;
use crate::pull_requests::pr_labels::{
    check_duration_label, check_label, pull_request_icon, pull_request_tone, review_state_label,
};
use crate::untrusted_text::reveal_hidden_characters;

fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// The repository part of a `owner/name` string; `None` when it is not one
/// a request may be made for.
fn repository_of(name_with_owner: &str) -> Option<RepositoryId> {
    let (owner, name) = name_with_owner.split_once('/')?;
    RepositoryId::new(owner, name)
}

/// What the merge card says, and what its button does; `None` when there is
/// nothing to do with it yet.
fn merge_message(
    availability: &Option<MergeAvailability>,
    entry: Option<&MergeQueueEntry>,
) -> (String, bool) {
    match availability {
        Some(MergeAvailability::Available(_)) => {
            (t("This pull request can be merged.").to_string(), true)
        }
        Some(MergeAvailability::WhenChecksPass { reason, .. }) => (reason.to_string(), true),
        Some(MergeAvailability::MergeQueue) => (
            t("This repository merges through a merge queue.").to_string(),
            true,
        ),
        Some(MergeAvailability::Queued) => (
            match entry {
                Some(entry) => tr!(
                    "Position {position} in the merge queue: {state}.",
                    position = entry.position,
                    state = entry.state.label()
                ),
                None => t("It is in the merge queue.").to_string(),
            },
            true,
        ),
        Some(MergeAvailability::Checking) => (
            t("GitHub is checking whether it can merge; reload in a moment.").to_string(),
            false,
        ),
        Some(MergeAvailability::Unavailable(reason)) => (reason.to_string(), false),
        None => (t("Loading…").to_string(), false),
    }
}

impl PullRequestDetailView {
    fn render_merge_card(
        &self,
        details: &PullRequestDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let availability = self.merge_availability();
        let (message, can_act) = merge_message(&availability, details.merge_queue_entry.as_ref());
        let colors = cx.theme().colors();
        let tone = pull_request_tone(&details.pull_request);
        let blocked = self.is_changing() || self.session_ended(cx);
        let button = if matches!(availability, Some(MergeAvailability::Queued)) {
            div()
                .debug_selector(|| "github-pr-queue-remove".into())
                .child(
                    Button::new("github-pr-queue-remove", t("Remove from Queue"))
                        .style(ButtonStyle::Outlined)
                        .full_width()
                        .disabled(blocked)
                        .on_click(
                            cx.listener(|this, _, _window, cx| this.remove_from_merge_queue(cx)),
                        ),
                )
                .into_any_element()
        } else {
            let label = match availability {
                Some(MergeAvailability::WhenChecksPass { .. }) => t("Merge when checks pass"),
                Some(MergeAvailability::MergeQueue) => t("Add to Merge Queue"),
                _ => t("Merge pull request"),
            };
            Button::new("github-pr-merge", label)
                .style(if can_act {
                    ButtonStyle::Brand
                } else {
                    ButtonStyle::Outlined
                })
                .full_width()
                .height(px(32.).into())
                .disabled(!can_act || blocked || self.login.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.request_merge(window, cx)))
                .into_any_element()
        };
        render_sidebar_card(
            t("Merge"),
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap(px(10.))
                        .items_start()
                        .child(
                            h_flex()
                                .flex_none()
                                .size(px(26.))
                                .justify_center()
                                .rounded(px(8.))
                                .bg(colors.element_background)
                                .border_1()
                                .border_color(colors.border_selected)
                                .child(
                                    Icon::new(pull_request_icon(&details.pull_request))
                                        .size(IconSize::Small)
                                        .color(Color::Custom(tone.color(cx))),
                                ),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(message)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                        ),
                )
                .child(button),
            cx,
        )
    }

    /// The open pull requests this one is stacked on and those stacked on
    /// it; nothing when there are none.
    fn render_stack_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(error) = &self.stack_error {
            return Some(render_sidebar_card(
                t("Stack"),
                muted(tr!("Could not read the stack: {error}", error)),
                cx,
            ));
        }
        let stack = self.stack()?.clone();
        let may_have_more = stack.more_below || stack.more_above;
        if stack.below.is_empty() && stack.above.is_empty() && !may_have_more {
            return None;
        }
        let groups = [
            (t("Based on"), stack.below),
            (t("Built on this"), stack.above),
        ];
        let mut column = v_flex()
            .debug_selector(|| "github-pr-stack".into())
            .gap_1p5();
        for (title, entries) in groups {
            if entries.is_empty() {
                continue;
            }
            column = column
                .child(muted(title))
                .children(entries.into_iter().map(|entry| {
                    let number = entry.number;
                    ButtonLike::new(("github-pr-stacked", number as usize))
                        .full_width()
                        .tooltip(Tooltip::text(format!(
                            "{} → {}",
                            reveal_hidden_characters(&entry.head_ref_name),
                            reveal_hidden_characters(&entry.base_ref_name)
                        )))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_stacked(number, window, cx)
                        }))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Label::new(format!("#{number}"))
                                        .size(LabelSize::Small)
                                        .buffer_font(cx)
                                        .color(Color::Accent),
                                )
                                .child(
                                    Label::new(reveal_hidden_characters(&entry.title).into_owned())
                                        .size(LabelSize::Small)
                                        .single_line()
                                        .truncate(),
                                )
                                .when(entry.is_draft, |row| row.child(muted(t("Draft")))),
                        )
                }));
        }
        let column = column.when(may_have_more, |column| {
            column.child(muted(t("There may be more on GitHub.")))
        });
        Some(render_sidebar_card(t("Stack"), column, cx))
    }

    fn render_checks_card(
        &self,
        details: &PullRequestDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let more = details
            .checks_total
            .saturating_sub(details.checks.len() as u64);
        render_sidebar_card(
            t("Checks"),
            v_flex()
                .gap_1p5()
                .children(details.checks.iter().enumerate().map(|(index, check)| {
                    let (glyph, color) = check_label(check.state);
                    let url = check.url.clone();
                    h_flex()
                        .id(("github-pr-sidebar-check", index))
                        .gap_2()
                        .when_some(url, |row, url| {
                            row.cursor_pointer()
                                .tooltip(Tooltip::text(tr!(
                                    "Opens {url}",
                                    url = check_link_host(&url)
                                )))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_check_details(&url, window, cx)
                                }))
                        })
                        .child(Label::new(glyph).size(LabelSize::Small).color(color))
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(reveal_hidden_characters(&check.name).into_owned())
                                    .size(LabelSize::Small)
                                    .buffer_font(cx)
                                    .single_line()
                                    .truncate(),
                            ),
                        )
                        .children(check_duration_label(check).map(|duration| muted(duration)))
                }))
                .when(more > 0, |column| {
                    column.child(muted(tr!("and {more} more on GitHub", more)))
                })
                .when(details.checks.is_empty(), |column| {
                    column.child(muted(t("No checks.")))
                }),
            cx,
        )
    }

    fn render_reviewers_card(&self, details: &PullRequestDetails, cx: &App) -> AnyElement {
        let asked = details
            .pull_request
            .requested_reviewers
            .iter()
            .filter(|login| {
                !details
                    .reviews
                    .iter()
                    .any(|review| review.author.as_deref() == Some(login.as_str()))
            });
        render_sidebar_card(
            t("Reviewers"),
            v_flex()
                .gap_1p5()
                .children(details.reviews.iter().map(|review| {
                    let (text, color) = review_state_label(review.state);
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new(crate::pull_requests::pr_labels::login_label(
                                review.author.as_deref(),
                            ))
                            .size(LabelSize::Small),
                        )
                        .child(Label::new(text).size(LabelSize::Small).color(color))
                }))
                .children(asked.map(|login| {
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new(format!("@{}", reveal_hidden_characters(login)))
                                .size(LabelSize::Small),
                        )
                        .child(muted("requested"))
                }))
                .when(
                    details.reviews.is_empty()
                        && details.pull_request.requested_reviewers.is_empty(),
                    |column| column.child(muted(t("No reviewers."))),
                ),
            cx,
        )
    }

    fn render_labels_card(&self, details: &PullRequestDetails, cx: &App) -> AnyElement {
        render_sidebar_card(
            t("Labels"),
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .children(
                    details
                        .labels
                        .iter()
                        .map(|label| render_plain_label_chip(label, cx)),
                )
                .when(details.labels.is_empty(), |row| {
                    row.child(muted(t("None.")))
                }),
            cx,
        )
    }

    fn render_linked_card(
        &self,
        details: &PullRequestDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_sidebar_card(
            t("Linked"),
            v_flex()
                .gap_1p5()
                .children(
                    details
                        .linked_issues
                        .iter()
                        .enumerate()
                        .map(|(index, issue)| {
                            let linked = issue.clone();
                            ButtonLike::new(("github-pr-linked-issue", index))
                                .full_width()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_linked_issue(&linked, window, cx)
                                }))
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .child(
                                            Label::new(format!("#{}", issue.number))
                                                .size(LabelSize::Small)
                                                .buffer_font(cx)
                                                .color(Color::Accent),
                                        )
                                        .child(
                                            Label::new(
                                                reveal_hidden_characters(&issue.title).into_owned(),
                                            )
                                            .size(LabelSize::Small)
                                            .weight(FontWeight::NORMAL)
                                            .single_line()
                                            .truncate(),
                                        ),
                                )
                        }),
                )
                .when(details.linked_issues.is_empty(), |column| {
                    column.child(muted(t("No linked issues.")))
                }),
            cx,
        )
    }

    /// Opens the issue as a tab of its own, once the click that asked for
    /// it is over: the tab strip is being updated while a click is handled.
    pub(crate) fn open_linked_issue(
        &mut self,
        issue: &LinkedIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(repository), Some(workspace)) =
            (repository_of(&issue.repository), self.workspace.upgrade())
        else {
            return;
        };
        let key = DetailKey {
            repository,
            number: issue.number,
        };
        let backend = self.backend.clone();
        let session = self.session.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                open_issue_detail(workspace, backend, session, key, window, cx);
            });
        });
    }

    /// The conversation needs about as much room as the sidebar beside it;
    /// with less, the sidebar goes below it at the page's full width.
    pub(crate) fn sidebar_stacked(&self) -> bool {
        self.page_width.narrower_than(
            metrics::PR_SIDEBAR_WIDTH * 2.
                + metrics::PR_COLUMN_GAP
                + metrics::PR_HEADER_PADDING_X * 2.,
        )
    }

    pub(crate) fn render_sidebar(
        &self,
        details: &PullRequestDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .debug_selector(|| "github-pr-sidebar".into())
            .flex_none()
            .w(px(metrics::PR_SIDEBAR_WIDTH))
            .when(self.sidebar_stacked(), |column| column.w_full())
            .gap(px(12.))
            .child(self.render_merge_card(details, cx))
            .children(self.render_stack_card(cx))
            .child(self.render_checks_card(details, cx))
            .child(self.render_reviewers_card(details, cx))
            .child(self.render_labels_card(details, cx))
            .child(self.render_linked_card(details, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_issue_repository_must_be_owner_slash_name() {
        assert!(repository_of("octo/repo").is_some());
        assert!(repository_of("octo").is_none());
        assert!(repository_of("octo/../x").is_none());
        assert!(repository_of("a/b/c").is_none());
    }

    #[test]
    fn the_button_is_off_only_while_there_is_nothing_to_do() {
        assert!(!merge_message(&None, None).1);
        assert!(!merge_message(&Some(MergeAvailability::Checking), None).1);
        let (reason, enabled) = merge_message(
            &Some(MergeAvailability::Unavailable("A draft cannot be merged.")),
            None,
        );
        assert_eq!(reason, "A draft cannot be merged.");
        assert!(!enabled);
    }

    #[test]
    fn a_queued_pull_request_is_told_its_place() {
        let entry = MergeQueueEntry {
            position: 2,
            state: github::MergeQueueState::AwaitingChecks,
        };
        let (message, _) = merge_message(&Some(MergeAvailability::Queued), Some(&entry));
        assert_eq!(
            message,
            "Position 2 in the merge queue: waiting for checks."
        );
    }
}
