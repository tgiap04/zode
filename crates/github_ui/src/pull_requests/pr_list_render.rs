use github::PullRequest;
use gpui::{Context, IntoElement, Render, Window, px};
use i18n::t;
use time::OffsetDateTime;
use ui::{Chip, brand_text_secondary, design_metrics::github as metrics, prelude::*};

use crate::github_view_render::empty_state;
use crate::issues::{ListLoad, updated_label};
use crate::pull_requests::pr_labels::{
    branches_label, checks_label, login_label, pull_request_tone, review_decision_label,
    state_label,
};
use crate::pull_requests::pr_list::PullRequestList;
use crate::untrusted_text::reveal_hidden_characters;

fn small(text: impl Into<SharedString>, color: Color) -> Label {
    Label::new(text).size(LabelSize::Small).color(color)
}

/// A state, a check result or a review decision as the design's pill: a raised fill and a
/// control-coloured hairline around text in the state's own colour.
fn pill(text: impl Into<SharedString>, color: Color, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    div()
        .flex_none()
        .px(px(8.))
        .py(px(1.))
        .rounded(px(metrics::PILL_RADIUS))
        .border_1()
        .border_color(colors.border_selected)
        .bg(colors.element_background)
        .child(Label::new(text).size(LabelSize::XSmall).color(color))
}

/// Below these list widths a row leaves out its branches, then its author,
/// then its checks and review, so a side panel still shows the title.
const BRANCHES_MIN_WIDTH: f32 = 900.;
const AUTHOR_MIN_WIDTH: f32 = 680.;
const CHECKS_MIN_WIDTH: f32 = 540.;
/// What a title keeps in a narrow row.
const TITLE_MIN_WIDTH: f32 = 120.;

impl PullRequestList {
    /// One row in the design's fixed columns: number, title, branches,
    /// checks and review, state, author, date. The columns have the same
    /// width in every row, so they line up down the list.
    fn render_row(
        &self,
        pull_request: &PullRequest,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = pull_request.number;
        let (state, _) = state_label(pull_request);
        let state_color = Color::Custom(pull_request_tone(pull_request).color(cx));
        // The columns a narrow panel cannot fit go, least useful first, so the
        // title keeps its room; they line up still, since every row drops the
        // same ones.
        let width = &self.row_width;
        let show_branches = !width.narrower_than(BRANCHES_MIN_WIDTH);
        let show_author = !width.narrower_than(AUTHOR_MIN_WIDTH);
        let show_checks = !width.narrower_than(CHECKS_MIN_WIDTH);
        // Narrow, the fixed columns size to what they hold instead: the widths
        // that line them up would leave the title nothing.
        let narrow = !show_checks;
        h_flex()
            .id(("github-pr-row", number as usize))
            .debug_selector(move || format!("github-pr-row-{number}"))
            .w_full()
            .h(px(metrics::PULL_REQUEST_ROW_HEIGHT))
            .flex_none()
            .gap(px(metrics::PULL_REQUEST_COLUMN_GAP))
            .px(px(metrics::ISSUE_ROW_PADDING_X))
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .cursor_pointer()
            .hover(|row| row.bg(cx.theme().colors().ghost_element_hover))
            .on_click(
                cx.listener(move |this, _, window, cx| this.open_pull_request(number, window, cx)),
            )
            .child(
                div()
                    .flex_none()
                    .when(!narrow, |cell| {
                        cell.w(px(metrics::PULL_REQUEST_NUMBER_WIDTH))
                    })
                    .child(small(format!("#{number}"), Color::Muted).buffer_font(cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .when(narrow, |column| column.min_w(px(TITLE_MIN_WIDTH)))
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(move || format!("github-pr-title-{number}"))
                            .min_w_0()
                            .flex_shrink()
                            .child(
                                Label::new(
                                    reveal_hidden_characters(&pull_request.title).into_owned(),
                                )
                                .weight(gpui::FontWeight::MEDIUM)
                                .single_line()
                                .truncate(),
                            ),
                    )
                    .when(pull_request.is_draft, |row| {
                        row.child(Chip::new(t("Draft")))
                    }),
            )
            .when(show_branches, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(metrics::PULL_REQUEST_BRANCHES_WIDTH))
                        .child(
                            small(branches_label(pull_request), Color::Muted)
                                .size(LabelSize::Caption)
                                .buffer_font(cx)
                                .single_line()
                                .truncate(),
                        ),
                )
            })
            .when(show_checks, |row| {
                row.child(
                    h_flex()
                        .flex_none()
                        .w(px(metrics::PULL_REQUEST_CHECKS_WIDTH))
                        .gap_1()
                        .when_some(pull_request.checks, |row, checks| {
                            let (text, color) = checks_label(checks);
                            row.child(pill(text, color, cx))
                        })
                        .when_some(pull_request.review_decision, |row, decision| {
                            let (text, color) = review_decision_label(decision);
                            row.child(pill(text, color, cx))
                        }),
                )
            })
            .child(
                h_flex()
                    .debug_selector(move || format!("github-pr-state-{number}"))
                    .flex_none()
                    .when(!narrow, |cell| {
                        cell.w(px(metrics::PULL_REQUEST_STATE_WIDTH))
                    })
                    .when(!pull_request.is_draft, |cell| {
                        cell.child(pill(state, state_color, cx))
                    }),
            )
            .when(show_author, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(metrics::PULL_REQUEST_AUTHOR_WIDTH))
                        .child(
                            small(
                                login_label(pull_request.author.as_deref()),
                                Color::Custom(brand_text_secondary(cx)),
                            )
                            .single_line()
                            .truncate(),
                        ),
                )
            })
            .child(
                h_flex()
                    .debug_selector(move || format!("github-pr-date-{number}"))
                    .flex_none()
                    .when(!narrow, |cell| cell.w(px(metrics::PULL_REQUEST_DATE_WIDTH)))
                    .justify_end()
                    .child(small(
                        updated_label(&pull_request.updated_at, now),
                        Color::Muted,
                    )),
            )
            .into_any_element()
    }
}

