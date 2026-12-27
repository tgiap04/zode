//! One row of the issue list, and the small pieces other issue views reuse:
//! the state icon, the label chip and the assignee faces.

use std::sync::Arc;

use github::{Issue, IssueState, Label as IssueLabel, MAX_SUB_ISSUE_DEPTH, StateReason};
use gpui::{AnyElement, MouseButton, MouseDownEvent, Window, px};
use i18n::{t, tr_plural};
use time::OffsetDateTime;
use ui::{
    Disclosure, Tooltip, brand_text_secondary, design_metrics::github as metrics, prelude::*,
};

use crate::avatar::{render_author_tag, render_people};
use crate::issues::epic_tree::{TreeRow, progress_label};
use crate::issues::issue_filters::label_color;
use crate::issues::issue_list::IssueList;
use crate::issues::issue_list_render::updated_label;
use crate::issues::issue_type_picker::render_type_chip;
use crate::untrusted_text::reveal_hidden_characters;

pub(crate) const ROW_HEIGHT: f32 = 36.;
/// Every row's lead is built of fixed slots, so a row's icon and title line
/// up with its neighbours' whether or not it has a checkbox or a chevron.
const CHECKBOX_SLOT: f32 = 16.;
const DISCLOSURE_SLOT: f32 = 20.;
const DISCLOSURE_GAP: f32 = 4.;
const STATE_ICON: f32 = 16.;
/// One level deeper: a sub-issue's icon sits under its parent's title.
const NEST: f32 = STATE_ICON + metrics::ISSUE_ROW_GAP;
const SHOWN_LABELS: usize = 3;

/// Below these list widths a row leaves out its author, then its assignees
/// and comment count, so a side panel still shows the title.
const META_AUTHOR_MIN_WIDTH: f32 = 640.;
const META_PEOPLE_MIN_WIDTH: f32 = 480.;
/// What a title keeps in a narrow row, ahead of its chips.
const TITLE_MIN_WIDTH: f32 = 120.;
/// A label as long as a sentence is cut short in its pill rather than
/// taking the row.
const LABEL_CHIP_MAX_WIDTH: f32 = 180.;

/// The icon, its colour and what it means. Each state has its own shape, so
/// colour is never the only difference.
pub(crate) fn state_icon(issue: &Issue) -> (IconName, Color, &'static str) {
    match (issue.state, issue.state_reason) {
        (IssueState::Open, _) => (IconName::TodoProgress, Color::Success, t("Open")),
        (IssueState::Closed, Some(StateReason::NotPlanned)) => {
            (IconName::XCircle, Color::Muted, t("Closed as not planned"))
        }
        (IssueState::Closed, Some(StateReason::Duplicate)) => {
            (IconName::XCircle, Color::Muted, t("Closed as duplicate"))
        }
        (IssueState::Closed, _) => (
            IconName::TodoComplete,
            Color::Accent,
            t("Closed as completed"),
        ),
    }
}

pub(crate) fn render_state_icon(id: impl Into<ElementId>, issue: &Issue) -> AnyElement {
    let (icon, color, meaning) = state_icon(issue);
    div()
        .id(id.into())
        .flex_none()
        .tooltip(Tooltip::text(meaning))
        .child(Icon::new(icon).size(IconSize::Small).color(color))
        .into_any_element()
}

/// A pill with the label's own colour as a dot, so the name is always drawn
/// in the theme's text colour whatever the label's colour is.
pub(crate) fn render_label_chip(label: &IssueLabel, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let dot = label_color(&label.color).unwrap_or(colors.text_muted);
    h_flex()
        .debug_selector(|| "github-label-chip".into())
        .flex_none()
        .max_w(px(LABEL_CHIP_MAX_WIDTH))
        .min_w_0()
        .h(px(20.))
        .gap(px(5.))
        .px(px(8.))
        .rounded(px(metrics::PILL_RADIUS))
        .bg(colors.element_background)
        .border_1()
        .border_color(colors.border_selected)
        .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
        .child(label_name(label, LabelSize::XSmall, cx))
        .into_any_element()
}

