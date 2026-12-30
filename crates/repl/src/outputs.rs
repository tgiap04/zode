//! # REPL Output Module
//!
//! This module provides the core functionality for handling and displaying
//! various types of output from Jupyter kernels.
//!
//! ## Key Components
//!
//! - `OutputContent`: An enum that encapsulates different types of output content.
//! - `ExecutionView`: Manages the display of outputs for a single execution.
//! - `ExecutionStatus`: Represents the current status of an execution.
//!
//! ## Output Types
//!
//! The module supports several output types, including:
//! - Plain text
//! - Markdown
//! - Images (PNG, JPEG and SVG)
//! - Tables
//! - Error messages
//!
//! ## Clipboard Support
//!
//! Most output types implement the `SupportsClipboard` trait, allowing
//! users to easily copy output content to the system clipboard.
//!
//! ## Rendering
//!
//! The module provides rendering capabilities for each output type,
//! ensuring proper display within the REPL interface.
//!
//! ## Jupyter Integration
//!
//! This module is designed to work with Jupyter message protocols,
//! interpreting and displaying various types of Jupyter output.

use i18n::{Message, mark, t, tr, tr_plural, translate};
use std::cmp::Reverse;
use std::iter;

use editor::{Editor, MultiBuffer};
use gpui::{AnyElement, ClipboardItem, Entity, EventEmitter, Render, WeakEntity};
use language::Buffer;
use menu;
use runtimelib::{ExecutionState, JupyterMessage, JupyterMessageContent, MimeBundle, MimeType};
use ui::{CommonAnimationExt, CopyButton, IconButton, Tooltip, prelude::*};

mod image;
use image::ImageView;

mod limits;
use limits::COST_OF_ERROR;
pub(crate) use limits::{
    COST_OF_OUTPUT, NotMarkdown, OutputLimits, Refusal, append_to_stream, beginning_of_text,
};
use limits::{can_convert_html, cost_of_text, end_of_text};

mod markdown;
use markdown::MarkdownView;
pub(crate) use markdown::new_markdown;

mod table;
use table::TableView;

mod json;
use json::JsonView;

mod html;

mod svg;
use svg::SvgView;
#[cfg(test)]
pub(crate) use svg::drawings_started as svg_drawings_started;

pub mod plain;
use plain::TerminalOutput;

pub(crate) mod user_error;
use user_error::ErrorView;
use workspace::Workspace;

use crate::repl_settings::ReplSettings;
use settings::Settings;

/// When deciding what to render from a collection of mediatypes, we need to rank them in order of importance
fn rank_mime_type(mimetype: &MimeType) -> usize {
    match mimetype {
        MimeType::DataTable(_) => 7,
        MimeType::Html(_) => 6,
        MimeType::Json(_) => 5,
        MimeType::Png(_) => 4,
        // Behind the JPEG that it ties with: see `Output::representations`.
        MimeType::Jpeg(_) | MimeType::Svg(_) => 3,
        MimeType::Markdown(_) => 2,
        MimeType::Plain(_) => 1,
        // All other media types are not supported in Zode at this time
        _ => 0,
    }
}

pub(crate) trait OutputContent {
    fn clipboard_content(&self, window: &Window, cx: &App) -> Option<ClipboardItem>;
    fn copy(&self, window: &Window, cx: &mut App) {
        if let Some(item) = self.clipboard_content(window, cx) {
            cx.write_to_clipboard(item);
        }
    }
    fn has_clipboard_content(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn has_buffer_content(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn buffer_content(&mut self, _window: &mut Window, _cx: &mut App) -> Option<Entity<Buffer>> {
        None
    }
}

impl<V: OutputContent + 'static> OutputContent for Entity<V> {
    fn clipboard_content(&self, window: &Window, cx: &App) -> Option<ClipboardItem> {
        self.read(cx).clipboard_content(window, cx)
    }

    fn has_clipboard_content(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).has_clipboard_content(window, cx)
    }

    fn has_buffer_content(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).has_buffer_content(window, cx)
    }

    fn copy(&self, window: &Window, cx: &mut App) {
        self.update(cx, |item, cx| item.copy(window, cx))
    }

    fn buffer_content(&mut self, window: &mut Window, cx: &mut App) -> Option<Entity<Buffer>> {
        self.update(cx, |item, cx| item.buffer_content(window, cx))
    }
}

pub enum Output {
    Plain {
        content: Entity<TerminalOutput>,
        display_id: Option<String>,
    },
    Stream {
        content: Entity<TerminalOutput>,
    },
    Image {
        content: Entity<ImageView>,
        display_id: Option<String>,
    },
    Svg {
        content: Entity<SvgView>,
        /// Another form of the output, for as long as the picture is not drawn.
        instead: Option<Box<Output>>,
        display_id: Option<String>,
    },
    ErrorOutput(ErrorView),
    Message(String),
    Table {
        content: Entity<TableView>,
        display_id: Option<String>,
    },
    Markdown {
        content: Entity<MarkdownView>,
        display_id: Option<String>,
    },
    Json {
        content: Entity<JsonView>,
        display_id: Option<String>,
    },
    ClearOutputWaitMarker,
    /// What is shown of an output, under a line that says what of it is missing.
    Noted {
        note: SharedString,
        output: Box<Output>,
    },
    /// An output of a notebook's file that is not drawn. The line of an output
    /// before it counts it.
    NotShown,
}

/// The line for an output of a notebook's file that no part of is shown.
pub(crate) const TOO_LARGE: &str =
    mark("This output is too large to show. It is kept in the file.");

/// The line for an output that a newer Zode might show.
pub(crate) const UNREADABLE: &str = mark("Zode can't show this output. It is kept in the file.");

const RICHER_FORM_NOT_SHOWN: &str =
    mark("A richer form of this output is not shown. It is kept in the file.");

const BEGINNING_LEFT_OUT: &str =
    mark("The beginning of this output is left out. It is kept in the file.");

const BEGINNING_DROPPED: &str =
    mark("The beginning of this output was dropped, as it is too long to keep.");

/// The line that stands for the outputs a cell has no room to draw.
pub(crate) fn outputs_not_shown(count: usize) -> String {
    tr_plural!(
        count,
        "{count} more output is not shown. It is kept in the file.",
        "{count} more outputs are not shown. They are kept in the file."
    )
}

impl Output {
    pub fn to_nbformat(&self, cx: &App) -> Option<nbformat::v4::Output> {
        match self {
            Output::Stream { content } => {
                let text = content.read(cx).full_text();
                Some(nbformat::v4::Output::Stream {
                    name: "stdout".to_string(),
                    text: nbformat::v4::MultilineString(text),
                })
            }
            Output::Plain { content, .. } => {
                let text = content.read(cx).full_text();
                let mut data = jupyter_protocol::media::Media::default();
                data.content.push(jupyter_protocol::MediaType::Plain(text));
                Some(nbformat::v4::Output::DisplayData(
                    nbformat::v4::DisplayData {
                        data,
                        metadata: serde_json::Map::new(),
                    },
                ))
            }
            Output::ErrorOutput(error_view) => {
                let traceback_text = error_view.traceback.read(cx).full_text();
                let traceback_lines: Vec<String> =
                    traceback_text.lines().map(|s| s.to_string()).collect();
                Some(nbformat::v4::Output::Error(nbformat::v4::ErrorOutput {
                    ename: error_view.ename.clone(),
                    evalue: error_view.evalue.clone(),
                    traceback: traceback_lines,
                }))
            }
            Output::Image { .. }
            | Output::Svg { .. }
            | Output::Markdown { .. }
            | Output::Table { .. }
            | Output::Json { .. } => None,
            Output::Message(_) => None,
            Output::ClearOutputWaitMarker => None,
            Output::Noted { .. } | Output::NotShown => None,
        }
    }
}

