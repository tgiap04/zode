use i18n::{mark, t, translate};
use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use editor::{Editor, EditorMode, MultiBuffer, SizingBehavior};
use futures::future::Shared;
use gpui::{
    App, Entity, EntityId, EventEmitter, Focusable, Hsla, InteractiveElement, RetainAllImageCache,
    StatefulInteractiveElement, Task, TextStyleRefinement, WeakEntity, prelude::*,
};
use jupyter_protocol::{Media, MediaType, Transient, UpdateDisplayData};
use language::{Buffer, Language, LanguageRegistry, LineEnding, text_diff};
use markdown::{DataImages, Markdown, MarkdownElement, MarkdownStyle};
use nbformat::v4::{CellId, CellMetadata, CellType};
use runtimelib::{JupyterMessage, JupyterMessageContent, Stdio};
use serde_json::value::RawValue;
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{CommonAnimationExt, IconButtonShape, prelude::*};
use util::ResultExt;
use workspace::Workspace;

use crate::{
    notebook::{CODE_BLOCK_INSET, GUTTER_WIDTH},
    outputs::{
        COST_OF_OUTPUT, NotMarkdown, Output, OutputLimits, Refusal, UNREADABLE, append_to_stream,
        beginning_of_text, new_markdown,
        plain::{self, ReadText, read_text},
    },
    repl_settings::ReplSettings,
};

#[derive(Copy, Clone, PartialEq, PartialOrd)]
pub enum CellPosition {
    First,
    Middle,
    Last,
}

pub enum CellControlType {
    RunCell,
    RerunCell,
    ClearCell,
    CellOptions,
    CollapseCell,
    ExpandCell,
}

pub enum CellEvent {
    Run(CellId),
    FocusedIn(CellId),
}

pub enum MarkdownCellEvent {
    FinishedEditing,
    Run(CellId),
}

impl CellControlType {
    fn icon_name(&self) -> IconName {
        match self {
            CellControlType::RunCell => IconName::PlayFilled,
            CellControlType::RerunCell => IconName::ArrowCircle,
            CellControlType::ClearCell => IconName::ListX,
            CellControlType::CellOptions => IconName::Ellipsis,
            CellControlType::CollapseCell => IconName::ChevronDown,
            CellControlType::ExpandCell => IconName::ChevronRight,
        }
    }
}

pub struct CellControl {
    button: IconButton,
}

impl CellControl {
    fn new(id: impl Into<SharedString>, control_type: CellControlType) -> Self {
        let icon_name = control_type.icon_name();
        let id = id.into();
        let button = IconButton::new(id, icon_name)
            .icon_size(IconSize::Small)
            .shape(IconButtonShape::Square);
        Self { button }
    }
}

impl Clickable for CellControl {
    fn on_click(
        self,
        handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let button = self.button.on_click(handler);
        Self { button }
    }

    fn cursor_style(self, _cursor_style: gpui::CursorStyle) -> Self {
        self
    }
}

/// A notebook cell
#[derive(Clone)]
pub enum Cell {
    Code(Entity<CodeCell>),
    Markdown(Entity<MarkdownCell>),
    Raw(Entity<RawCell>),
}

pub(crate) enum MovementDirection {
    Start,
    End,
}

/// Holds an output nbformat cannot read, so that it travels with its cell and
/// is written back as it was.
pub(crate) const UNREADABLE_OUTPUT_MIME: &str = "application/x-zode-unreadable-output";

/// Parts of a cell exactly as the file holds them. Reading them and writing them
/// again would lose keys nbformat does not know and digits a float cannot hold.
#[derive(Clone, Default)]
pub(super) struct CellOriginal {
    /// A code cell's outputs, until they change.
    pub(super) outputs: Option<Arc<RawValue>>,
    /// The images attached to a raw cell, for which nbformat has no place.
    pub(super) attachments: Option<Arc<RawValue>>,
}

fn is_unreadable_output(data: &Media) -> bool {
    data.content.iter().any(|media_type| {
        matches!(media_type, MediaType::Other((mime, _)) if mime == UNREADABLE_OUTPUT_MIME)
    })
}

/// Splits a cell's text the way notebook files store it: each line keeps its
/// own newline, and the last one gets none that the text did not have.
pub(super) fn source_lines(source: &str) -> Vec<String> {
    source.split_inclusive('\n').map(str::to_string).collect()
}

/// A cell's text as an editor holds it, with every line ending turned into `\n`.
pub(super) fn normalized_source(source: &[String]) -> String {
    let mut source = source.concat();
    LineEnding::normalize(&mut source);
    source
}

/// An untouched cell keeps the file's own lines.
fn saved_source(original: &[String], current: &str) -> Vec<String> {
    if normalized_source(original) == current {
        original.to_vec()
    } else {
        source_lines(current)
    }
}

/// Shows one output of a cell. What a kernel sent is always shown.
fn convert_output(
    output: &nbformat::v4::Output,
    limits: &mut OutputLimits,
    window: &mut Window,
    cx: &mut App,
) -> Result<Output, Refusal> {
    match output {
        nbformat::v4::Output::DisplayData(display_data)
            if limits.is_from_file() && is_unreadable_output(&display_data.data) =>
        {
            limits.take_drawn(COST_OF_OUTPUT)?;
            Ok(Output::Message(translate(UNREADABLE).to_string()))
        }
        nbformat::v4::Output::Stream { text, .. } => Output::stream(&text.0, limits, window, cx),
        nbformat::v4::Output::DisplayData(display_data) => {
            Output::build(&display_data.data, None, limits, window, cx)
        }
        nbformat::v4::Output::ExecuteResult(execute_result) => {
            Output::build(&execute_result.data, None, limits, window, cx)
        }
        nbformat::v4::Output::Error(error) => Output::error(
            &error.ename,
            &error.evalue,
            &error.traceback.join("\n"),
            limits,
            window,
            cx,
        ),
    }
}

/// Shows an output that a kernel sent while it runs.
fn live_output(output: &nbformat::v4::Output, window: &mut Window, cx: &mut App) -> Output {
    convert_output(output, &mut OutputLimits::live_in_notebook(), window, cx)
        .unwrap_or_else(|_| Output::Message(t("This output is too large to show.").to_string()))
}

