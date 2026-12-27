//! The changed files of a review with their diffs, and a comment on a line
//! where the host takes one.

use std::collections::HashMap;
use std::rc::Rc;

use code_hosts::{ChangedFile, FileChange, FileDiff, LineComment};
use github::{PatchError, PatchLine, PatchLineKind, parse_patch};
use github_ui::{reveal_hidden_characters, rows_in_view};
use gpui::{AnyElement, Context, Focusable as _, SharedString, Task, Window};
use i18n::{t, tr};
use ui::prelude::*;

use crate::review_view::{ReviewView, clear_if_unchanged};
use crate::reviews_view_render::muted;

/// A tab is a control character, which would otherwise show as a marker.
const TAB: &str = "    ";
const NUMBER_WIDTH: f32 = 44.;

pub(crate) struct Row {
    kind: PatchLineKind,
    old_line: Option<u64>,
    new_line: Option<u64>,
    /// Ready to draw: hidden characters shown.
    text: SharedString,
}

impl From<PatchLine> for Row {
    fn from(line: PatchLine) -> Self {
        let text = line.text.replace('\t', TAB);
        Self {
            kind: line.kind,
            old_line: line.old_line,
            new_line: line.new_line,
            text: reveal_hidden_characters(&text).into_owned().into(),
        }
    }
}

/// What is shown under an unfolded file.
pub(crate) enum Diff {
    Loading(#[allow(dead_code, reason = "dropping it stops the read")] Task<()>),
    Rows(Rc<[Row]>),
    Message(String),
}

/// The line a comment is being written on.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LineTarget {
    pub path: String,
    pub row: usize,
}

#[derive(Default)]
pub(crate) struct ReviewFiles {
    pub list: Vec<ChangedFile>,
    pub next: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
    /// The unfolded ones, by path.
    pub open: HashMap<String, Diff>,
    pub target: Option<LineTarget>,
    task: Option<Task<()>>,
}

fn rows_of(patch: &str) -> Diff {
    match parse_patch(patch) {
        Ok(lines) if lines.is_empty() => {
            Diff::Message(t("Only line endings or the line break at the end changed.").to_string())
        }
        Ok(lines) => Diff::Rows(lines.into_iter().map(Row::from).collect()),
        Err(error @ (PatchError::TooLong | PatchError::Unreadable)) => {
            Diff::Message(format!("{error:#}"))
        }
    }
}