impl Output {
    fn render_output_controls<V: OutputContent + 'static, T: 'static>(
        v: Entity<V>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Option<AnyElement> {
        if !v.has_clipboard_content(window, cx) && !v.has_buffer_content(window, cx) {
            return None;
        }

        Some(
            h_flex()
                .pl_1()
                .when(v.has_clipboard_content(window, cx), |el| {
                    let v = v.clone();
                    el.child(
                        IconButton::new(ElementId::Name("copy-output".into()), IconName::Copy)
                            .style(ButtonStyle::Transparent)
                            .tooltip(Tooltip::text(t("Copy Output")))
                            .on_click(move |_, window, cx| v.copy(window, cx)),
                    )
                })
                .when(v.has_buffer_content(window, cx), |el| {
                    let v = v.clone();
                    el.child(
                        IconButton::new(
                            ElementId::Name("open-in-buffer".into()),
                            IconName::FileTextOutlined,
                        )
                        .style(ButtonStyle::Transparent)
                        .tooltip(Tooltip::text(t("Open in Buffer")))
                        .on_click({
                            let workspace = workspace.clone();
                            move |_, window, cx| {
                                let buffer_content =
                                    v.update(cx, |item, cx| item.buffer_content(window, cx));

                                if let Some(buffer_content) = buffer_content.as_ref() {
                                    let buffer = buffer_content.clone();
                                    let editor = Box::new(cx.new(|cx| {
                                        let multibuffer = cx.new(|cx| {
                                            let mut multi_buffer =
                                                MultiBuffer::singleton(buffer.clone(), cx);

                                            multi_buffer
                                                .set_title(t("REPL Output").to_string(), cx);
                                            multi_buffer
                                        });

                                        Editor::for_multibuffer(multibuffer, None, window, cx)
                                    }));
                                    workspace
                                        .update(cx, |workspace, cx| {
                                            workspace.add_item_to_active_pane(
                                                editor, None, true, window, cx,
                                            );
                                        })
                                        .ok();
                                }
                            }
                        }),
                    )
                })
                .into_any_element(),
        )
    }

    pub fn content(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        match self {
            Self::Plain { content, .. } => Some(content.clone().into_any_element()),
            Self::Markdown { content, .. } => Some(content.clone().into_any_element()),
            Self::Stream { content, .. } => Some(content.clone().into_any_element()),
            Self::Image { content, .. } => Some(content.clone().into_any_element()),
            Self::Svg {
                content, instead, ..
            } => {
                let view = content.read(cx);
                if let Some(picture) = view.picture() {
                    return Some(picture.clone().into_any_element());
                }
                let gives_way = view.gives_way();
                let instead = instead.as_ref().filter(|_| gives_way);
                Some(
                    v_flex()
                        .child(content.clone())
                        .children(instead.and_then(|output| output.content(window, cx)))
                        .into_any_element(),
                )
            }
            Self::Message(message) => Some(div().child(message.clone()).into_any_element()),
            Self::Table { content, .. } => Some(content.clone().into_any_element()),
            Self::Json { content, .. } => Some(content.clone().into_any_element()),
            Self::ErrorOutput(error_view) => error_view.render(window, cx),
            Self::ClearOutputWaitMarker => None,
            Self::Noted { note, output } => Some(
                v_flex()
                    .child(
                        div()
                            .text_color(cx.theme().colors().text_muted)
                            .child(note.clone()),
                    )
                    .children(output.content(window, cx))
                    .into_any_element(),
            ),
            Self::NotShown => None,
        }
    }

    pub fn render(
        &self,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<ExecutionView>,
    ) -> impl IntoElement + use<> {
        let max_width =
            plain::max_width_for_columns(ReplSettings::get_global(cx).max_columns, window, cx);
        let content = self.content(window, cx);

        let needs_horizontal_scroll = matches!(self, Self::Table { .. });

        h_flex()
            .id("output-content")
            .w_full()
            .when_else(
                needs_horizontal_scroll,
                |this| this.overflow_x_scroll(),
                |this| this.overflow_x_hidden(),
            )
            .items_start()
            .child(
                div()
                    .when(!needs_horizontal_scroll, |el| {
                        el.flex_1().w_full().overflow_x_hidden()
                    })
                    .when_some(max_width, |el, max_width| el.max_w(max_width))
                    .children(content),
            )
            .children(self.render_controls(workspace, window, cx))
    }

    /// The buttons that copy an output and open it in a buffer.
    pub(crate) fn render_controls<T: 'static>(
        &self,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Option<AnyElement> {
        match self {
            Self::Plain { content, .. } => {
                Self::render_output_controls(content.clone(), workspace, window, cx)
            }
            Self::Markdown { content, .. } => {
                Self::render_output_controls(content.clone(), workspace, window, cx)
            }
            Self::Stream { content, .. } => {
                Self::render_output_controls(content.clone(), workspace, window, cx)
            }
            Self::Image { content, .. } => {
                Self::render_output_controls(content.clone(), workspace, window, cx)
            }
            Self::Svg {
                content, instead, ..
            } => {
                let view = content.read(cx);
                if let Some(picture) = view.picture().cloned() {
                    return Self::render_output_controls(picture, workspace, window, cx);
                }
                let instead = instead.as_ref().filter(|_| view.gives_way())?;
                instead.render_controls(workspace, window, cx)
            }
            Self::Json { content, .. } => {
                Self::render_output_controls(content.clone(), workspace, window, cx)
            }
            Self::ErrorOutput(err) => Some(
                h_flex()
                    .pl_1()
                    .child(
                        // The text is put together when it is asked for, not on every frame.
                        CopyButton::new("copy-full-error", "")
                            .tooltip_label(t("Copy Full Error"))
                            .custom_on_click({
                                let error = err.clone();
                                move |_, cx| {
                                    cx.stop_propagation();
                                    let full_error = error.whole_text(cx);
                                    cx.write_to_clipboard(ClipboardItem::new_string(full_error));
                                }
                            }),
                    )
                    .child(
                        IconButton::new(
                            ElementId::Name("open-full-error-in-buffer-traceback".into()),
                            IconName::FileTextOutlined,
                        )
                        .style(ButtonStyle::Transparent)
                        .tooltip(Tooltip::text(t("Open Full Error in Buffer")))
                        .on_click({
                            let error = err.clone();
                            move |_, window, cx| {
                                if let Some(workspace) = workspace.upgrade() {
                                    let full_error = error.whole_text(cx);
                                    let buffer = cx.new(|cx| {
                                        let mut buffer = Buffer::local(full_error, cx)
                                            .with_language(language::PLAIN_TEXT.clone(), cx);
                                        buffer.set_capability(language::Capability::ReadOnly, cx);
                                        buffer
                                    });
                                    let editor = Box::new(cx.new(|cx| {
                                        let multibuffer = cx.new(|cx| {
                                            let mut multi_buffer =
                                                MultiBuffer::singleton(buffer.clone(), cx);
                                            multi_buffer.set_title(t("Full Error").to_string(), cx);
                                            multi_buffer
                                        });
                                        Editor::for_multibuffer(multibuffer, None, window, cx)
                                    }));
                                    workspace.update(cx, |workspace, cx| {
                                        workspace.add_item_to_active_pane(
                                            editor, None, true, window, cx,
                                        );
                                    });
                                }
                            }
                        }),
                    )
                    .into_any_element(),
            ),
            Self::Message(_) => None,
            Self::Table { content, .. } => {
                Self::render_output_controls(content.clone(), workspace, window, cx)
            }
            Self::ClearOutputWaitMarker => None,
            Self::Noted { output, .. } => output.render_controls(workspace, window, cx),
            Self::NotShown => None,
        }
    }

    /// What is on screen of an output, as text.
    #[cfg(test)]
    pub(crate) fn shown(&self, cx: &App) -> String {
        match self {
            Output::Plain { content, .. } | Output::Stream { content } => {
                content.read(cx).full_text().trim_end().to_string()
            }
            Output::Message(message) => message.clone(),
            Output::Noted { note, output } => format!("{note}\n{}", output.shown(cx)),
            Output::NotShown => "not shown".to_string(),
            Output::Svg {
                content, instead, ..
            } if content.read(cx).picture().is_none() => {
                let view = content.read(cx);
                let instead = instead.as_ref().filter(|_| view.gives_way());
                iter::once(view.shown())
                    .chain(instead.map(|output| output.shown(cx)))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => "an output without text".to_string(),
        }
    }

    /// Whether this shows what a stream printed, to which more can be added.
    pub(crate) fn is_stream(&self) -> bool {
        match self {
            Output::Stream { .. } => true,
            Output::Noted { output, .. } => output.is_stream(),
            _ => false,
        }
    }

    /// Says above what a stream printed that its beginning is no longer kept.
    pub(crate) fn note_dropped_beginning(&mut self) {
        let dropped = SharedString::from(translate(BEGINNING_DROPPED));
        match self {
            Output::Noted { note, .. } => *note = dropped,
            output => {
                let stream = std::mem::replace(output, Output::NotShown);
                *output = Output::Noted {
                    note: dropped,
                    output: Box::new(stream),
                };
            }
        }
    }

    /// The terminal that an output draws its text in.
    pub(crate) fn terminal(&self) -> Option<&Entity<TerminalOutput>> {
        match self {
            Output::Plain { content, .. } | Output::Stream { content } => Some(content),
            Output::ErrorOutput(error) => Some(&error.traceback),
            Output::Noted { output, .. } => output.terminal(),
            Output::Svg { instead, .. } => instead.as_ref()?.terminal(),
            _ => None,
        }
    }

    /// Draws the SVG that waits in an output of a notebook's file, if there is one.
    pub(crate) fn draw_svg(&self, cx: &mut App) {
        match self {
            Output::Svg { content, .. } => content.update(cx, |view, cx| view.draw(cx)),
            Output::Noted { output, .. } => output.draw_svg(cx),
            _ => {}
        }
    }

    pub fn display_id(&self) -> Option<String> {
        match self {
            Output::Plain { display_id, .. } => display_id.clone(),
            Output::Stream { .. } => None,
            Output::Image { display_id, .. } => display_id.clone(),
            Output::Svg { display_id, .. } => display_id.clone(),
            Output::ErrorOutput(_) => None,
            Output::Message(_) => None,
            Output::Table { display_id, .. } => display_id.clone(),
            Output::Markdown { display_id, .. } => display_id.clone(),
            Output::Json { display_id, .. } => display_id.clone(),
            Output::ClearOutputWaitMarker => None,
            Output::Noted { output, .. } => output.display_id(),
            Output::NotShown => None,
        }
    }

    /// Shows what a kernel sent: the richest representation, as it is.
    pub fn new(
        data: &MimeBundle,
        display_id: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        Self::build(data, display_id, &mut OutputLimits::live(), window, cx)
            .unwrap_or_else(|_| Output::Message(t("This output is too large to show.").to_string()))
    }

    /// Shows the richest representation. Of an output from a file, that is the
    /// richest one within the limits, under a line that says so if it is not the
    /// richest of all.
    pub(crate) fn build(
        data: &MimeBundle,
        display_id: Option<String>,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        let representations = Self::representations(data, limits);
        if representations.is_empty() {
            limits.take_drawn(COST_OF_OUTPUT)?;
            return Ok(Output::Message(t("Unsupported media type").to_string()));
        }
        Self::richest_of(&representations, display_id, limits, window, cx)
    }

    /// The forms of an output that may be shown, the richest one first.
    fn representations<'a>(data: &'a MimeBundle, limits: &OutputLimits) -> Vec<&'a MimeType> {
        let is_svg = |representation: &MimeType| matches!(representation, MimeType::Svg(_));
        let mut representations: Vec<_> = data
            .content
            .iter()
            .filter(|representation| rank_mime_type(representation) > 0)
            .collect();
        representations.sort_by_key(|representation| {
            let rank = Reverse(rank_mime_type(representation));
            (rank, is_svg(representation))
        });
        if limits.is_from_file() {
            // An SVG in a file is only drawn when someone asks for it, which they
            // need not do for a picture that is there in another form.
            let has_other_picture = representations
                .iter()
                .any(|found| matches!(found, MimeType::Png(_) | MimeType::Jpeg(_)));
            if has_other_picture {
                representations.retain(|representation| !is_svg(representation));
            }
        } else if !representations.first().is_some_and(|first| is_svg(first)) {
            // What a kernel sends is shown in its richest form, whatever it takes.
            // An SVG is the exception, and needs a form to give way to.
            representations.truncate(1);
        }
        representations
    }