/// The text of an output as the file keeps it.
fn stored_text(output: &nbformat::v4::Output) -> Option<Cow<'_, str>> {
    fn plain(data: &Media) -> Option<&str> {
        data.content
            .iter()
            .find_map(|representation| match representation {
                MediaType::Plain(text) => Some(text.as_str()),
                _ => None,
            })
    }
    match output {
        nbformat::v4::Output::Stream { text, .. } => Some(Cow::Borrowed(&text.0)),
        nbformat::v4::Output::DisplayData(display) => plain(&display.data).map(Cow::Borrowed),
        nbformat::v4::Output::ExecuteResult(result) => plain(&result.data).map(Cow::Borrowed),
        nbformat::v4::Output::Error(error) => Some(Cow::Owned(error.traceback.join("\n"))),
    }
}

/// Reads the text of the output that `terminal` draws from the cell that has it.
fn read_stored_text(cell: WeakEntity<CodeCell>, terminal: EntityId) -> ReadText {
    read_text(move |cx| {
        let cell = cell.upgrade()?.read(cx);
        let index = cell.outputs.iter().position(|output| {
            output
                .terminal()
                .is_some_and(|found| found.entity_id() == terminal)
        })?;
        stored_text(cell.nbformat_outputs.get(index)?)
    })
}

/// Shows the outputs that a file holds for one cell.
fn convert_outputs(
    outputs: &[nbformat::v4::Output],
    limits: &mut OutputLimits,
    window: &mut Window,
    cx: &mut App,
) -> Vec<Output> {
    Output::of_cell(outputs, limits, |output, limits| {
        convert_output(output, limits, window, cx)
    })
}

/// Puts `source` into a cell's editor as saved text. The cursor stays with the text
/// around it, and the user can undo the change.
fn reload_source(editor: &Entity<Editor>, source: &str, cx: &mut App) {
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return;
    };
    buffer.update(cx, |buffer, cx| {
        let shown = buffer.text();
        if shown != source {
            // Not joined to what the user typed right before or types next.
            buffer.finalize_last_transaction();
            buffer.edit(text_diff(&shown, source), None, cx);
            buffer.finalize_last_transaction();
        }
        if buffer.is_dirty() {
            buffer.did_save(buffer.version(), None, cx);
        }
    });
}

fn display_id(transient: &Option<Transient>) -> Option<String> {
    transient.as_ref()?.display_id.clone()
}

impl Cell {
    pub fn id(&self, cx: &App) -> CellId {
        match self {
            Cell::Code(code_cell) => code_cell.read(cx).id().clone(),
            Cell::Markdown(markdown_cell) => markdown_cell.read(cx).id().clone(),
            Cell::Raw(raw_cell) => raw_cell.read(cx).id().clone(),
        }
    }

    pub fn current_source(&self, cx: &App) -> String {
        match self {
            Cell::Code(code_cell) => code_cell.read(cx).current_source(cx),
            Cell::Markdown(markdown_cell) => markdown_cell.read(cx).current_source(cx),
            Cell::Raw(raw_cell) => raw_cell.read(cx).source.clone(),
        }
    }

    pub fn to_nbformat_cell(&self, cx: &App) -> nbformat::v4::Cell {
        match self {
            Cell::Code(code_cell) => code_cell.read(cx).to_nbformat_cell(cx),
            Cell::Markdown(markdown_cell) => markdown_cell.read(cx).to_nbformat_cell(cx),
            Cell::Raw(raw_cell) => raw_cell.read(cx).to_nbformat_cell(),
        }
    }

    pub(super) fn original(&self, cx: &App) -> CellOriginal {
        match self {
            Cell::Code(code_cell) => CellOriginal {
                outputs: code_cell.read(cx).original_outputs.clone(),
                attachments: None,
            },
            Cell::Markdown(_) => CellOriginal::default(),
            Cell::Raw(raw_cell) => CellOriginal {
                outputs: None,
                attachments: raw_cell.read(cx).attachments.clone(),
            },
        }
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        match self {
            Cell::Code(code_cell) => code_cell.read(cx).is_dirty(cx),
            Cell::Markdown(markdown_cell) => markdown_cell.read(cx).is_dirty(cx),
            Cell::Raw(_) => false,
        }
    }

    pub(super) fn load(
        cell: &nbformat::v4::Cell,
        original: CellOriginal,
        languages: &Arc<LanguageRegistry>,
        notebook_language: Shared<Task<Option<Arc<Language>>>>,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        match cell {
            nbformat::v4::Cell::Markdown {
                id,
                metadata,
                source,
                attachments,
            } => {
                let original_source = source.clone();
                let source = source.join("");

                let entity = cx.new(|cx| {
                    let mut markdown_cell = MarkdownCell::new(
                        id.clone(),
                        metadata.clone(),
                        source,
                        languages.clone(),
                        limits,
                        window,
                        cx,
                    );
                    markdown_cell.attachments = attachments.clone();
                    markdown_cell.original_source = original_source;
                    markdown_cell
                });

                Cell::Markdown(entity)
            }
            nbformat::v4::Cell::Code {
                id,
                metadata,
                execution_count,
                source,
                outputs,
            } => {
                let original_source = source.clone();
                let text = source.join("");
                let nbformat_outputs = outputs.clone();
                let outputs = convert_outputs(outputs, limits, window, cx);

                Cell::Code(cx.new(|cx| {
                    let mut code_cell = CodeCell::load(
                        id.clone(),
                        metadata.clone(),
                        *execution_count,
                        text,
                        outputs,
                        nbformat_outputs,
                        notebook_language,
                        window,
                        cx,
                    );
                    code_cell.original_source = original_source;
                    code_cell.original_outputs = original.outputs;
                    code_cell
                }))
            }
            nbformat::v4::Cell::Raw {
                id,
                metadata,
                source,
            } => Cell::Raw(cx.new(|_| RawCell {
                id: id.clone(),
                metadata: metadata.clone(),
                source: source.join(""),
                original_source: source.clone(),
                attachments: original.attachments,
                selected: false,
                cell_position: None,
            })),
        }
    }