impl ReviewView {
    pub(crate) fn read_files(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        if self.is_disconnected(cx) || self.files.loading {
            return;
        }
        let page = self
            .host
            .clone()
            .files(self.project.clone(), self.number, cursor.clone());
        self.files.loading = true;
        self.files.error = None;
        self.files.next = None;
        self.files.task = Some(cx.spawn(async move |this, cx| {
            let page = page.await;
            this.update(cx, |this, cx| {
                this.files.loading = false;
                match page {
                    Ok(page) => {
                        this.files.list.extend(page.items);
                        this.files.next = page.next;
                    }
                    Err(error) => {
                        this.files.error = Some(format!("{error:#}"));
                        this.files.next = cursor;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn toggle_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.files.open.remove(path).is_some() {
            cx.notify();
            return;
        }
        let Some(file) = self.files.list.iter().find(|file| file.path == path) else {
            return;
        };
        let diff = match file.diff.clone() {
            FileDiff::Patch(patch) => rows_of(&patch),
            FileDiff::TooLarge => {
                Diff::Message(t("This diff is too large to show here.").to_string())
            }
            FileDiff::Binary => Diff::Message(t("This is a binary file.").to_string()),
            FileDiff::NoText => Diff::Message(t("No lines changed.").to_string()),
            FileDiff::Blobs { old, new } => {
                if self.is_disconnected(cx) {
                    return;
                }
                // Comparing the two versions takes a moment for a long file.
                let patch = cx.background_spawn(self.host.clone().file_patch(
                    self.project.clone(),
                    old,
                    new,
                ));
                let path = path.to_string();
                Diff::Loading(cx.spawn(async move |this, cx| {
                    let patch = patch.await;
                    this.update(cx, |this, cx| {
                        let diff = match patch {
                            Ok(patch) => rows_of(&patch),
                            Err(error) => Diff::Message(format!("{error:#}")),
                        };
                        this.files.open.insert(path, diff);
                        cx.notify();
                    })
                    .ok();
                }))
            }
        };
        self.files.open.insert(path.to_string(), diff);
        cx.notify();
    }

    pub(crate) fn comment_on(
        &mut self,
        path: &str,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.kind.has_line_comments() {
            return;
        }
        self.files.target = Some(LineTarget {
            path: path.to_string(),
            row,
        });
        window.focus(&self.line_composer.focus_handle(cx), cx);
        cx.notify();
    }

    pub(crate) fn send_line_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.line_composer.read(cx).text(cx);
        let (Some(target), Some(detail)) = (&self.files.target, &self.detail) else {
            return;
        };
        let Some(Diff::Rows(rows)) = self.files.open.get(&target.path) else {
            return;
        };
        let (Some(row), Some(file)) = (
            rows.get(target.row),
            self.files.list.iter().find(|file| file.path == target.path),
        ) else {
            return;
        };
        let comment = LineComment {
            path: file.path.clone(),
            previous_path: file.previous_path.clone(),
            old_line: row.old_line,
            new_line: row.new_line,
            body: body.clone(),
        };
        let head = detail.head.clone();
        let target = target.clone();
        if body.trim().is_empty() || !self.may_write(cx) {
            return;
        }
        let sent =
            self.host
                .clone()
                .add_line_comment(self.project.clone(), self.number, head, comment);
        self.finish_write(sent, window, cx, move |this, (), window, cx| {
            clear_if_unchanged(&this.line_composer, &body, window, cx);
            if this.files.target.as_ref() == Some(&target)
                && this.line_composer.read(cx).is_empty(cx)
            {
                this.files.target = None;
            }
            this.notice = Some(t("The comment was sent.").to_string());
            this.read_comments(None, cx);
        });
    }

    pub(crate) fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let line_hint = if self.kind.has_line_comments() {
            t("Click a line to comment on it.").to_string()
        } else {
            tr!(
                "Zode cannot comment on a line on {service}: do that in the browser.",
                service = self.kind.label()
            )
        };
        v_flex()
            .w_full()
            .gap_1()
            .child(Label::new(t("Changed Files")))
            .child(muted(line_hint))
            .children(
                self.files
                    .list
                    .iter()
                    .enumerate()
                    .map(|(index, file)| self.render_file(index, file, cx))
                    .collect::<Vec<_>>(),
            )
            .children(self.files.error.clone().map(|error| {
                Label::new(reveal_hidden_characters(&error).into_owned()).color(Color::Error)
            }))
            .when(self.files.loading, |list| list.child(muted(t("Loading…"))))
            .when(self.files.next.is_some(), |list| {
                list.child(
                    h_flex().child(
                        Button::new("more-files", t("More Files"))
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = this.files.next.clone();
                                this.read_files(next, cx)
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_file(&self, index: usize, file: &ChangedFile, cx: &mut Context<Self>) -> AnyElement {
        let open = self.files.open.get(&file.path);
        let name = match &file.previous_path {
            Some(previous) => format!("{previous} → {}", file.path),
            None => file.path.clone(),
        };
        let change = match file.change {
            FileChange::Added => t("Added"),
            FileChange::Removed => t("Removed"),
            FileChange::Modified => t("Changed"),
            FileChange::Renamed => t("Renamed"),
        };
        let path = file.path.clone();
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .id(("code-host-file", index))
                    .w_full()
                    .gap_2()
                    .px_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|row| row.bg(cx.theme().colors().element_hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_file(&path, cx)))
                    .child(
                        Icon::new(if open.is_some() {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::Small),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(reveal_hidden_characters(&name).into_owned())
                                .size(LabelSize::Small)
                                .truncate(),
                        ),
                    )
                    .child(muted(change)),
            )
            .children(open.map(|diff| match diff {
                Diff::Loading(_) => muted(t("Loading…")).into_any_element(),
                Diff::Message(message) => {
                    muted(reveal_hidden_characters(message).into_owned()).into_any_element()
                }
                Diff::Rows(rows) => {
                    let target = self
                        .files
                        .target
                        .as_ref()
                        .filter(|target| target.path == file.path)
                        .map(|target| target.row);
                    let path = file.path.clone();
                    let count = rows.len();
                    let rows = rows.clone();
                    let render = cx.processor(move |this, row_index: usize, _, cx| {
                        v_flex()
                            .w_full()
                            .children(
                                rows.get(row_index)
                                    .map(|row| this.render_row(index, &path, row_index, row, cx)),
                            )
                            .when(target == Some(row_index), |column| {
                                column.child(this.render_line_composer(cx))
                            })
                            .into_any_element()
                    });
                    rows_in_view(("code-host-rows", index), count, target, render)
                        .into_any_element()
                }
            }))
            .into_any_element()
    }

    fn render_row(
        &self,
        file: usize,
        path: &str,
        index: usize,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = cx.theme().status();
        let colors = cx.theme().colors();
        let (marker, background) = match row.kind {
            PatchLineKind::Added => ("+", Some(status.created_background)),
            PatchLineKind::Removed => ("−", Some(status.deleted_background)),
            PatchLineKind::Header => ("", Some(colors.element_background)),
            PatchLineKind::Context | PatchLineKind::NoNewline => ("", None),
        };
        let is_line = !matches!(row.kind, PatchLineKind::Header | PatchLineKind::NoNewline);
        let number = |line: Option<u64>| {
            div()
                .flex_none()
                .w(px(NUMBER_WIDTH))
                .pr_2()
                .text_color(colors.text_muted)
                .children(line.map(|line| line.to_string()))
        };
        let commentable = is_line && self.kind.has_line_comments();
        let path = path.to_string();
        h_flex()
            .id(SharedString::from(format!("code-host-row-{file}-{index}")))
            .w_full()
            .items_start()
            .when_some(background, |element, background| element.bg(background))
            .font_buffer(cx)
            .text_ui_sm(cx)
            .text_color(if is_line {
                colors.text
            } else {
                colors.text_muted
            })
            .when(commentable, |element| {
                element
                    .cursor_pointer()
                    .hover(|row| row.bg(colors.element_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.comment_on(&path, index, window, cx)
                    }))
            })
            .child(number(row.old_line))
            .child(number(row.new_line))
            .child(div().flex_none().w(px(16.)).child(marker))
            .child(div().flex_1().min_w_0().child(row.text.clone()))
            .into_any_element()
    }

    fn render_line_composer(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .p_2()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().colors().border)
                    .child(self.line_composer.clone()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("send-line-comment", t("Comment"))
                            .style(ButtonStyle::Filled)
                            .disabled(self.writing)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.send_line_comment(window, cx)
                            })),
                    )
                    .child(
                        Button::new("cancel-line-comment", t("Cancel")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.files.target = None;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .into_any_element()
    }
}