    fn richest_of(
        representations: &[&MimeType],
        display_id: Option<String>,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        let mut refusal = Refusal::TooLarge;
        let mut rest = representations;
        while let Some((representation, poorer)) = rest.split_first() {
            let is_richest = rest.len() == representations.len();
            rest = poorer;
            let display_id = display_id.clone();
            let shown = if let MimeType::Svg(text) = representation {
                Self::svg(text, poorer, display_id, limits, window, cx)
            } else {
                Self::represent(representation, display_id, limits, window, cx)
            };
            match shown {
                Ok(output) if is_richest => return Ok(output),
                Ok(output) => return output.noted(translate(RICHER_FORM_NOT_SHOWN), limits),
                Err(Refusal::CellFull) => refusal = Refusal::CellFull,
                Err(Refusal::TooLarge) => {}
            }
        }
        Err(refusal)
    }

    /// An SVG, which one of the `poorer` forms stands in for while it is not drawn.
    fn svg(
        text: &str,
        poorer: &[&MimeType],
        display_id: Option<String>,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        // The row with the button.
        limits.take_drawn(COST_OF_ERROR)?;
        let instead = match Self::richest_of(poorer, None, limits, window, cx) {
            Ok(output) => Some(Box::new(output)),
            Err(Refusal::TooLarge) => None,
            Err(Refusal::CellFull) => return Err(Refusal::CellFull),
        };
        let content = if limits.is_from_file() {
            cx.new(|_| SvgView::stored(text))
        } else {
            cx.new(|cx| SvgView::live(text, cx))
        };
        Ok(Output::Svg {
            content,
            instead,
            display_id,
        })
    }