    /// Takes over what the file now holds for this cell, and keeps its editor.
    /// Returns false if that takes a new cell.
    pub(super) fn reload(
        &self,
        cell: &nbformat::v4::Cell,
        original: &CellOriginal,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        match (self, cell) {
            (
                Cell::Code(code_cell),
                nbformat::v4::Cell::Code {
                    metadata,
                    execution_count,
                    source,
                    outputs,
                    ..
                },
            ) => code_cell.update(cx, |cell, cx| {
                cell.metadata = metadata.clone();
                cell.execution_count = *execution_count;
                cell.source = source.concat();
                cell.original_source = source.clone();
                reload_source(&cell.editor, &normalized_source(source), cx);

                let same_outputs = match (&cell.original_outputs, &original.outputs) {
                    (Some(shown), Some(outputs)) => shown.get() == outputs.get(),
                    _ => false,
                };
                if !same_outputs {
                    cell.clear_outputs();
                    cell.outputs = convert_outputs(outputs, limits, window, cx);
                    cell.nbformat_outputs = outputs.clone();
                    cell.display_ids = vec![None; outputs.len()];
                    cell.original_outputs = original.outputs.clone();
                    cell.share_printed_text(0, cx);
                }
                cx.notify();
            }),
            (
                Cell::Markdown(markdown_cell),
                nbformat::v4::Cell::Markdown {
                    metadata,
                    source,
                    attachments,
                    ..
                },
            ) => markdown_cell.update(cx, |cell, cx| {
                cell.metadata = metadata.clone();
                cell.original_source = source.clone();
                cell.attachments = attachments.clone();
                reload_source(&cell.editor, &normalized_source(source), cx);
                cell.preview(source.concat(), limits, cx);
                cx.notify();
            }),
            _ => return false,
        }
        true
    }

    pub(crate) fn move_to(&self, direction: MovementDirection, window: &mut Window, cx: &mut App) {
        fn move_in_editor(
            editor: &Entity<Editor>,
            direction: MovementDirection,
            window: &mut Window,
            cx: &mut App,
        ) {
            editor.update(cx, |editor, cx| {
                match direction {
                    MovementDirection::Start => {
                        editor.move_to_beginning(&Default::default(), window, cx);
                    }
                    MovementDirection::End => {
                        editor.move_to_end(&Default::default(), window, cx);
                    }
                }
                editor.focus_handle(cx).focus(window, cx);
            })
        }

        match self {
            Cell::Code(cell) => {
                cell.update(cx, |cell, cx| {
                    move_in_editor(&cell.editor, direction, window, cx)
                });
            }
            Cell::Markdown(cell) => {
                cell.update(cx, |cell, cx| {
                    cell.set_editing(true, cx);
                    move_in_editor(&cell.editor, direction, window, cx);
                });
            }
            _ => {}
        }
    }

    pub(crate) fn editor<'a>(&'a self, cx: &'a App) -> Option<&'a Entity<Editor>> {
        match self {
            Cell::Code(cell) => Some(cell.read(cx).editor()),
            Cell::Markdown(cell) => Some(cell.read(cx).editor()),
            _ => None,
        }
    }
}

pub trait RenderableCell: Render {
    const CELL_TYPE: CellType;

    fn id(&self) -> &CellId;
    fn cell_type(&self) -> CellType;
    fn metadata(&self) -> &CellMetadata;
    fn source(&self) -> &String;
    fn selected(&self) -> bool;
    fn set_selected(&mut self, selected: bool) -> &mut Self;
    fn selected_bg_color(&self, _window: &mut Window, cx: &mut Context<Self>) -> Hsla {
        if self.selected() {
            let mut color = cx.theme().colors().element_hover;
            color.fade_out(0.5);
            color
        } else {
            // Not sure if this is correct, previous was TODO: this is wrong
            gpui::transparent_black()
        }
    }
    fn control(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<CellControl> {
        None
    }

    fn cell_position_spacer(
        &self,
        is_first: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let cell_position = self.cell_position();

        if (cell_position == Some(&CellPosition::First) && is_first)
            || (cell_position == Some(&CellPosition::Last) && !is_first)
        {
            Some(div().flex().w_full().h(DynamicSpacing::Base12.px(cx)))
        } else {
            None
        }
    }

    fn gutter(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_selected = self.selected();

        div()
            .relative()
            .h_full()
            .w(px(GUTTER_WIDTH))
            .child(
                div()
                    .w(px(GUTTER_WIDTH))
                    .flex()
                    .flex_none()
                    .justify_center()
                    .h_full()
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.))
                            .h_full()
                            .when(is_selected, |this| this.bg(cx.theme().colors().icon_accent))
                            .when(!is_selected, |this| this.bg(cx.theme().colors().border)),
                    ),
            )
            .when_some(self.control(window, cx), |this, control| {
                this.child(
                    div()
                        .absolute()
                        .top(px(CODE_BLOCK_INSET - 2.0))
                        .left_0()
                        .flex()
                        .flex_none()
                        .w(px(GUTTER_WIDTH))
                        .h(px(GUTTER_WIDTH + 12.0))
                        .items_center()
                        .justify_center()
                        .bg(cx.theme().colors().tab_bar_background)
                        .child(control.button),
                )
            })
    }

    fn cell_position(&self) -> Option<&CellPosition>;
    fn set_cell_position(&mut self, position: CellPosition) -> &mut Self;
}

pub trait RunnableCell: RenderableCell {
    fn execution_count(&self) -> Option<i32>;
    fn set_execution_count(&mut self, count: i32) -> &mut Self;
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) -> ();
}

const TOO_LARGE_FOR_MARKDOWN: &str =
    mark("This cell is too large to show as Markdown. Its text is kept in the file.");

const ONLY_BEGINNING_SHOWN: &str = mark(
    "This cell is too large to show as Markdown, and only its \
    beginning is shown. Its text is kept in the file.",
);

const NOT_SHOWN_AS_MARKDOWN: &str =
    mark("This cell cannot be shown as Markdown. Its text is kept in the file.");

pub struct MarkdownCell {
    id: CellId,
    metadata: CellMetadata,
    image_cache: Entity<RetainAllImageCache>,
    source: String,
    /// The lines as the file holds them.
    original_source: Vec<String>,
    editor: Entity<Editor>,
    /// `None` for a text that cannot be drawn as Markdown and is shown as it is.
    markdown: Option<Entity<Markdown>>,
    /// What is shown of such a text, and the line above it that says why.
    as_written: SharedString,
    note: Option<&'static str>,
    /// What `markdown` does with the images written inside the text.
    data_images: DataImages,
    attachments: Option<serde_json::Value>,
    /// Set and cleared by the notebook: the user decides when a cell is left, and
    /// its editor losing the keyboard to a prompt or another window is not that.
    editing: bool,
    selected: bool,
    cell_position: Option<CellPosition>,
}

