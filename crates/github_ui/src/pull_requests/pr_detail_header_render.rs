//! The top of a pull request's tab: where it lives, what it is called, how it
//! stands, and the strip that picks the page below.

use github::{ChecksState, PullRequestDetails, PullRequestState, ReviewDecision};
use gpui::{FontWeight, px};
use ui::{design_metrics::github as metrics, prelude::*};

use crate::avatar::render_avatar;
use crate::detail_ui::{
    Tone, card_background, header_button, render_branch_pill, render_login, render_soft_pill,
    render_state_pill, render_title,
};
use crate::pull_requests::pr_detail_view::{PullRequestDetailView, PullRequestTab};
use crate::pull_requests::pr_labels::{
    checks_progress, commits_phrase, pull_request_icon, pull_request_tone, review_decision_label,
    state_label,
};
use crate::untrusted_text::reveal_hidden_characters;

/// The tabs, in the order they are drawn.
const TABS: [(PullRequestTab, &str); 4] = [
    (PullRequestTab::Conversation, "Conversation"),
    (PullRequestTab::Commits, "Commits"),
    (PullRequestTab::Checks, "Checks"),
    (PullRequestTab::Files, "Files changed"),
];

/// What the pull request's author is doing, in the status row.
fn intent_phrase(state: PullRequestState, commits: u64) -> String {
    match (state, commits) {
        (PullRequestState::Merged, 0) => "merged this".to_string(),
        (PullRequestState::Merged, commits) => format!("merged {}", commits_phrase(commits)),
        (_, 0) => "opened this".to_string(),
        (_, commits) => format!("wants to merge {}", commits_phrase(commits)),
    }
}

fn checks_tone(state: ChecksState) -> Tone {
    match state {
        ChecksState::Passing => Tone::Success,
        ChecksState::Failing => Tone::Danger,
        ChecksState::Running => Tone::Muted,
    }
}

fn review_tone(decision: ReviewDecision) -> Tone {
    match decision {
        ReviewDecision::Approved => Tone::Success,
        ReviewDecision::ChangesRequested => Tone::Danger,
        ReviewDecision::ReviewRequired => Tone::Muted,
    }
}

impl PullRequestDetailView {
    /// The count a tab wears; `None` for a tab that has none to show.
    fn tab_count(&self, tab: PullRequestTab, details: &PullRequestDetails) -> Option<String> {
        let count = match tab {
            PullRequestTab::Conversation => {
                let more = if self.has_more_comments() { "+" } else { "" };
                return Some(format!("{}{more}", self.comments.len()));
            }
            PullRequestTab::Commits => details.commits_total.max(details.commits.len() as u64),
            PullRequestTab::Checks => details.checks_total.max(details.checks.len() as u64),
            PullRequestTab::Files => details.files_total.max(details.files.len() as u64),
        };
        Some(count.to_string())
    }