    /// Puts a line above an output from a file that says what of it is missing.
    fn noted(
        self,
        note: impl Into<SharedString>,
        limits: &mut OutputLimits,
    ) -> Result<Self, Refusal> {
        limits.take_drawn(COST_OF_OUTPUT)?;
        Ok(Output::Noted {
            note: note.into(),
            output: Box::new(self),
        })
    }

    fn represent(
        representation: &MimeType,
        display_id: Option<String>,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        match representation {
            MimeType::Json(value) => {
                let (lines, first_lines, text_length) = JsonView::measure(value);
                let most_entries = limits.take_json(lines, first_lines, text_length)?;
                Ok(match JsonView::from_value(value.clone()) {
                    Ok(json_view) => Output::Json {
                        content: cx.new(|_| json_view.limited_to(most_entries)),
                        display_id,
                    },
                    Err(_) => Output::Message(t("Failed to parse JSON").to_string()),
                })
            }
            MimeType::Plain(text) => {
                Self::text(text, limits, window, cx, |content| Output::Plain {
                    content,
                    display_id,
                })
            }
            MimeType::Markdown(text) => match limits.markdown(text) {
                Ok(data_images) => Ok(Output::Markdown {
                    content: cx.new(|cx| MarkdownView::from(text.clone(), data_images, cx)),
                    display_id,
                }),
                // The text itself says more than the plain one that comes with it,
                // which is often only the name of a Python class.
                Err(_) => {
                    let as_written =
                        Self::text(text, limits, window, cx, |content| Output::Plain {
                            content,
                            display_id,
                        })?;
                    if limits.is_from_file() {
                        as_written.noted(translate(RICHER_FORM_NOT_SHOWN), limits)
                    } else {
                        Ok(as_written)
                    }
                }
            },
            MimeType::Png(data) | MimeType::Jpeg(data) => {
                Self::picture(data, display_id, limits, cx)
            }
            MimeType::DataTable(data) => {
                if limits.is_from_file() {
                    let cost = TableView::cost(data, limits)?;
                    limits.take_drawn(cost)?;
                }
                Ok(Output::Table {
                    content: cx.new(|cx| TableView::new(data, window, cx)),
                    display_id,
                })
            }
            MimeType::Html(html) => {
                if limits.is_from_file() && !can_convert_html(html) {
                    return Err(Refusal::TooLarge);
                }
                let Ok((markdown, is_cut)) = html::convert(html) else {
                    return Self::text(html, limits, window, cx, |content| Output::Plain {
                        content,
                        display_id,
                    });
                };
                // What the converter left out would be missing without a word.
                if limits.is_from_file() && is_cut {
                    return Err(Refusal::TooLarge);
                }
                match limits.markdown(&markdown) {
                    Ok(data_images) => Ok(Output::Markdown {
                        content: cx.new(|cx| MarkdownView::from(markdown, data_images, cx)),
                        display_id,
                    }),
                    Err(NotMarkdown::Refused(refusal)) => Err(refusal),
                    Err(NotMarkdown::Unsafe) if limits.is_from_file() => Err(Refusal::TooLarge),
                    Err(NotMarkdown::Unsafe) => {
                        Self::text(&markdown, limits, window, cx, |content| Output::Plain {
                            content,
                            display_id,
                        })
                    }
                }
            }
            _ => Err(Refusal::TooLarge),
        }
    }

    fn picture(
        data: &str,
        display_id: Option<String>,
        limits: &mut OutputLimits,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        limits.check_drawn(COST_OF_OUTPUT)?;
        let output = match ImageView::from(data, limits) {
            Ok(Some(view)) => Output::Image {
                content: view.into_entity(cx),
                display_id,
            },
            Ok(None) => return Err(Refusal::TooLarge),
            Err(error) => Output::Message(tr!("Failed to load image: {error}", error)),
        };
        limits.take_drawn(COST_OF_OUTPUT)?;
        Ok(output)
    }

    /// Text in a terminal. Of text from a file that is too long, the end is shown
    /// under a line that says so: the last lines of a log are its result.
    fn text(
        text: &str,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
        output: impl FnOnce(Entity<TerminalOutput>) -> Self,
    ) -> Result<Self, Refusal> {
        let whole_text = text;
        let (text, is_cut) = if limits.is_from_file() {
            end_of_text(text)
        } else {
            (text, false)
        };
        let mut terminal = TerminalOutput::build(text, limits, window, cx)?;
        if limits.keeps_text {
            terminal.keep(whole_text);
        }
        let output = output(cx.new(|_| terminal));
        if is_cut {
            output.noted(translate(BEGINNING_LEFT_OUT), limits)
        } else {
            Ok(output)
        }
    }

    /// What a stream printed.
    pub(crate) fn stream(
        text: &str,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        Self::text(text, limits, window, cx, |content| Output::Stream {
            content,
        })
    }

    /// An error with its traceback. Each of its texts is shown as far as text is.
    pub(crate) fn error(
        ename: &str,
        evalue: &str,
        traceback: &str,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self, Refusal> {
        let ((ename, is_name_cut), (evalue, is_value_cut)) = if limits.is_from_file() {
            (end_of_text(ename), end_of_text(evalue))
        } else {
            ((ename, false), (evalue, false))
        };
        limits.take_drawn(COST_OF_ERROR + cost_of_text(ename.len() + evalue.len()))?;
        let error = Self::text(traceback, limits, window, cx, |traceback| {
            Output::ErrorOutput(ErrorView {
                ename: ename.to_string(),
                evalue: evalue.to_string(),
                traceback,
            })
        })?;
        match error {
            Output::ErrorOutput(_) if is_name_cut || is_value_cut => {
                error.noted(translate(BEGINNING_LEFT_OUT), limits)
            }
            error => Ok(error),
        }
    }

    /// The outputs of one cell of a notebook's file, in the room that one cell has
    /// to draw. `build` shows one of them.
    pub(crate) fn of_cell<'a, T: 'a>(
        outputs: &'a [T],
        limits: &mut OutputLimits,
        mut build: impl FnMut(&'a T, &mut OutputLimits) -> Result<Self, Refusal>,
    ) -> Vec<Self> {
        limits.start_cell();
        let mut shown = Vec::with_capacity(outputs.len());
        for (index, output) in outputs.iter().enumerate() {
            match build(output, limits) {
                Ok(output) => shown.push(output),
                Err(Refusal::TooLarge) if limits.take_drawn(COST_OF_OUTPUT).is_ok() => {
                    shown.push(Output::Message(translate(TOO_LARGE).to_string()));
                }
                Err(_) => {
                    let not_shown = outputs.len() - index;
                    shown.push(Output::Message(outputs_not_shown(not_shown)));
                    shown.extend(iter::repeat_with(|| Output::NotShown).take(not_shown - 1));
                    break;
                }
            }
        }
        shown
    }
}

#[derive(Default, Clone, Debug)]
pub enum ExecutionStatus {
    #[default]
    Unknown,
    ConnectingToKernel,
    Queued,
    Executing,
    Finished,
    ShuttingDown,
    Shutdown,
    KernelErrored(Message),
    Restarting,
}

pub struct ExecutionViewFinishedEmpty;
pub struct ExecutionViewFinishedSmall(pub String);

pub struct InputReplyEvent {
    pub value: String,
    pub parent_message: JupyterMessage,
}

struct PendingInput {
    prompt: String,
    password: bool,
    editor: Entity<Editor>,
    parent_message: JupyterMessage,
}

/// An ExecutionView shows the outputs of an execution.
/// It can hold zero or more outputs, which the user
/// sees as "the output" for a single execution.
pub struct ExecutionView {
    #[allow(unused)]
    workspace: WeakEntity<Workspace>,
    pub outputs: Vec<Output>,
    pub status: ExecutionStatus,
    pending_input: Option<PendingInput>,
}

impl EventEmitter<ExecutionViewFinishedEmpty> for ExecutionView {}
impl EventEmitter<ExecutionViewFinishedSmall> for ExecutionView {}
impl EventEmitter<InputReplyEvent> for ExecutionView {}

impl ExecutionView {
    pub fn new(
        status: ExecutionStatus,
        workspace: WeakEntity<Workspace>,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            workspace,
            outputs: Default::default(),
            status,
            pending_input: None,
        }
    }

    fn submit_input(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pending_input) = self.pending_input.take() {
            let value = pending_input.editor.read(cx).text(cx);

            let display_text = if pending_input.password {
                format!("{}{}", pending_input.prompt, "*".repeat(value.len()))
            } else {
                format!("{}{}", pending_input.prompt, value)
            };
            self.outputs.push(Output::Message(display_text));

            cx.emit(InputReplyEvent {
                value,
                parent_message: pending_input.parent_message,
            });
            cx.notify();
        }
    }