impl EventEmitter<MarkdownCellEvent> for MarkdownCell {}

impl MarkdownCell {
    pub(crate) fn new(
        id: CellId,
        metadata: CellMetadata,
        source: String,
        languages: Arc<LanguageRegistry>,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| Buffer::local(source.clone(), cx));
        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));

        let markdown_language = languages.language_for_name("Markdown");
        cx.spawn_in(window, async move |_this, cx| {
            if let Some(markdown) = markdown_language.await.log_err() {
                buffer.update(cx, |buffer, cx| {
                    buffer.set_language(Some(markdown), cx);
                });
            }
        })
        .detach();

        let editor = cx.new(|cx| {
            let mut editor = Editor::new(
                EditorMode::Full {
                    scale_ui_elements_with_buffer_font_size: false,
                    show_active_line_background: false,
                    sizing_behavior: SizingBehavior::SizeByContent,
                },
                multi_buffer,
                None,
                window,
                cx,
            );

            let theme = ThemeSettings::get_global(cx);
            let refinement = TextStyleRefinement {
                font_family: Some(theme.buffer_font.family.clone()),
                font_size: Some(theme.buffer_font_size(cx).into()),
                color: Some(cx.theme().colors().editor_foreground),
                background_color: Some(gpui::transparent_black()),
                ..Default::default()
            };

            editor.set_show_gutter(false, cx);
            editor.set_text_style_refinement(refinement);
            editor.set_use_modal_editing(true);
            editor.disable_mouse_wheel_zoom();
            editor
        });

        let mut cell = Self {
            id,
            metadata,
            image_cache: RetainAllImageCache::new(cx),
            source: String::new(),
            editor,
            markdown: None,
            as_written: SharedString::default(),
            note: None,
            data_images: DataImages::Off,
            attachments: None,
            original_source: Vec::new(),
            editing: false,
            selected: false,
            cell_position: None,
        };
        cell.preview(source, limits, cx);
        cell
    }

    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    pub fn current_source(&self, cx: &App) -> String {
        let editor = self.editor.read(cx);
        let buffer = editor.buffer().read(cx);
        buffer
            .as_singleton()
            .map(|b| b.read(cx).text())
            .unwrap_or_default()
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.editor.read(cx).buffer().read(cx).is_dirty(cx)
    }

    pub fn to_nbformat_cell(&self, cx: &App) -> nbformat::v4::Cell {
        nbformat::v4::Cell::Markdown {
            id: self.id.clone(),
            metadata: self.metadata.clone(),
            source: saved_source(&self.original_source, &self.current_source(cx)),
            attachments: self.attachments.clone(),
        }
    }

    pub fn is_editing(&self) -> bool {
        self.editing
    }

    /// Shows the editor, or the rendered text again once the user has left the cell.
    pub fn set_editing(&mut self, editing: bool, cx: &mut Context<Self>) {
        if self.editing == editing {
            return;
        }
        self.editing = editing;
        if !editing {
            cx.emit(MarkdownCellEvent::FinishedEditing);
        }
        cx.notify();
    }

    pub fn reparse_markdown(&mut self, cx: &mut Context<Self>) {
        let source = self.current_source(cx);
        // A text that the user has not changed is still the file's, and leaving the
        // cell does not lift the file's limits from it.
        let mut limits = if normalized_source(&self.original_source) == source {
            OutputLimits::from_file()
        } else {
            OutputLimits::live_in_notebook()
        };
        self.preview(source, &mut limits, cx);
    }

    /// Shows `source` while the cell is not being edited.
    fn preview(&mut self, source: String, limits: &mut OutputLimits, cx: &mut Context<Self>) {
        self.source = source.clone();
        limits.start_cell();
        let data_images = match limits.markdown(&source) {
            Ok(data_images) => data_images,
            Err(reason) => {
                // Text that is not drawn as Markdown is one element, and takes time
                // for each of its lines in every frame.
                let (shown, is_cut) = if limits.is_from_file() {
                    beginning_of_text(&source)
                } else {
                    (source.as_str(), false)
                };
                self.note = limits.is_from_file().then_some(match reason {
                    NotMarkdown::Refused(_) if is_cut => ONLY_BEGINNING_SHOWN,
                    NotMarkdown::Refused(_) => TOO_LARGE_FOR_MARKDOWN,
                    NotMarkdown::Unsafe => NOT_SHOWN_AS_MARKDOWN,
                });
                self.as_written = SharedString::new(shown);
                self.markdown = None;
                return;
            }
        };
        match &self.markdown {
            // Goes on showing the text from before until this one is parsed.
            Some(markdown) if self.data_images == data_images => {
                markdown.update(cx, |markdown, cx| markdown.reset(source.into(), cx));
            }
            _ => {
                self.markdown = Some(cx.new(|cx| new_markdown(source, data_images, cx)));
                self.data_images = data_images;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn shows_plain_text(&self) -> bool {
        self.markdown.is_none()
    }

    #[cfg(test)]
    pub(crate) fn decodes_data_images(&self) -> bool {
        self.markdown.is_some() && self.data_images == DataImages::Decode
    }

    /// The line above a text that is shown as it is written, and that text.
    #[cfg(test)]
    pub(crate) fn shown_as_written(&self) -> Option<(Option<&'static str>, SharedString)> {
        self.markdown
            .is_none()
            .then(|| (self.note, self.as_written.clone()))
    }

    /// Called when user presses Shift+Enter or Ctrl+Enter while editing.
    /// Finishes editing and signals to move to the next cell.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        if self.editing {
            self.set_editing(false, cx);
            cx.emit(MarkdownCellEvent::Run(self.id.clone()));
        }
    }
}

impl RenderableCell for MarkdownCell {
    const CELL_TYPE: CellType = CellType::Markdown;

    fn id(&self) -> &CellId {
        &self.id
    }

    fn cell_type(&self) -> CellType {
        CellType::Markdown
    }

    fn metadata(&self) -> &CellMetadata {
        &self.metadata
    }

    fn source(&self) -> &String {
        &self.source
    }

    fn selected(&self) -> bool {
        self.selected
    }

    fn set_selected(&mut self, selected: bool) -> &mut Self {
        self.selected = selected;
        self
    }

    fn control(&self, _window: &mut Window, _: &mut Context<Self>) -> Option<CellControl> {
        None
    }

    fn cell_position(&self) -> Option<&CellPosition> {
        self.cell_position.as_ref()
    }