impl Render for PullRequestList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = OffsetDateTime::now_utc();
        let rows = self
            .visible_rows()
            .into_iter()
            .map(|pull_request| self.render_row(pull_request, now, cx))
            .collect::<Vec<_>>();
        let status = match self.load_state() {
            ListLoad::Loading => Some(small(t("Loading pull requests…"), Color::Muted)),
            ListLoad::Failed(error) => Some(small(format!("{error:#}"), Color::Warning)),
            ListLoad::Idle | ListLoad::LoadingMore => None,
        };
        let empty = (*self.load_state() == ListLoad::Idle && rows.is_empty() && !self.has_more())
            .then(|| {
                empty_state(
                    IconName::PullRequest,
                    t("No pull requests here").to_string(),
                    t("Change the filters to see more."),
                    None,
                )
            });
        let loading_more = *self.load_state() == ListLoad::LoadingMore;
        v_flex()
            .size_full()
            .gap_2()
            .when(self.mine().is_some(), |column| {
                column.child(small(
                    t("“Mine” narrows the pull requests loaded so far."),
                    Color::Muted,
                ))
            })
            .when_some(status, |column, status| column.child(status))
            .child(
                crate::github_view_render::well(cx)
                    .id("github-pr-rows")
                    .relative()
                    .child(self.row_width.probe())
                    .overflow_y_scroll()
                    .child(v_flex().children(rows))
                    .children(empty)
                    .when(self.has_more(), |column| {
                        column.child(
                            Button::new(
                                "github-prs-load-more",
                                if loading_more {
                                    t("Loading…")
                                } else {
                                    t("Load more")
                                },
                            )
                            .disabled(loading_more)
                            .on_click(cx.listener(|this, _, _window, cx| this.load_more(cx))),
                        )
                    }),
            )
    }
}