    /// Handle an InputRequest message, storing the full message for replying
    pub fn handle_input_request(
        &mut self,
        message: &JupyterMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let JupyterMessageContent::InputRequest(input_request) = &message.content {
            let prompt = input_request.prompt.clone();
            let password = input_request.password;

            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_translated_placeholder_text(
                    mark("Type here and press Enter"),
                    window,
                    cx,
                );
                if password {
                    editor.set_masked(true, cx);
                }
                editor
            });

            self.pending_input = Some(PendingInput {
                prompt,
                password,
                editor,
                parent_message: message.clone(),
            });
            cx.notify();
        }
    }

    /// Accept a Jupyter message belonging to this execution
    pub fn push_message(
        &mut self,
        message: &JupyterMessageContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let output: Output = match message {
            JupyterMessageContent::ExecuteResult(result) => Output::new(
                &result.data,
                result.transient.as_ref().and_then(|t| t.display_id.clone()),
                window,
                cx,
            ),
            JupyterMessageContent::DisplayData(result) => Output::new(
                &result.data,
                result.transient.as_ref().and_then(|t| t.display_id.clone()),
                window,
                cx,
            ),
            JupyterMessageContent::StreamContent(result) => {
                // Previous stream data will combine together, handling colors, carriage returns, etc
                if let Some(new_terminal) = self.apply_terminal_text(&result.text, window, cx) {
                    new_terminal
                } else {
                    return;
                }
            }
            JupyterMessageContent::ErrorOutput(result) => {
                let terminal = cx.new(|cx| {
                    let traceback = result.traceback.join("\n");
                    TerminalOutput::from(&traceback, &OutputLimits::live(), window, cx)
                });

                Output::ErrorOutput(ErrorView {
                    ename: result.ename.clone(),
                    evalue: result.evalue.clone(),
                    traceback: terminal,
                })
            }
            JupyterMessageContent::ExecuteReply(reply) => {
                for payload in reply.payload.iter() {
                    if let runtimelib::Payload::Page { data, .. } = payload {
                        let output = Output::new(data, None, window, cx);
                        self.outputs.push(output);
                    }
                }
                cx.notify();
                return;
            }
            JupyterMessageContent::ClearOutput(options) => {
                if !options.wait {
                    self.outputs.clear();
                    cx.notify();
                    return;
                }

                // Create a marker to clear the output after we get in a new output
                Output::ClearOutputWaitMarker
            }
            JupyterMessageContent::InputRequest(_) => {
                // InputRequest is handled by handle_input_request which needs the full message
                return;
            }
            JupyterMessageContent::Status(status) => {
                match status.execution_state {
                    ExecutionState::Busy => {
                        self.status = ExecutionStatus::Executing;
                    }
                    ExecutionState::Idle => {
                        self.status = ExecutionStatus::Finished;
                        self.pending_input = None;
                        if self.outputs.is_empty() {
                            cx.emit(ExecutionViewFinishedEmpty);
                        } else if ReplSettings::get_global(cx).inline_output {
                            if let Some(small_text) = self.get_small_inline_output(cx) {
                                cx.emit(ExecutionViewFinishedSmall(small_text));
                            }
                        }
                    }
                    ExecutionState::Unknown => self.status = ExecutionStatus::Unknown,
                    ExecutionState::Starting => self.status = ExecutionStatus::ConnectingToKernel,
                    ExecutionState::Restarting => self.status = ExecutionStatus::Restarting,
                    ExecutionState::Terminating => self.status = ExecutionStatus::ShuttingDown,
                    ExecutionState::AutoRestarting => self.status = ExecutionStatus::Restarting,
                    ExecutionState::Dead => self.status = ExecutionStatus::Shutdown,
                    ExecutionState::Other(_) => self.status = ExecutionStatus::Unknown,
                }
                cx.notify();
                return;
            }
            _msg => {
                return;
            }
        };

        // Check for a clear output marker as the previous output, so we can clear it out
        if let Some(output) = self.outputs.last()
            && let Output::ClearOutputWaitMarker = output
        {
            self.outputs.clear();
        }

        self.outputs.push(output);

        cx.notify();
    }

    pub fn update_display_data(
        &mut self,
        data: &MimeBundle,
        display_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut any = false;

        self.outputs.iter_mut().for_each(|output| {
            if let Some(other_display_id) = output.display_id().as_ref()
                && other_display_id == display_id
            {
                *output = Output::new(data, Some(display_id.to_owned()), window, cx);
                any = true;
            }
        });

        if any {
            cx.notify();
        }
    }

    /// Check if the output is a single small plain text that can be shown inline.
    /// Returns the text if it's suitable for inline display (single line, short enough).
    fn get_small_inline_output(&self, cx: &App) -> Option<String> {
        // Only consider single outputs
        if self.outputs.len() != 1 {
            return None;
        }

        let output = self.outputs.first()?;

        // Only Plain outputs can be inlined
        let content = match output {
            Output::Plain { content, .. } => content,
            _ => return None,
        };

        let text = content.read(cx).full_text();
        let trimmed = text.trim();

        let max_length = ReplSettings::get_global(cx).inline_output_max_length;

        // Must be a single line and within the configured max length
        if trimmed.contains('\n') || trimmed.len() > max_length {
            return None;
        }

        Some(trimmed.to_string())
    }

    fn apply_terminal_text(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Output> {
        if let Some(last_output) = self.outputs.last_mut()
            && let Output::Stream {
                content: last_stream,
            } = last_output
        {
            // Don't need to add a new output, we already have a terminal output
            // and can just update the most recent terminal output
            last_stream.update(cx, |last_stream, cx| {
                last_stream.append_text(text, cx);
                cx.notify();
            });
            return None;
        }

        Some(Output::Stream {
            content: cx.new(|cx| TerminalOutput::from(text, &OutputLimits::live(), window, cx)),
        })
    }
}