    fn set_cell_position(&mut self, cell_position: CellPosition) -> &mut Self {
        self.cell_position = Some(cell_position);
        self
    }
}

impl Render for MarkdownCell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A text with nothing in it has nothing to render, and nothing to click on.
        if self.editing || self.source.is_empty() {
            return v_flex()
                .size_full()
                .children(self.cell_position_spacer(true, window, cx))
                .child(
                    h_flex()
                        .w_full()
                        .pr_6()
                        .rounded_xs()
                        .items_start()
                        .gap(DynamicSpacing::Base08.rems(cx))
                        .bg(self.selected_bg_color(window, cx))
                        .child(self.gutter(window, cx))
                        .child(
                            div()
                                .flex_1()
                                .p_3()
                                .bg(cx.theme().colors().editor_background)
                                .rounded_sm()
                                .child(self.editor.clone())
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|_this, _event, _window, _cx| {
                                        // Prevent the click from propagating
                                    }),
                                ),
                        ),
                )
                .children(self.cell_position_spacer(false, window, cx));
        }

        // Preview mode - show rendered markdown

        let style = MarkdownStyle::document(window, cx);

        v_flex()
            .size_full()
            .children(self.cell_position_spacer(true, window, cx))
            .child(
                h_flex()
                    .w_full()
                    .pr_6()
                    .rounded_xs()
                    .items_start()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .bg(self.selected_bg_color(window, cx))
                    .child(self.gutter(window, cx))
                    .child(
                        v_flex()
                            .image_cache(self.image_cache.clone())
                            .id("markdown-content")
                            .size_full()
                            .flex_1()
                            .p_3()
                            .font_ui(cx)
                            .text_size(TextSize::Default.rems(cx))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.set_editing(true, cx);
                                window.focus(&this.editor.focus_handle(cx), cx);
                            }))
                            .map(|this| match self.markdown.clone() {
                                Some(markdown) => this.child(MarkdownElement::new(markdown, style)),
                                None => this
                                    .children(self.note.map(|note| {
                                        div()
                                            .text_color(cx.theme().colors().text_muted)
                                            .child(translate(note))
                                    }))
                                    .child(self.as_written.clone()),
                            }),
                    ),
            )
            .children(self.cell_position_spacer(false, window, cx))
    }
}

pub struct CodeCell {
    id: CellId,
    metadata: CellMetadata,
    execution_count: Option<i32>,
    source: String,
    /// The lines as the file holds them.
    original_source: Vec<String>,
    editor: Entity<editor::Editor>,
    outputs: Vec<Output>,
    /// What gets written to the file. The rendered `outputs` cannot be turned
    /// back into it: they keep one representation of each and drop the rest.
    nbformat_outputs: Vec<nbformat::v4::Output>,
    /// The outputs as the file holds them, until they change.
    original_outputs: Option<Arc<RawValue>>,
    /// What the kernel calls each output, to be able to update it later.
    display_ids: Vec<Option<String>>,
    /// Set when the kernel asked to clear the outputs once it sends another.
    clear_before_next_output: bool,
    selected: bool,
    cell_position: Option<CellPosition>,
    _language_task: Task<()>,
    execution_start_time: Option<Instant>,
    execution_duration: Option<Duration>,
    is_executing: bool,
    run_count: u64,
}

impl EventEmitter<CellEvent> for CodeCell {}