/// The label as an issue's own tab draws it: the name alone in a pill.
pub(crate) fn render_plain_label_chip(label: &IssueLabel, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .max_w(px(LABEL_CHIP_MAX_WIDTH))
        .min_w_0()
        .px(px(8.))
        .py(px(1.))
        .rounded(px(metrics::PILL_RADIUS))
        .bg(colors.element_background)
        .border_1()
        .border_color(colors.border_selected)
        .child(label_name(label, LabelSize::Small, cx))
        .into_any_element()
}

fn label_name(label: &IssueLabel, size: LabelSize, cx: &App) -> AnyElement {
    div()
        .min_w_0()
        .child(
            Label::new(reveal_hidden_characters(&label.name).into_owned())
                .size(size)
                .color(Color::Custom(brand_text_secondary(cx)))
                .single_line()
                .truncate(),
        )
        .into_any_element()
}

/// The issue's assignees as overlapping faces with their logins.
pub(crate) fn render_assignee_faces(
    id: impl Into<ElementId>,
    issue: &Issue,
    cx: &App,
) -> Option<AnyElement> {
    let people = issue
        .assignees
        .iter()
        .map(|login| {
            (
                reveal_hidden_characters(login).into_owned(),
                issue.assignee_avatars.get(login).cloned(),
            )
        })
        .collect::<Vec<_>>();
    render_people(id, &people, px(180.), cx)
}

/// What an opened row's sub-issues are doing while they are not shown, in
/// a line as tall as a row so the list can be drawn by range.
pub(crate) fn render_status_entry(depth: usize, text: &str) -> AnyElement {
    h_flex()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .pl(px(metrics::ISSUE_ROW_PADDING_X + lead_width(depth + 1)))
        .child(
            Label::new(text.to_string())
                .size(LabelSize::Small)
                .color(Color::Muted)
                .single_line(),
        )
        .into_any_element()
}

/// How far a row at `depth` sits its state icon from the row's padding.
fn lead_width(depth: usize) -> f32 {
    CHECKBOX_SLOT + metrics::ISSUE_ROW_GAP + NEST * depth as f32 + DISCLOSURE_SLOT + DISCLOSURE_GAP
}