impl ExecutionView {
    #[cfg(test)]
    fn output_as_stream_text(&self, cx: &App) -> Option<String> {
        self.outputs.iter().find_map(|output| {
            if let Output::Stream { content } = output {
                Some(content.read(cx).full_text())
            } else {
                None
            }
        })
    }
}

impl Render for ExecutionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = match &self.status {
            ExecutionStatus::ConnectingToKernel => Label::new(t("Connecting to kernel..."))
                .color(Color::Muted)
                .into_any_element(),
            ExecutionStatus::Executing => h_flex()
                .gap_2()
                .child(
                    Icon::new(IconName::ArrowCircle)
                        .size(IconSize::Small)
                        .color(Color::Muted)
                        .with_rotate_animation(3),
                )
                .child(Label::new(t("Executing...")).color(Color::Muted))
                .into_any_element(),
            ExecutionStatus::Finished => Icon::new(IconName::Check)
                .size(IconSize::Small)
                .into_any_element(),
            ExecutionStatus::Unknown => Label::new(t("Unknown status"))
                .color(Color::Muted)
                .into_any_element(),
            ExecutionStatus::ShuttingDown => Label::new(t("Kernel shutting down..."))
                .color(Color::Muted)
                .into_any_element(),
            ExecutionStatus::Restarting => Label::new(t("Kernel restarting..."))
                .color(Color::Muted)
                .into_any_element(),
            ExecutionStatus::Shutdown => Label::new(t("Kernel shutdown"))
                .color(Color::Muted)
                .into_any_element(),
            ExecutionStatus::Queued => Label::new(t("Queued..."))
                .color(Color::Muted)
                .into_any_element(),
            ExecutionStatus::KernelErrored(error) => {
                Label::new(tr!("Kernel error: {error}", error))
                    .color(Color::Error)
                    .into_any_element()
            }
        };

        let pending_input_element = self.pending_input.as_ref().map(|pending_input| {
            let prompt_label = if pending_input.prompt.is_empty() {
                t("Input:").to_string()
            } else {
                pending_input.prompt.clone()
            };

            div()
                .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                    this.submit_input(window, cx);
                }))
                .w_full()
                .child(
                    v_flex()
                        .gap_1()
                        .child(Label::new(prompt_label).color(Color::Muted))
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .border_1()
                                .border_color(cx.theme().colors().border)
                                .rounded_md()
                                .child(pending_input.editor.clone()),
                        ),
                )
        });

        if self.outputs.is_empty() && pending_input_element.is_none() {
            return v_flex()
                .min_h(window.line_height())
                .justify_center()
                .child(status)
                .into_any_element();
        }

        div()
            .w_full()
            .children(
                self.outputs
                    .iter()
                    .map(|output| output.render(self.workspace.clone(), window, cx)),
            )
            .children(pending_input_element)
            .children(match self.status {
                ExecutionStatus::Executing => vec![status],
                ExecutionStatus::Queued => vec![status],
                _ => vec![],
            })
            .into_any_element()
    }
}

/// Tables as pandas writes them into a notebook.
#[cfg(test)]
pub(crate) mod test_tables {
    use std::fmt::Write as _;

    /// What a notebook shows for a `DataFrame`.
    pub(crate) fn data_frame(rows: usize, columns: usize) -> String {
        let mut html = "<div>\n<style scoped>\n    .dataframe tbody tr th:only-of-type {\n        \
            vertical-align: middle;\n    }\n\n    .dataframe tbody tr th {\n        \
            vertical-align: top;\n    }\n\n    .dataframe thead th {\n        \
            text-align: right;\n    }\n</style>\n<table border=\"1\" class=\"dataframe\">\n  \
            <thead>\n    <tr style=\"text-align: right;\">\n      <th></th>\n"
            .to_string();
        for column in 0..columns {
            writeln!(html, "      <th>{column}</th>").unwrap();
        }
        html.push_str("    </tr>\n  </thead>\n  <tbody>\n");
        for row in 0..rows {
            writeln!(html, "    <tr>\n      <th>{row}</th>").unwrap();
            for column in 0..columns {
                writeln!(
                    html,
                    "      <td>{}.{:06}</td>",
                    row % 3,
                    row * 7919 + column * 104_729
                )
                .unwrap();
            }
            html.push_str("    </tr>\n");
        }
        write!(
            html,
            "  </tbody>\n</table>\n<p>{rows} rows × {columns} columns</p>\n</div>"
        )
        .unwrap();
        html
    }

    /// What a notebook shows for `DataFrame.style.background_gradient()`.
    pub(crate) fn styled_data_frame(rows: usize, columns: usize) -> String {
        let mut html = "<style type=\"text/css\">\n".to_string();
        for row in 0..rows {
            for column in 0..columns {
                writeln!(
                    html,
                    "#T_5f2c1_row{row}_col{column} {{\n  background-color: #{:06x};\n  \
                        color: #f1f1f1;\n}}",
                    row * 65_793 + column * 2_571
                )
                .unwrap();
            }
        }
        html.push_str(
            "</style>\n<table id=\"T_5f2c1\">\n  <thead>\n    <tr>\n      \
                <th class=\"blank level0\" >&nbsp;</th>\n",
        );
        for column in 0..columns {
            writeln!(
                html,
                "      <th id=\"T_5f2c1_level0_col{column}\" class=\"col_heading level0 \
                    col{column}\" >{column}</th>"
            )
            .unwrap();
        }
        html.push_str("    </tr>\n  </thead>\n  <tbody>\n");
        for row in 0..rows {
            writeln!(
                html,
                "    <tr>\n      <th id=\"T_5f2c1_level0_row{row}\" class=\"row_heading level0 \
                    row{row}\" >{row}</th>"
            )
            .unwrap();
            for column in 0..columns {
                writeln!(
                    html,
                    "      <td id=\"T_5f2c1_row{row}_col{column}\" class=\"data row{row} \
                        col{column}\" >{}.{:06}</td>",
                    row % 3,
                    row * 7919 + column * 104_729
                )
                .unwrap();
            }
            html.push_str("    </tr>\n");
        }
        html.push_str("  </tbody>\n</table>\n");
        html
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use runtimelib::{
        ClearOutput, ErrorOutput, ExecutionState, InputRequest, JupyterMessage,
        JupyterMessageContent, MimeType, Status, Stdio, StreamContent,
    };
    use settings::SettingsStore;
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn test_rank_mime_type_ordering() {
        let data_table = MimeType::DataTable(Box::default());
        let html = MimeType::Html(String::new());
        let json = MimeType::Json(serde_json::json!({}));
        let png = MimeType::Png(String::new());
        let jpeg = MimeType::Jpeg(String::new());
        let markdown = MimeType::Markdown(String::new());
        let plain = MimeType::Plain(String::new());

        assert_eq!(rank_mime_type(&data_table), 7);
        assert_eq!(rank_mime_type(&html), 6);
        assert_eq!(rank_mime_type(&json), 5);
        assert_eq!(rank_mime_type(&png), 4);
        assert_eq!(rank_mime_type(&jpeg), 3);
        assert_eq!(rank_mime_type(&markdown), 2);
        assert_eq!(rank_mime_type(&plain), 1);

        assert!(rank_mime_type(&data_table) > rank_mime_type(&html));
        assert!(rank_mime_type(&html) > rank_mime_type(&json));
        assert!(rank_mime_type(&json) > rank_mime_type(&png));
        assert!(rank_mime_type(&png) > rank_mime_type(&jpeg));
        assert!(rank_mime_type(&jpeg) > rank_mime_type(&markdown));
        // An SVG is drawn where no raster form of it was sent with it.
        let svg = MimeType::Svg(String::new());
        assert!(rank_mime_type(&svg) < rank_mime_type(&png));
        assert!(rank_mime_type(&svg) > rank_mime_type(&markdown));
        assert!(rank_mime_type(&markdown) > rank_mime_type(&plain));
    }

    #[test]
    fn test_rank_mime_type_unsupported_returns_zero() {
        let latex = MimeType::Latex(String::new());

        assert_eq!(rank_mime_type(&latex), 0);
    }

    async fn init_test(
        cx: &mut TestAppContext,
    ) -> (gpui::VisualTestContext, WeakEntity<workspace::Workspace>) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = project::FakeFs::new(cx.background_executor.clone());
        let project = project::Project::test(fs, [] as [&Path; 0], cx).await;
        let window =
            cx.add_window(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |mw, _| mw.workspace().clone())
            .unwrap();
        let weak_workspace = workspace.downgrade();
        let visual_cx = gpui::VisualTestContext::from_window(window.into(), cx);
        (visual_cx, weak_workspace)
    }

