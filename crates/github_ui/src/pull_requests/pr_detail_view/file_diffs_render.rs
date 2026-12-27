//! The "Files changed" page: each file, and its diff when it is open.

use std::rc::Rc;

use github::{ChangedFile, DiffSide, PatchLineKind, PullRequestDetails, ViewedState};
use gpui::{ClickEvent, Context, IntoElement, Window, px};
use i18n::{t, tr};
use ui::{Checkbox, ToggleState, Tooltip, prelude::*};

use super::PullRequestDetailView;
use super::file_diffs::{DiffContent, DiffRow, FileDiff};
use super::pending_review::line_of;
use crate::detail_ui::{Tone, card_frame, render_soft_pill};
use crate::issues::callout;
use crate::pull_requests::pr_detail_tabs_render::{more_on_github, muted};
use crate::pull_requests::pr_labels::file_change_label;
use crate::rows_in_view::rows_in_view;
use crate::untrusted_text::reveal_hidden_characters;

const NUMBER_WIDTH: f32 = 44.;

impl PullRequestDetailView {
    pub(crate) fn render_files_page(
        &self,
        details: &PullRequestDetails,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let files = details
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| self.render_file(index, file, cx))
            .collect::<Vec<_>>();
        let review = self.render_review_panel(window, cx);
        let diffs = &self.file_diffs;
        v_flex()
            .w_full()
            .gap_2()
            .child(review)
            .when_some(diffs.moved.as_deref(), |column, change| {
                column.child(self.render_diff_moved(change, cx))
            })
            .when_some(diffs.error.clone(), |column, error| {
                column
                    .child(callout(Severity::Warning, error))
                    .child(h_flex().child(
                        Button::new("github-diff-retry", t("Try Again")).on_click(cx.listener(
                            |this, _, _window, cx| {
                                this.sync_file_diffs(cx);
                                cx.notify();
                            },
                        )),
                    ))
            })
            .when(files.is_empty(), |column| {
                column.child(muted(t("No changed files.")))
            })
            .children(files)
            .children(more_on_github(details.files_total, details.files.len()))
            .into_any_element()
    }

    fn render_diff_moved(&self, change: &str, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .debug_selector(|| "github-diff-moved".into())
            .gap_1()
            .child(callout(
                Severity::Warning,
                tr!(
                    "The pull request changed since it was shown: {change}. Reload it to read \
                     the new diff.",
                    change
                ),
            ))
            .child(
                h_flex().child(
                    Button::new("github-diff-reload", t("Reload"))
                        .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
                ),
            )
            .into_any_element()
    }

    fn render_file(&self, index: usize, file: &ChangedFile, cx: &mut Context<Self>) -> AnyElement {
        let open = self.file_diffs.open.contains(&file.path);
        let header = self.render_file_header(file, open, cx);
        let error = self.file_diffs.mark_errors.get(&file.path).cloned();
        let body = open.then(|| self.render_file_diff(&file.path, cx));
        card_frame(cx)
            .id(("github-pr-file-card", index))
            .child(header)
            .when_some(error, |card, error| {
                card.child(callout(Severity::Error, error))
            })
            .children(body)
            .into_any_element()
    }

    fn render_file_header(
        &self,
        file: &ChangedFile,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let border = colors.border;
        let marking = self.file_diffs.marking.contains_key(&file.path);
        let viewed = file.viewed == ViewedState::Viewed;
        let selector = format!("github-pr-file-{}", file.path);
        let viewed_selector = format!("github-pr-viewed-{}", file.path);
        h_flex()
            .w_full()
            .gap_3()
            .px(px(14.))
            .py(px(8.))
            .bg(colors.surface_background)
            .when(open, |header| header.border_b_1().border_color(border))
            .child(
                h_flex()
                    .id("toggle")
                    .debug_selector(move || selector)
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let path = file.path.clone();
                        move |this, _, _window, cx| this.toggle_file_diff(&path, cx)
                    }))
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        Label::new(format!("+{}", file.additions))
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .color(Color::Success),
                    )
                    .child(
                        Label::new(format!("−{}", file.deletions))
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .color(Color::Error),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(reveal_hidden_characters(&file.path).into_owned())
                                .size(LabelSize::Small)
                                .buffer_font(cx)
                                .single_line()
                                .truncate(),
                        ),
                    )
                    .child(muted(file_change_label(file.change))),
            )
            .when(file.viewed == ViewedState::ChangedSinceViewed, |header| {
                header.child(render_soft_pill(t("Changed since viewed"), Tone::Muted, cx))
            })
            .child(
                div().debug_selector(move || viewed_selector).child(
                    Checkbox::new(
                        "viewed",
                        if viewed {
                            ToggleState::Selected
                        } else {
                            ToggleState::Unselected
                        },
                    )
                    .label(if marking { t("Saving…") } else { t("Viewed") })
                    .disabled(marking || self.session_ended(cx))
                    .on_click(cx.listener({
                        let path = file.path.clone();
                        move |this, _: &ToggleState, _window, cx| {
                            this.set_file_viewed(&path, !viewed, cx)
                        }
                    })),
                ),
            )
            .into_any_element()
    }

    fn render_file_diff(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let diffs = &self.file_diffs;
        let notice = |text: String| {
            div()
                .px(px(14.))
                .py(px(8.))
                .child(muted(text))
                .into_any_element()
        };
        let Some(diff) = diffs.loaded.get(path) else {
            return notice(if diffs.is_loading() {
                t("Loading the diff…").to_string()
            } else if diffs.exhausted {
                t("GitHub listed no diff for this file. Reload the pull request.").to_string()
            } else {
                t("The diff is not shown.").to_string()
            });
        };
        match &diff.content {
            DiffContent::Rows(rows) => self.render_rows(path, diff, rows.clone(), cx),
            DiffContent::TooLong => {
                self.render_no_diff(path, t("This diff is too long to show here.").into(), cx)
            }
            DiffContent::Unreadable => {
                self.render_no_diff(path, t("Zode could not read this diff.").into(), cx)
            }
            DiffContent::LeftOut => self.render_no_diff(
                path,
                t("GitHub does not send a diff this large.").into(),
                cx,
            ),
            DiffContent::NoText => self.render_no_diff(
                path,
                match &diff.previous_path {
                    Some(previous) => tr!(
                        "Renamed from {previous} with no change to show.",
                        previous = reveal_hidden_characters(previous)
                    ),
                    None => {
                        t("No lines to show: a binary file, or only its mode changed.").to_string()
                    }
                },
                cx,
            ),
        }
    }

    fn render_no_diff(&self, path: &str, text: String, cx: &mut Context<Self>) -> AnyElement {
        let selector = format!("github-diff-notice-{path}");
        h_flex()
            .debug_selector(move || selector)
            .w_full()
            .flex_wrap()
            .gap_2()
            .px(px(14.))
            .py(px(8.))
            .child(muted(text))
            .child(
                Button::new("github-diff-open", t("Open on GitHub"))
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(|this, _, _window, cx| {
                        cx.open_url(&format!("{}/files", this.page_url()))
                    })),
            )
            .into_any_element()
    }

    fn render_rows(
        &self,
        path: &str,
        diff: &FileDiff,
        rows: Rc<[DiffRow]>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let typed_in = self.row_with_composer(path, &rows);
        let count = rows.len();
        let render = cx.processor({
            let path = path.to_string();
            move |this, index: usize, window, cx| {
                let Some(row) = rows.get(index) else {
                    return gpui::Empty.into_any_element();
                };
                v_flex()
                    .w_full()
                    .child(this.render_row(&path, index, row, cx))
                    .children(this.render_below_row(&path, row, window, cx))
                    .into_any_element()
            }
        });
        v_flex()
            .w_full()
            .when_some(diff.previous_path.as_deref(), |column, previous| {
                column.child(div().px(px(14.)).py(px(4.)).child(muted(tr!(
                    "Renamed from {previous}",
                    previous = reveal_hidden_characters(previous)
                ))))
            })
            .child(rows_in_view("rows", count, typed_in, render))
            .into_any_element()
    }

    fn render_row(
        &self,
        path: &str,
        index: usize,
        row: &DiffRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = cx.theme().status();
        let colors = cx.theme().colors();
        let commented = self.review.line_composer.as_ref().is_some_and(|open| {
            [DiffSide::Left, DiffSide::Right].into_iter().any(|side| {
                line_of(row, side).is_some_and(|line| open.anchor.covers(path, side, line))
            })
        });
        let (marker, background) = match row.kind {
            PatchLineKind::Added => ("+", Some(status.created_background)),
            PatchLineKind::Removed => ("−", Some(status.deleted_background)),
            PatchLineKind::Header => ("", Some(colors.element_background)),
            PatchLineKind::Context | PatchLineKind::NoNewline => ("", None),
        };
        let background = if commented {
            Some(colors.element_selected)
        } else {
            background
        };
        let muted_text = matches!(row.kind, PatchLineKind::Header | PatchLineKind::NoNewline);
        let text_color = if muted_text {
            colors.text_muted
        } else {
            colors.text
        };
        h_flex()
            .id(("row", index))
            .w_full()
            .items_start()
            .when_some(background, |element, background| element.bg(background))
            .font_buffer(cx)
            .text_ui_sm(cx)
            .text_color(text_color)
            .child(self.render_line_number(path, row, DiffSide::Left, cx))
            .child(self.render_line_number(path, row, DiffSide::Right, cx))
            .child(div().flex_none().w(px(16.)).child(marker))
            .child(div().flex_1().min_w_0().child(match row.kind {
                PatchLineKind::NoNewline => SharedString::from(format!("({})", row.text)),
                _ => row.text.clone(),
            }))
            .into_any_element()
    }

    /// The number of the row on `side`, which starts a comment when clicked.
    fn render_line_number(
        &self,
        path: &str,
        row: &DiffRow,
        side: DiffSide,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cell = div()
            .flex_none()
            .w(px(NUMBER_WIDTH))
            .pr_2()
            .flex()
            .justify_end()
            .text_color(cx.theme().colors().text_muted);
        let Some(line) = line_of(row, side) else {
            return cell.into_any_element();
        };
        let (id, name) = match side {
            DiffSide::Left => ("old", "old"),
            DiffSide::Right => ("new", "new"),
        };
        let selector = format!("github-diff-{name}-{path}-{line}");
        let path = path.to_string();
        cell.id(id)
            .debug_selector(move || selector)
            .cursor_pointer()
            .hover(|cell| cell.text_color(cx.theme().colors().text_accent))
            .tooltip(Tooltip::text(t(
                "Comment on this line. Shift-click for a range.",
            )))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.comment_on_line(&path, side, line, event.modifiers().shift, window, cx)
            }))
            .child(line.to_string())
            .into_any_element()
    }
}