impl IssueList {
    /// The lead of a row: the checkbox (top-level rows only), the indent, the
    /// chevron when it opens, and the state icon, each in a slot of its own
    /// width.
    fn render_row_lead(&self, index: usize, row: &TreeRow, cx: &mut Context<Self>) -> AnyElement {
        let top_level = row.depth == 0;
        h_flex()
            .flex_none()
            .child(
                div()
                    .flex_none()
                    .w(px(CHECKBOX_SLOT))
                    .when(top_level, |slot| {
                        slot.child(self.render_row_checkbox(row.issue.number, cx))
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(metrics::ISSUE_ROW_GAP + NEST * row.depth as f32)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w(px(DISCLOSURE_SLOT))
                    .mr(px(DISCLOSURE_GAP))
                    .justify_center()
                    .children(self.render_disclosure(index, row, cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w(px(STATE_ICON))
                    .debug_selector(|| format!("github-issue-state-{index}"))
                    .child(render_state_icon(("github-issue-state", index), &row.issue)),
            )
            .into_any_element()
    }

    /// The chevron that opens a parent row.
    fn render_disclosure(
        &self,
        index: usize,
        row: &TreeRow,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let opens = (row.nests_listed || row.issue.sub_issues_summary.total > 0)
            && row.depth + 1 < MAX_SUB_ISSUE_DEPTH;
        if !opens {
            return None;
        }
        let this = cx.entity().downgrade();
        let key = row.key.clone();
        Disclosure::new(("github-issue-disclosure", index), self.is_open(row))
            .on_toggle_expanded(Arc::new(
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| this.toggle_sub_issues(key.clone(), cx))
                        .ok();
                },
            )
                as Arc<dyn Fn(&gpui::ClickEvent, &mut Window, &mut App)>)
            .into_any_element()
            .into()
    }

    fn render_row_meta(
        &self,
        index: usize,
        issue: &Issue,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let comments = issue.comment_count;
        // A side panel has room for the title and the date; the rest goes, the
        // author first, rather than squeezing the title to nothing.
        let show_author = !self.row_width.narrower_than(META_AUTHOR_MIN_WIDTH);
        let show_people = !self.row_width.narrower_than(META_PEOPLE_MIN_WIDTH);
        h_flex()
            .flex_none()
            .gap_3()
            .justify_end()
            .when(show_people, |meta| {
                meta.children(render_assignee_faces(
                    ("github-issue-assignees", index),
                    issue,
                    cx,
                ))
            })
            .when(show_people && comments > 0, |meta| {
                meta.child(
                    h_flex()
                        .id(("github-issue-comments", index))
                        .gap_1()
                        .tooltip(Tooltip::text(tr_plural!(
                            comments,
                            "{count} comment",
                            "{count} comments"
                        )))
                        .child(
                            Icon::new(IconName::Thread)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(comments.to_string())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
            })
            .when_some(
                issue.author.as_deref().filter(|_| show_author),
                |meta, login| {
                    meta.child(render_author_tag(
                        ("github-issue-author", index),
                        login,
                        issue.author_avatar_url.as_deref(),
                        cx,
                    ))
                },
            )
            .child(
                div()
                    .debug_selector(move || format!("github-issue-date-{index}"))
                    .w(px(84.))
                    .flex()
                    .justify_end()
                    .child(
                        Label::new(updated_label(&issue.updated_at, now))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .single_line(),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_row(
        &self,
        index: usize,
        row: &TreeRow,
        now: OffsetDateTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let issue = &row.issue;
        let number = issue.number;
        // Sub-issues are shown under their parent but are not rows of this
        // list: they are not selected or given the row menu.
        let top_level = row.depth == 0;
        let ticked = top_level && self.selected.contains(&number);
        let key = row.key.clone();
        let colors = cx.theme().colors();
        let hidden_labels = issue.labels.len().saturating_sub(SHOWN_LABELS);
        let narrow = self.row_width.narrower_than(META_AUTHOR_MIN_WIDTH);
        h_flex()
            .id(("github-issue-row", index))
            .debug_selector(|| format!("github-issue-row-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .gap(px(metrics::ISSUE_ROW_GAP))
            .px(px(metrics::ISSUE_ROW_PADDING_X))
            .border_b_1()
            .border_color(colors.border_variant)
            .cursor_pointer()
            .when(ticked, |row| row.bg(colors.element_selected))
            .hover(|row| row.bg(colors.ghost_element_hover))
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.open_issue_key(key.clone(), window, cx)
                }),
            )
            .when(top_level, |row| {
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.deploy_row_menu(number, event.position, window, cx)
                    }),
                )
            })
            .child(self.render_row_lead(index, row, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        div()
                            .debug_selector(|| format!("github-issue-title-{index}"))
                            .min_w_0()
                            // In a narrow panel the chips beside it would
                            // otherwise take all of the room.
                            .when(narrow, |title| title.min_w(px(TITLE_MIN_WIDTH)))
                            .flex_shrink()
                            .child(
                                Label::new(reveal_hidden_characters(&issue.title).into_owned())
                                    .weight(gpui::FontWeight::MEDIUM)
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .child(
                        div().flex_none().child(
                            Label::new(format!("#{number}"))
                                .size(LabelSize::Small)
                                .buffer_font(cx)
                                .color(Color::Muted),
                        ),
                    )
                    .when_some(issue.issue_type.as_deref(), |line, name| {
                        line.child(
                            div()
                                .flex_none()
                                .child(render_type_chip(name, &self.issue_types)),
                        )
                    })
                    .when_some(
                        progress_label(issue.sub_issues_summary),
                        |line, progress| {
                            line.child(
                                div().flex_none().child(
                                    Label::new(progress)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                            )
                        },
                    )
                    .child(
                        // Chips give way before the title does: they are cut
                        // at the row's edge rather than squeezing it.
                        h_flex()
                            .flex_shrink()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_2()
                            .children(
                                issue
                                    .labels
                                    .iter()
                                    .take(SHOWN_LABELS)
                                    .map(|label| render_label_chip(label, cx)),
                            )
                            .when(hidden_labels > 0, |line| {
                                line.child(
                                    Label::new(format!("+{hidden_labels}"))
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            }),
                    ),
            )
            .child(self.render_row_meta(index, issue, now, cx))
            .into_any_element()
    }
}