    fn create_execution_view(
        cx: &mut gpui::VisualTestContext,
        weak_workspace: WeakEntity<workspace::Workspace>,
    ) -> Entity<ExecutionView> {
        cx.update(|_window, cx| {
            cx.new(|cx| ExecutionView::new(ExecutionStatus::Queued, weak_workspace, cx))
        })
    }

    fn data_table(columns: usize, rows: usize) -> MimeType {
        let fields = vec![serde_json::json!({ "name": "a", "type": "string" }); columns];
        let rows = vec![serde_json::json!({}); rows];
        let table = serde_json::json!({ "schema": { "fields": fields }, "data": rows });
        MimeType::DataTable(Box::new(serde_json::from_value(table).expect("a table")))
    }

    /// What is too much for a cell of a file is still what the user asked a kernel
    /// for, here as in a notebook.
    #[gpui::test]
    async fn test_what_a_kernel_sends_is_built_whatever_its_size(cx: &mut TestAppContext) {
        let (mut cx, _workspace) = init_test(cx).await;
        let long_text = "a line of the log\n".repeat(60_000) + "the result";
        let large = [
            MimeType::Markdown("- item\n".repeat(3000)),
            MimeType::Html("<br>".repeat(9000)),
            MimeType::Html(test_tables::data_frame(300, 20)),
            MimeType::Json(serde_json::json!({ "text": "x".repeat(2_000_000) })),
            data_table(200, 200),
            MimeType::Plain(long_text),
        ];

        cx.update(|window, cx| {
            for representation in large {
                let mut bundle = MimeBundle::default();
                bundle.content.push(representation.clone());
                bundle.content.push(MimeType::Plain("in short".to_string()));

                let from_file =
                    Output::build(&bundle, None, &mut OutputLimits::from_file(), window, cx);
                assert!(
                    matches!(from_file, Ok(Output::Noted { .. })),
                    "a file's {representation:?} is limited"
                );

                for mut limits in [OutputLimits::live(), OutputLimits::live_in_notebook()] {
                    let output = Output::build(&bundle, None, &mut limits, window, cx);
                    let is_whole = match (&representation, output) {
                        (
                            MimeType::Markdown(_) | MimeType::Html(_),
                            Ok(Output::Markdown { .. }),
                        )
                        | (MimeType::Json(_), Ok(Output::Json { .. }))
                        | (MimeType::DataTable(_), Ok(Output::Table { .. })) => true,
                        (MimeType::Plain(_), Ok(Output::Plain { content, .. })) => {
                            content.read(cx).full_text().ends_with("the result\n")
                        }
                        _ => false,
                    };
                    assert!(is_whole, "a kernel's {representation:?} is not limited");
                }
            }

            // The crash guard is for both: too deep to draw, so shown as written.
            let mut bundle = MimeBundle::default();
            bundle
                .content
                .push(MimeType::Markdown(">".repeat(5000) + " x"));
            let output = Output::new(&bundle, None, window, cx);
            let Output::Plain { content, .. } = output else {
                panic!("deep Markdown from a kernel is text");
            };
            assert!(content.read(cx).full_text().starts_with(">>>>"));
        });
    }

    #[gpui::test]
    async fn test_errors_from_a_file_are_drawn_within_the_budget_of_a_cell(
        cx: &mut TestAppContext,
    ) {
        let (mut cx, _workspace) = init_test(cx).await;
        let (from_file, from_kernel) = cx.update(|window, cx| {
            let mut errors = |limits: &mut OutputLimits| {
                (0..1000)
                    .take_while(|_| {
                        Output::error("NameError", "x", "line one", limits, window, cx).is_ok()
                    })
                    .count()
            };
            (
                errors(&mut OutputLimits::from_file()),
                errors(&mut OutputLimits::live_in_notebook()),
            )
        });

        // The heading, and a terminal of one row with two words in it.
        assert_eq!(from_file, 48_000 / (36 + 12 + 5 + 2));
        assert_eq!(from_kernel, 1000);
    }