impl CodeCell {
    pub fn set_language(&mut self, language: Option<Arc<Language>>, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.buffer().update(cx, |buffer, cx| {
                if let Some(buffer) = buffer.as_singleton() {
                    buffer.update(cx, |buffer, cx| {
                        buffer.set_language(language, cx);
                    });
                }
            });
        });
    }

    /// Load a code cell from notebook file data, including existing outputs and execution count
    pub fn load(
        id: CellId,
        metadata: CellMetadata,
        execution_count: Option<i32>,
        source: String,
        outputs: Vec<Output>,
        nbformat_outputs: Vec<nbformat::v4::Output>,
        notebook_language: Shared<Task<Option<Arc<Language>>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| Buffer::local(source.clone(), cx));
        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));

        let editor_view = cx.new(|cx| {
            let mut editor = Editor::new(
                EditorMode::Full {
                    scale_ui_elements_with_buffer_font_size: false,
                    show_active_line_background: false,
                    sizing_behavior: SizingBehavior::SizeByContent,
                },
                multi_buffer,
                None,
                window,
                cx,
            );

            let theme = ThemeSettings::get_global(cx);
            let refinement = TextStyleRefinement {
                font_family: Some(theme.buffer_font.family.clone()),
                font_size: Some(theme.buffer_font_size(cx).into()),
                color: Some(cx.theme().colors().editor_foreground),
                background_color: Some(gpui::transparent_black()),
                ..Default::default()
            };

            editor.disable_mouse_wheel_zoom();
            editor.disable_scrollbars_and_minimap(window, cx);
            editor.set_show_gutter(false, cx);
            editor.set_text_style_refinement(refinement);
            editor.set_use_modal_editing(true);
            editor
        });

        let language_task = cx.spawn_in(window, async move |_this, cx| {
            let language = notebook_language.await;
            buffer.update(cx, |buffer, cx| {
                buffer.set_language(language.clone(), cx);
            });
        });

        let mut cell = Self {
            id,
            metadata,
            execution_count,
            source,
            original_source: Vec::new(),
            editor: editor_view,
            original_outputs: None,
            display_ids: vec![None; nbformat_outputs.len()],
            clear_before_next_output: false,
            outputs,
            nbformat_outputs,
            selected: false,
            cell_position: None,
            execution_start_time: None,
            execution_duration: None,
            is_executing: false,
            run_count: 0,
            _language_task: language_task,
        };
        cell.share_printed_text(0, cx);
        cell
    }

    /// Has the outputs from `first` on read their text from what the cell keeps
    /// for the file, in place of holding it a second time.
    fn share_printed_text(&mut self, first: usize, cx: &mut Context<Self>) {
        let cell = cx.entity().downgrade();
        for (output, nbformat_output) in self.outputs.iter().zip(&self.nbformat_outputs).skip(first)
        {
            let Some(terminal) = output.terminal() else {
                continue;
            };
            let Some(stored) = stored_text(nbformat_output) else {
                continue;
            };
            let read = read_stored_text(cell.clone(), terminal.entity_id());
            terminal.update(cx, |terminal, _| terminal.share_text(&stored, read));
        }
    }

    pub fn editor(&self) -> &Entity<editor::Editor> {
        &self.editor
    }

    pub fn current_source(&self, cx: &App) -> String {
        let editor = self.editor.read(cx);
        let buffer = editor.buffer().read(cx);
        buffer
            .as_singleton()
            .map(|b| b.read(cx).text())
            .unwrap_or_default()
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.editor.read(cx).buffer().read(cx).is_dirty(cx)
    }

    pub fn to_nbformat_cell(&self, cx: &App) -> nbformat::v4::Cell {
        nbformat::v4::Cell::Code {
            id: self.id.clone(),
            metadata: self.metadata.clone(),
            execution_count: self.execution_count,
            source: saved_source(&self.original_source, &self.current_source(cx)),
            outputs: self.nbformat_outputs.clone(),
        }
    }

    pub fn has_outputs(&self) -> bool {
        !self.outputs.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn shown_outputs(&self, cx: &App) -> Vec<String> {
        self.outputs.iter().map(|output| output.shown(cx)).collect()
    }

    #[cfg(test)]
    pub(crate) fn outputs(&self) -> &[Output] {
        &self.outputs
    }

    /// Draws the SVG outputs that came from the notebook's file.
    pub(crate) fn draw_svg_outputs(&self, cx: &mut Context<Self>) {
        for output in &self.outputs {
            output.draw_svg(cx);
        }
    }

    pub fn clear_outputs(&mut self) {
        self.outputs.clear();
        self.nbformat_outputs.clear();
        self.original_outputs = None;
        self.display_ids.clear();
        self.clear_before_next_output = false;
        self.execution_duration = None;
    }

    pub fn start_execution(&mut self) {
        self.execution_start_time = Some(Instant::now());
        self.execution_duration = None;
        self.clear_before_next_output = false;
        self.is_executing = true;
        self.run_count += 1;
    }

    /// How often the cell has been run since it was made.
    pub(super) fn run_count(&self) -> u64 {
        self.run_count
    }

    pub fn finish_execution(&mut self) {
        if let Some(start_time) = self.execution_start_time.take() {
            self.execution_duration = Some(start_time.elapsed());
        }
        self.is_executing = false;
    }

    /// Stops showing a run as in progress when its kernel can no longer answer.
    pub fn cancel_execution(&mut self) {
        self.execution_start_time = None;
        self.is_executing = false;
    }

    pub fn is_executing(&self) -> bool {
        self.is_executing
    }

    pub fn execution_duration(&self) -> Option<Duration> {
        self.execution_duration
    }

    fn format_duration(duration: Duration) -> String {
        let total_secs = duration.as_secs_f64();
        if total_secs < 1.0 {
            format!("{:.0}ms", duration.as_millis())
        } else if total_secs < 60.0 {
            format!("{:.1}s", total_secs)
        } else {
            let minutes = (total_secs / 60.0).floor() as u64;
            let secs = total_secs % 60.0;
            format!("{}m {:.1}s", minutes, secs)
        }
    }

    fn push_output(
        &mut self,
        output: nbformat::v4::Output,
        display_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_for_output();
        self.outputs.push(live_output(&output, window, cx));
        self.nbformat_outputs.push(output);
        self.display_ids.push(display_id);
        self.share_printed_text(self.outputs.len().saturating_sub(1), cx);
    }

    fn prepare_for_output(&mut self) {
        self.original_outputs = None;
        if self.clear_before_next_output {
            self.clear_outputs();
        }
    }

    /// Replaces what every output with this id shows, and returns whether there
    /// was any.
    pub fn update_display(
        &mut self,
        display_id: &str,
        update: &UpdateDisplayData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut changed = false;
        for ((id, nbformat_output), output) in self
            .display_ids
            .iter()
            .zip(&mut self.nbformat_outputs)
            .zip(&mut self.outputs)
        {
            if id.as_deref() != Some(display_id) {
                continue;
            }
            let (data, metadata) = match nbformat_output {
                nbformat::v4::Output::DisplayData(display) => {
                    (&mut display.data, &mut display.metadata)
                }
                nbformat::v4::Output::ExecuteResult(result) => {
                    (&mut result.data, &mut result.metadata)
                }
                nbformat::v4::Output::Stream { .. } | nbformat::v4::Output::Error(_) => continue,
            };
            *data = update.data.clone();
            *metadata = update.metadata.clone();
            *output = live_output(nbformat_output, window, cx);
            changed = true;
        }
        if changed {
            self.original_outputs = None;
            self.share_printed_text(0, cx);
            cx.notify();
        }
        changed
    }

    /// Stops taking updates: the kernel that named these outputs is gone.
    pub fn forget_display_ids(&mut self) {
        self.display_ids.fill(None);
    }

    /// Applies a kernel reply, and returns whether it changed what a save writes.
    pub fn handle_message(
        &mut self,
        message: &JupyterMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = match &message.content {
            JupyterMessageContent::StreamContent(stream) => {
                let name = match stream.name {
                    Stdio::Stdout => "stdout",
                    Stdio::Stderr => "stderr",
                };
                self.prepare_for_output();
                // As Jupyter does, one output holds what arrives in a row on a stream.
                match (self.outputs.last_mut(), self.nbformat_outputs.last_mut()) {
                    (
                        Some(output),
                        Some(nbformat::v4::Output::Stream {
                            name: last_name,
                            text,
                        }),
                    ) if last_name == name && output.is_stream() => {
                        if append_to_stream(&mut text.0, &stream.text) {
                            output.note_dropped_beginning();
                        }
                        if let Some(content) = output.terminal() {
                            content.update(cx, |content, cx| content.append_text(&stream.text, cx));
                        }
                    }
                    _ => {
                        let mut text = String::new();
                        let is_beginning_dropped = append_to_stream(&mut text, &stream.text);
                        let output = nbformat::v4::Output::Stream {
                            name: name.to_string(),
                            text: nbformat::v4::MultilineString(text),
                        };
                        self.push_output(output, None, window, cx);
                        if is_beginning_dropped && let Some(output) = self.outputs.last_mut() {
                            output.note_dropped_beginning();
                        }
                    }
                }
                true
            }
            JupyterMessageContent::DisplayData(display_data) => {
                let output = nbformat::v4::Output::DisplayData(nbformat::v4::DisplayData {
                    data: display_data.data.clone(),
                    metadata: display_data.metadata.clone(),
                });
                self.push_output(output, display_id(&display_data.transient), window, cx);
                true
            }
            JupyterMessageContent::ExecuteResult(execute_result) => {
                let output = nbformat::v4::Output::ExecuteResult(nbformat::v4::ExecuteResult {
                    execution_count: execute_result.execution_count,
                    data: execute_result.data.clone(),
                    metadata: execute_result.metadata.clone(),
                });
                self.push_output(output, display_id(&execute_result.transient), window, cx);
                true
            }
            JupyterMessageContent::ExecuteInput(input) => {
                self.execution_count = serde_json::to_value(&input.execution_count)
                    .log_err()
                    .and_then(|value| value.as_i64())
                    .map(|count| count as i32);
                true
            }
            JupyterMessageContent::ExecuteReply(_) => {
                self.finish_execution();
                false
            }
            JupyterMessageContent::ErrorOutput(error) => {
                let output = nbformat::v4::Output::Error(nbformat::v4::ErrorOutput {
                    ename: error.ename.clone(),
                    evalue: error.evalue.clone(),
                    traceback: error.traceback.clone(),
                });
                self.push_output(output, None, window, cx);
                true
            }
            JupyterMessageContent::ClearOutput(clear) => {
                if clear.wait {
                    self.clear_before_next_output = true;
                    false
                } else {
                    let had_outputs = self.has_outputs();
                    self.clear_outputs();
                    had_outputs
                }
            }
            _ => false,
        };
        cx.notify();
        changed
    }

    pub fn gutter_output(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_selected = self.selected();

        div()
            .relative()
            .h_full()
            .w(px(GUTTER_WIDTH))
            .child(
                div()
                    .w(px(GUTTER_WIDTH))
                    .flex()
                    .flex_none()
                    .justify_center()
                    .h_full()
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.))
                            .h_full()
                            .when(is_selected, |this| this.bg(cx.theme().colors().icon_accent))
                            .when(!is_selected, |this| this.bg(cx.theme().colors().border)),
                    ),
            )
            .when(self.has_outputs(), |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(CODE_BLOCK_INSET - 2.0))
                        .left_0()
                        .flex()
                        .flex_none()
                        .w(px(GUTTER_WIDTH))
                        .h(px(GUTTER_WIDTH + 12.0))
                        .items_center()
                        .justify_center()
                        .bg(cx.theme().colors().tab_bar_background)
                        .child(IconButton::new("control", IconName::Ellipsis)),
                )
            })
    }
}