    fn render_tab_strip(&self, details: &PullRequestDetails, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        h_flex()
            .id("github-pr-tabs")
            .debug_selector(|| "github-pr-tabs".into())
            .w_full()
            // Four tabs with their counts are wider than a side panel: they
            // scroll sideways there rather than run past its edge.
            .overflow_x_scroll()
            .gap(px(2.))
            .mt_1()
            .children(TABS.into_iter().map(|(tab, label)| {
                let active = self.tab == tab;
                let count = self.tab_count(tab, details);
                h_flex()
                    .id(("github-pr-tab", tab as usize))
                    .flex_none()
                    .h(px(metrics::PR_TAB_HEIGHT))
                    .px(px(12.))
                    .gap_2()
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(if active {
                        colors.text
                    } else {
                        gpui::transparent_black()
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.tab = tab;
                        cx.notify();
                    }))
                    .child(
                        Label::new(label)
                            .weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .color(if active { Color::Default } else { Color::Muted }),
                    )
                    .children(count.map(|count| {
                        div()
                            .px(px(6.))
                            .rounded(px(9.))
                            .bg(colors.element_background)
                            .child(
                                Label::new(count)
                                    .size(LabelSize::Custom(rems_from_px(11.)))
                                    .color(Color::Muted),
                            )
                    }))
            }))
            .into_any_element()
    }

    fn render_status_row(
        &self,
        details: &PullRequestDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pull_request = &details.pull_request;
        let (state, _) = state_label(pull_request);
        let author = pull_request.author.as_deref();
        h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .child(render_state_pill(
                state,
                pull_request_icon(pull_request),
                pull_request_tone(pull_request),
                cx,
            ))
            .child(
                h_flex()
                    .gap_1()
                    .child(render_avatar(
                        author.unwrap_or("?"),
                        None,
                        details.author_avatar_url.as_deref(),
                        px(18.),
                        cx,
                    ))
                    .child(render_login(author.unwrap_or("ghost"), cx))
                    .child(
                        Label::new(intent_phrase(pull_request.state, details.commits_total))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                h_flex()
                    .debug_selector(|| "github-pr-branches".into())
                    .min_w_0()
                    .max_w_full()
                    .gap_1()
                    .child(render_branch_pill(&pull_request.head_ref_name, cx))
                    .child(Label::new("→").size(LabelSize::Small).color(Color::Muted))
                    .child(render_branch_pill(&pull_request.base_ref_name, cx)),
            )
            .when_some(
                checks_progress(&details.checks, details.checks_total),
                |row, progress| {
                    let tone = pull_request.checks.map_or(Tone::Muted, checks_tone);
                    row.child(render_soft_pill(progress, tone, cx))
                },
            )
            .when_some(pull_request.review_decision, |row, decision| {
                let (text, _) = review_decision_label(decision);
                row.child(render_soft_pill(text, review_tone(decision), cx))
            })
            .into_any_element()
    }

    /// The buttons at the right of the repository line: the page on GitHub,
    /// checking the branch out, reading again.
    fn render_header_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        let checkout_blocker = self.checkout_blocker(cx);
        let open = cx.listener(|this, _: &gpui::ClickEvent, _window, cx| this.open_on_github(cx));
        h_flex()
            .debug_selector(|| "github-pr-header-buttons".into())
            .min_w_0()
            .max_w_full()
            .flex_wrap()
            .gap_1p5()
            .child(header_button(
                "github-pr-open",
                "Open on GitHub",
                px(28.),
                open,
            ))
            .when(self.details.is_some(), |row| match checkout_blocker {
                None => row.child(header_button(
                    "github-pr-checkout",
                    "Check out",
                    px(28.),
                    cx.listener(|this, _, window, cx| this.start_checkout(window, cx)),
                )),
                Some(blocker) => row.child(
                    div().min_w_0().flex_shrink().child(
                        Label::new(blocker.explanation())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                ),
            })
            .child(
                IconButton::new("github-pr-reload", IconName::RotateCw)
                    .loading(self.is_reloading())
                    .tooltip(ui::Tooltip::text("Reload"))
                    .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
            )
            .into_any_element()
    }

    /// The header zone, drawn from the repository line down to the tab
    /// strip. `notices` are what the page has to say first (a checkout in
    /// progress, an error), already built.
    pub(crate) fn render_header_zone(
        &self,
        notices: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let details = self.details.as_ref();
        let colors = cx.theme().colors();
        let target = self.target_line().map(|target| {
            div()
                .debug_selector(|| "github-pr-target".to_string())
                .child(crate::issues::render_target(
                    target,
                    self.visibility_error.clone(),
                ))
        });
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(10.))
            .px(px(metrics::PR_HEADER_PADDING_X))
            .pt(px(16.))
            .border_b_1()
            .border_color(colors.border)
            .bg(card_background(cx))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .justify_between()
                    .child(div().min_w_0().children(target))
                    .child(self.render_header_buttons(cx)),
            )
            .children(notices)
            .when_some(details, |column, details| {
                column
                    .child(render_title(
                        &reveal_hidden_characters(&details.pull_request.title),
                        details.pull_request.number,
                        cx,
                    ))
                    .child(self.render_status_row(details, cx))
                    .child(self.render_tab_strip(details, cx))
            })
            .when(details.is_none(), |column| column.pb(px(16.)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_author_is_said_to_want_to_merge_what_is_still_to_merge() {
        assert_eq!(
            intent_phrase(PullRequestState::Open, 1),
            "wants to merge 1 commit"
        );
        assert_eq!(
            intent_phrase(PullRequestState::Closed, 3),
            "wants to merge 3 commits"
        );
        assert_eq!(
            intent_phrase(PullRequestState::Merged, 2),
            "merged 2 commits"
        );
        assert_eq!(intent_phrase(PullRequestState::Open, 0), "opened this");
        assert_eq!(intent_phrase(PullRequestState::Merged, 0), "merged this");
    }
}