    #[gpui::test]
    async fn test_push_message_stream_content(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let message = JupyterMessageContent::StreamContent(StreamContent {
                    name: Stdio::Stdout,
                    text: "hello world\n".to_string(),
                });
                view.push_message(&message, window, cx);
            });
        });

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert_eq!(view.outputs.len(), 1);
            assert!(matches!(view.outputs[0], Output::Stream { .. }));
            let text = view.output_as_stream_text(cx);
            assert!(text.is_some());
            assert!(text.as_ref().is_some_and(|t| t.contains("hello world")));
        });
    }

    #[gpui::test]
    async fn test_push_message_stream_appends(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let message1 = JupyterMessageContent::StreamContent(StreamContent {
                    name: Stdio::Stdout,
                    text: "first ".to_string(),
                });
                let message2 = JupyterMessageContent::StreamContent(StreamContent {
                    name: Stdio::Stdout,
                    text: "second".to_string(),
                });
                view.push_message(&message1, window, cx);
                view.push_message(&message2, window, cx);
            });
        });

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert_eq!(
                view.outputs.len(),
                1,
                "consecutive streams should merge into one output"
            );
            let text = view.output_as_stream_text(cx);
            assert!(text.as_ref().is_some_and(|t| t.contains("first ")));
            assert!(text.as_ref().is_some_and(|t| t.contains("second")));
        });
    }

    #[gpui::test]
    async fn test_push_message_error_output(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let message = JupyterMessageContent::ErrorOutput(ErrorOutput {
                    ename: "NameError".to_string(),
                    evalue: "name 'x' is not defined".to_string(),
                    traceback: vec![
                        "Traceback (most recent call last):".to_string(),
                        "NameError: name 'x' is not defined".to_string(),
                    ],
                });
                view.push_message(&message, window, cx);
            });
        });

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert_eq!(view.outputs.len(), 1);
            match &view.outputs[0] {
                Output::ErrorOutput(error_view) => {
                    assert_eq!(error_view.ename, "NameError");
                    assert_eq!(error_view.evalue, "name 'x' is not defined");
                }
                other => panic!(
                    "expected ErrorOutput, got {:?}",
                    std::mem::discriminant(other)
                ),
            }
        });
    }

    #[gpui::test]
    async fn test_push_message_clear_output_immediate(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let stream = JupyterMessageContent::StreamContent(StreamContent {
                    name: Stdio::Stdout,
                    text: "some output\n".to_string(),
                });
                view.push_message(&stream, window, cx);
                assert_eq!(view.outputs.len(), 1);

                let clear = JupyterMessageContent::ClearOutput(ClearOutput { wait: false });
                view.push_message(&clear, window, cx);
                assert_eq!(
                    view.outputs.len(),
                    0,
                    "immediate clear should remove all outputs"
                );
            });
        });
    }

    #[gpui::test]
    async fn test_push_message_clear_output_deferred(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let stream = JupyterMessageContent::StreamContent(StreamContent {
                    name: Stdio::Stdout,
                    text: "old output\n".to_string(),
                });
                view.push_message(&stream, window, cx);
                assert_eq!(view.outputs.len(), 1);

                let clear = JupyterMessageContent::ClearOutput(ClearOutput { wait: true });
                view.push_message(&clear, window, cx);
                assert_eq!(view.outputs.len(), 2, "deferred clear adds a wait marker");
                assert!(matches!(view.outputs[1], Output::ClearOutputWaitMarker));

                let new_stream = JupyterMessageContent::StreamContent(StreamContent {
                    name: Stdio::Stdout,
                    text: "new output\n".to_string(),
                });
                view.push_message(&new_stream, window, cx);
                assert_eq!(
                    view.outputs.len(),
                    1,
                    "next output after wait marker should clear previous outputs"
                );
            });
        });
    }

    #[gpui::test]
    async fn test_push_message_status_transitions(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let busy = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Busy,
                });
                view.push_message(&busy, window, cx);
                assert!(matches!(view.status, ExecutionStatus::Executing));

                let idle = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Idle,
                });
                view.push_message(&idle, window, cx);
                assert!(matches!(view.status, ExecutionStatus::Finished));

                let starting = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Starting,
                });
                view.push_message(&starting, window, cx);
                assert!(matches!(view.status, ExecutionStatus::ConnectingToKernel));

                let dead = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Dead,
                });
                view.push_message(&dead, window, cx);
                assert!(matches!(view.status, ExecutionStatus::Shutdown));

                let restarting = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Restarting,
                });
                view.push_message(&restarting, window, cx);
                assert!(matches!(view.status, ExecutionStatus::Restarting));

                let terminating = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Terminating,
                });
                view.push_message(&terminating, window, cx);
                assert!(matches!(view.status, ExecutionStatus::ShuttingDown));
            });
        });
    }

    #[gpui::test]
    async fn test_push_message_status_idle_emits_finished_empty(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        let emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let emitted_clone = emitted.clone();

        cx.update(|_, cx| {
            cx.subscribe(
                &execution_view,
                move |_, _event: &ExecutionViewFinishedEmpty, _cx| {
                    emitted_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                },
            )
            .detach();
        });

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                assert!(view.outputs.is_empty());
                let idle = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Idle,
                });
                view.push_message(&idle, window, cx);
            });
        });

        assert!(
            emitted.load(std::sync::atomic::Ordering::SeqCst),
            "should emit ExecutionViewFinishedEmpty when idle with no outputs"
        );
    }

    #[gpui::test]
    async fn test_handle_input_request_creates_pending_input(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                assert!(view.pending_input.is_none());

                let message = JupyterMessage::new(
                    InputRequest {
                        prompt: "Enter name: ".to_string(),
                        password: false,
                    },
                    None,
                );
                view.handle_input_request(&message, window, cx);
            });
        });

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert!(view.pending_input.is_some());
            let pending = view.pending_input.as_ref().unwrap();
            assert_eq!(pending.prompt, "Enter name: ");
            assert!(!pending.password);
        });
    }

    #[gpui::test]
    async fn test_handle_input_request_with_password(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let message = JupyterMessage::new(
                    InputRequest {
                        prompt: "Password: ".to_string(),
                        password: true,
                    },
                    None,
                );
                view.handle_input_request(&message, window, cx);
            });
        });

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert!(view.pending_input.is_some());
            let pending = view.pending_input.as_ref().unwrap();
            assert_eq!(pending.prompt, "Password: ");
            assert!(pending.password);
        });
    }

    #[gpui::test]
    async fn test_submit_input_emits_reply_event(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        let received_value = Arc::new(std::sync::Mutex::new(None::<String>));
        let received_clone = received_value.clone();

        cx.update(|_, cx| {
            cx.subscribe(&execution_view, move |_, event: &InputReplyEvent, _cx| {
                *received_clone.lock().unwrap() = Some(event.value.clone());
            })
            .detach();
        });

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let message = JupyterMessage::new(
                    InputRequest {
                        prompt: "Name: ".to_string(),
                        password: false,
                    },
                    None,
                );
                view.handle_input_request(&message, window, cx);

                // Type into the editor
                if let Some(ref pending) = view.pending_input {
                    pending.editor.update(cx, |editor, cx| {
                        editor.set_text("test_user", window, cx);
                    });
                }

                view.submit_input(window, cx);
            });
        });

        let value = received_value.lock().unwrap().clone();
        assert_eq!(value, Some("test_user".to_string()));

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert!(
                view.pending_input.is_none(),
                "pending_input should be cleared after submit"
            );
        });
    }

    #[gpui::test]
    async fn test_status_idle_clears_pending_input(cx: &mut TestAppContext) {
        let (mut cx, workspace) = init_test(cx).await;
        let execution_view = create_execution_view(&mut cx, workspace);

        cx.update(|window, cx| {
            execution_view.update(cx, |view, cx| {
                let message = JupyterMessage::new(
                    InputRequest {
                        prompt: "Input: ".to_string(),
                        password: false,
                    },
                    None,
                );
                view.handle_input_request(&message, window, cx);
                assert!(view.pending_input.is_some());

                // Simulate kernel going idle (e.g., execution interrupted)
                let idle = JupyterMessageContent::Status(Status {
                    execution_state: ExecutionState::Idle,
                });
                view.push_message(&idle, window, cx);
            });
        });

        cx.update(|_, cx| {
            let view = execution_view.read(cx);
            assert!(
                view.pending_input.is_none(),
                "pending_input should be cleared when kernel goes idle"
            );
        });
    }
}