impl RenderableCell for CodeCell {
    const CELL_TYPE: CellType = CellType::Code;

    fn id(&self) -> &CellId {
        &self.id
    }

    fn cell_type(&self) -> CellType {
        CellType::Code
    }

    fn metadata(&self) -> &CellMetadata {
        &self.metadata
    }

    fn source(&self) -> &String {
        &self.source
    }

    fn control(&self, _window: &mut Window, cx: &mut Context<Self>) -> Option<CellControl> {
        let control_type = if self.has_outputs() {
            CellControlType::RerunCell
        } else {
            CellControlType::RunCell
        };

        let cell_control = CellControl::new(
            if self.has_outputs() {
                "rerun-cell"
            } else {
                "run-cell"
            },
            control_type,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.run(window, cx)));

        Some(cell_control)
    }

    fn selected(&self) -> bool {
        self.selected
    }

    fn set_selected(&mut self, selected: bool) -> &mut Self {
        self.selected = selected;
        self
    }

    fn cell_position(&self) -> Option<&CellPosition> {
        self.cell_position.as_ref()
    }

    fn set_cell_position(&mut self, cell_position: CellPosition) -> &mut Self {
        self.cell_position = Some(cell_position);
        self
    }

    fn gutter(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_selected = self.selected();
        let execution_count = self.execution_count;

        div()
            .relative()
            .h_full()
            .w(px(GUTTER_WIDTH))
            .child(
                div()
                    .w(px(GUTTER_WIDTH))
                    .flex()
                    .flex_none()
                    .justify_center()
                    .h_full()
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.))
                            .h_full()
                            .when(is_selected, |this| this.bg(cx.theme().colors().icon_accent))
                            .when(!is_selected, |this| this.bg(cx.theme().colors().border)),
                    ),
            )
            .when_some(self.control(window, cx), |this, control| {
                this.child(
                    div()
                        .absolute()
                        .top(px(CODE_BLOCK_INSET - 2.0))
                        .left_0()
                        .flex()
                        .flex_col()
                        .w(px(GUTTER_WIDTH))
                        .items_center()
                        .justify_center()
                        .bg(cx.theme().colors().tab_bar_background)
                        .child(control.button)
                        .when_some(execution_count, |this, count| {
                            this.child(
                                div()
                                    .mt_1()
                                    .text_xs()
                                    .text_color(cx.theme().colors().text_muted)
                                    .child(format!("{}", count)),
                            )
                        }),
                )
            })
    }
}

impl RunnableCell for CodeCell {
    fn run(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(CellEvent::Run(self.id.clone()));
    }

    fn execution_count(&self) -> Option<i32> {
        self.execution_count
            .and_then(|count| if count > 0 { Some(count) } else { None })
    }

    fn set_execution_count(&mut self, count: i32) -> &mut Self {
        self.execution_count = Some(count);
        self
    }
}

impl Render for CodeCell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let output_max_height = ReplSettings::get_global(cx).output_max_height_lines;
        let output_max_height = if output_max_height > 0 {
            Some(window.line_height() * output_max_height as f32)
        } else {
            None
        };
        let output_max_width =
            plain::max_width_for_columns(ReplSettings::get_global(cx).max_columns, window, cx);
        // get the language from the editor's buffer
        let language_name = self
            .editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| buffer.read(cx).language())
            .map(|lang| lang.name().to_string());

        v_flex()
            .size_full()
            // TODO: Move base cell render into trait impl so we don't have to repeat this
            .children(self.cell_position_spacer(true, window, cx))
            // Editor portion
            .child(
                h_flex()
                    .w_full()
                    .pr_6()
                    .rounded_xs()
                    .items_start()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .bg(self.selected_bg_color(window, cx))
                    .child(self.gutter(window, cx))
                    .child(
                        div().py_1p5().w_full().child(
                            div()
                                .relative()
                                .flex()
                                .size_full()
                                .flex_1()
                                .py_3()
                                .px_5()
                                .rounded_lg()
                                .border_1()
                                .border_color(cx.theme().colors().border)
                                .bg(cx.theme().colors().editor_background)
                                .child(div().w_full().child(self.editor.clone()))
                                // lang badge in top-right corner
                                .when_some(language_name, |this, name| {
                                    this.child(
                                        div()
                                            .absolute()
                                            .top_1()
                                            .right_2()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(cx.theme().colors().element_background.opacity(0.7))
                                            .text_xs()
                                            .text_color(cx.theme().colors().text_muted)
                                            .child(name),
                                    )
                                }),
                        ),
                    ),
            )
            .when(
                self.has_outputs() || self.execution_duration.is_some() || self.is_executing,
                |this| {
                    let execution_time_label = self.execution_duration.map(Self::format_duration);
                    let is_executing = self.is_executing;
                    this.child(
                        h_flex()
                            .w_full()
                            .pr_6()
                            .rounded_xs()
                            .items_start()
                            .gap(DynamicSpacing::Base08.rems(cx))
                            .bg(self.selected_bg_color(window, cx))
                            .child(self.gutter_output(window, cx))
                            .child(
                                div().py_1p5().w_full().child(
                                    v_flex()
                                        .size_full()
                                        .flex_1()
                                        .py_3()
                                        .px_5()
                                        .rounded_lg()
                                        .border_1()
                                        // execution status/time at the TOP
                                        .when(
                                            is_executing || execution_time_label.is_some(),
                                            |this| {
                                                let time_element = if is_executing {
                                                    h_flex()
                                                        .gap_1()
                                                        .items_center()
                                                        .child(
                                                            Icon::new(IconName::ArrowCircle)
                                                                .size(IconSize::XSmall)
                                                                .color(Color::Warning)
                                                                .with_rotate_animation(2)
                                                                .into_any_element(),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    cx.theme().colors().text_muted,
                                                                )
                                                                .child(t("Running...")),
                                                        )
                                                        .into_any_element()
                                                } else if let Some(duration_text) =
                                                    execution_time_label.clone()
                                                {
                                                    h_flex()
                                                        .gap_1()
                                                        .items_center()
                                                        .child(
                                                            Icon::new(IconName::Check)
                                                                .size(IconSize::XSmall)
                                                                .color(Color::Success),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    cx.theme().colors().text_muted,
                                                                )
                                                                .child(duration_text),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div().into_any_element()
                                                };
                                                this.child(div().mb_2().child(time_element))
                                            },
                                        )
                                        // output at bottom
                                        .child(
                                            div()
                                                .id((
                                                    ElementId::from(self.id.to_string()),
                                                    "output-scroll",
                                                ))
                                                .debug_selector(|| {
                                                    format!("cell-outputs-{}", self.id)
                                                })
                                                .w_full()
                                                .when_some(output_max_width, |div, max_width| {
                                                    div.max_w(max_width).overflow_x_scroll()
                                                })
                                                .when_some(output_max_height, |div, max_height| {
                                                    div.max_h(max_height).overflow_y_scroll()
                                                })
                                                .children(render_outputs(
                                                    &self.outputs,
                                                    window,
                                                    cx,
                                                )),
                                        ),
                                ),
                            ),
                    )
                },
            )
            // TODO: Move base cell render into trait impl so we don't have to repeat this
            .children(self.cell_position_spacer(false, window, cx))
    }
}

/// The outputs of a code cell, each beside the buttons that copy and open it.
fn render_outputs(
    outputs: &[Output],
    window: &mut Window,
    cx: &mut Context<CodeCell>,
) -> Vec<AnyElement> {
    let workspace = Workspace::for_window(window, cx).map(|workspace| workspace.downgrade());
    let mut rendered = Vec::with_capacity(outputs.len());
    for (index, output) in outputs.iter().enumerate() {
        let Some(content) = output.content(window, cx) else {
            continue;
        };
        let controls = workspace
            .clone()
            .and_then(|workspace| output.render_controls(workspace, window, cx));
        // A table that is wider than the box is scrolled to, not squeezed.
        let can_shrink = !matches!(output, Output::Table { .. });
        rendered.push(
            h_flex()
                .id(("cell-output", index))
                .w_full()
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .when(can_shrink, |content| content.min_w_0())
                        .child(content),
                )
                .children(controls)
                .into_any_element(),
        );
    }
    rendered
}

pub struct RawCell {
    id: CellId,
    metadata: CellMetadata,
    source: String,
    /// The lines as the file holds them.
    original_source: Vec<String>,
    attachments: Option<Arc<RawValue>>,
    selected: bool,
    cell_position: Option<CellPosition>,
}

impl RawCell {
    pub fn to_nbformat_cell(&self) -> nbformat::v4::Cell {
        nbformat::v4::Cell::Raw {
            id: self.id.clone(),
            metadata: self.metadata.clone(),
            source: self.original_source.clone(),
        }
    }
}

impl RenderableCell for RawCell {
    const CELL_TYPE: CellType = CellType::Raw;

    fn id(&self) -> &CellId {
        &self.id
    }

    fn cell_type(&self) -> CellType {
        CellType::Raw
    }

    fn metadata(&self) -> &CellMetadata {
        &self.metadata
    }

    fn source(&self) -> &String {
        &self.source
    }

    fn selected(&self) -> bool {
        self.selected
    }

    fn set_selected(&mut self, selected: bool) -> &mut Self {
        self.selected = selected;
        self
    }

    fn cell_position(&self) -> Option<&CellPosition> {
        self.cell_position.as_ref()
    }

    fn set_cell_position(&mut self, cell_position: CellPosition) -> &mut Self {
        self.cell_position = Some(cell_position);
        self
    }
}

impl Render for RawCell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            // TODO: Move base cell render into trait impl so we don't have to repeat this
            .children(self.cell_position_spacer(true, window, cx))
            .child(
                h_flex()
                    .w_full()
                    .pr_2()
                    .rounded_xs()
                    .items_start()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .bg(self.selected_bg_color(window, cx))
                    .child(self.gutter(window, cx))
                    .child(
                        div()
                            .flex()
                            .size_full()
                            .flex_1()
                            .p_3()
                            .font_ui(cx)
                            .text_size(TextSize::Default.rems(cx))
                            .child(self.source.clone()),
                    ),
            )
            // TODO: Move base cell render into trait impl so we don't have to repeat this
            .children(self.cell_position_spacer(false, window, cx))
    }
}
