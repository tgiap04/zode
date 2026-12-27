#![allow(unused, dead_code)]
use i18n::{Message, mark, t, tr, tr_message};
use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Range;
use std::time::{Duration, Instant};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use client::proto::ViewId;
use collections::{HashMap, HashSet};
use editor::{DisplayPoint, Editor, MultiBufferOffset};
use fs::MTime;
use futures::FutureExt;
use futures::future::Shared;
use futures::lock::Mutex;
use gpui::{
    AnyElement, App, Entity, EntityId, EventEmitter, FocusHandle, Focusable, KeyContext,
    ListScrollEvent, ListState, MouseButton, Point, Task, WeakEntity, actions, list, prelude::*,
};
use language::{Buffer, BufferEvent, Capability, Diff, DiskState, Language, LanguageRegistry};
use log;
use project::{Project, ProjectEntryId, ProjectItem as _, ProjectPath, WorktreeSettings};
use remote::RemoteConnectionOptions;
use settings::Settings as _;
use ui::{CommonAnimationExt, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::invalid_item_view::InvalidItemView;
use workspace::item::{ConflictPrompt, ItemEvent, SaveOptions, TabContentParams};
use workspace::notifications::NotificationId;
use workspace::searchable::SearchableItemHandle;
use workspace::{
    AutosaveSetting, Item, ItemHandle, Pane, ProjectItem, Toast, ToolbarItemLocation, Workspace,
    WorkspaceSettings,
};

use super::{Cell, CellEvent, CellPosition, MarkdownCellEvent, RenderableCell};

use nbformat::v4::{CellId, CellMetadata, CellType};
use serde::{Deserialize as _, Serialize as _};
use serde_json::{self, value::RawValue};
use uuid::Uuid;

use crate::components::{KernelPickerDelegate, KernelSelector};
use crate::kernels::{
    Kernel, KernelSession, KernelSpecification, KernelStatus, NativeRunningKernel,
    RemoteRunningKernel, RunningKernel, SshRunningKernel, WslRunningKernel, kernel_stopped_message,
};
use crate::notebook::MovementDirection;
use crate::notebook::cell::{
    CellOriginal, UNREADABLE_OUTPUT_MIME, normalized_source, source_lines,
};
use crate::outputs::OutputLimits;
use crate::repl_store::ReplStore;

use editor::actions::{Redo, Undo};
use picker::Picker;
use runtimelib::{ExecuteRequest, ExecutionState, JupyterMessage, JupyterMessageContent};
use ui::PopoverMenuHandle;
use zode_actions::editor::{MoveDown, MoveUp};
use zode_actions::notebook::{
    AddCodeBlock, AddMarkdownBlock, ClearOutputs, EnterCommandMode, EnterEditMode, InterruptKernel,
    MoveCellDown, MoveCellUp, NotebookMoveDown, NotebookMoveUp, RestartKernel, Run, RunAll,
    RunAndAdvance,
};

mod cell_history;
mod persistence;
mod save_turns;

use cell_history::{CellChange, CellHistory, HeldCell, run_count, stop_showing_run};
use save_turns::save_turn_of;

actions!(
    notebook,
    [
        /// Deletes the selected cell.
        DeleteCell,
        /// Takes back the last delete or conversion of a cell.
        UndoCellChange,
        /// Repeats the delete or conversion that was taken back.
        RedoCellChange,
        /// Turns the selected cell into a Markdown cell.
        ConvertToMarkdown,
        /// Turns the selected cell into a code cell.
        ConvertToCode,
        /// Adds a new code cell above the selected one.
        AddCodeBlockAbove,
        /// Adds a new Markdown cell above the selected one.
        AddMarkdownBlockAbove,
        /// Draws every SVG output that the notebook's file holds.
        DrawSvgOutputs,
    ]
);

/// Whether the notebook is in command mode (navigating cells) or edit mode (editing a cell).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotebookMode {
    Command,
    Edit,
}

#[derive(PartialEq, Eq)]
enum SelectionMode {
    SelectOnly,
    SelectAndMove,
}

pub(crate) const MAX_TEXT_BLOCK_WIDTH: f32 = 9999.0;
pub(crate) const SMALL_SPACING_SIZE: f32 = 8.0;
pub(crate) const MEDIUM_SPACING_SIZE: f32 = 12.0;
pub(crate) const LARGE_SPACING_SIZE: f32 = 16.0;
pub(crate) const GUTTER_WIDTH: f32 = 19.0;
pub(crate) const CODE_BLOCK_INSET: f32 = MEDIUM_SPACING_SIZE;
pub(crate) const CONTROL_SIZE: f32 = 20.0;

const CHANGED_WHILE_SAVING: &str = mark(
    "The notebook's file was changed somewhere else while it was \
     being saved. Save again to choose which version to keep.",
);

const OTHER_TAB_HAS_CHANGES: &str =
    mark("Another tab has unsaved changes to this file. Save or undo them first.");

const OVERWRITE_OTHER_TAB: ConflictPrompt = ConflictPrompt {
    message: mark(
        "Another tab has unsaved changes to this file. Do you want to write this notebook over them?",
    ),
    overwrite: mark("Overwrite Them"),
    discard: mark("Discard Mine"),
};

const OVERWRITE_DISK_AND_OTHER_TAB: ConflictPrompt = ConflictPrompt {
    message: mark(
        "This file has changed on disk, and another tab has unsaved changes to it. Do you want to write this notebook over both?",
    ),
    overwrite: mark("Overwrite Both"),
    discard: mark("Discard Mine"),
};

/// How long after its time an automatic save still counts as waiting. Past that
/// the workspace did not save, and has to be told of a change again.
const AUTOSAVE_OVERDUE: Duration = Duration::from_secs(1);

pub fn init(cx: &mut App) {
    workspace::register_project_item::<NotebookEditor>(cx);
    workspace::register_serializable_item::<NotebookEditor>(cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InsertPosition {
    Above,
    Below,
}

fn empty_cell_metadata() -> Option<CellMetadata> {
    serde_json::from_str("{}").log_err()
}

/// A cell with no outputs, as it would be read from a file.
fn nbformat_cell(
    kind: CellType,
    id: CellId,
    metadata: CellMetadata,
    source: &str,
) -> nbformat::v4::Cell {
    let source = source_lines(source);
    match kind {
        CellType::Code => nbformat::v4::Cell::Code {
            id,
            metadata,
            execution_count: None,
            source,
            outputs: Vec::new(),
        },
        CellType::Markdown => nbformat::v4::Cell::Markdown {
            id,
            metadata,
            source,
            attachments: None,
        },
        CellType::Raw => nbformat::v4::Cell::Raw {
            id,
            metadata,
            source,
        },
    }
}

/// A notebook with what `nbformat` cannot hold of it.
struct ParsedNotebook {
    notebook: nbformat::v4::Notebook,
    /// One for each cell.
    originals: Vec<CellOriginal>,
    layout: FileLayout,
    /// The ids of cells the file gives none. Every reading makes up new ones.
    made_up_ids: HashSet<CellId>,
}

impl ParsedNotebook {
    /// Gives cells the file has no id for the ids of the `shown` cells, given with
    /// their text, that they stand for: a cell is recognized by its id.
    fn keep_made_up_ids(&mut self, shown: &[(CellId, String)]) {
        if self.made_up_ids.is_empty() {
            return;
        }
        let cells = &mut self.notebook.cells;
        let is_same = |(shown, cell): &(&(CellId, String), &nbformat::v4::Cell)| {
            shown.1 == normalized_source(cell.source())
        };
        let same_at_start = shown.iter().zip(&*cells).take_while(is_same).count();
        let same_at_end = shown
            .iter()
            .rev()
            .zip(cells.iter().rev())
            .take(shown.len().min(cells.len()) - same_at_start)
            .take_while(is_same)
            .count();

        let mut taken: HashSet<CellId> = cells
            .iter()
            .map(|cell| cell.id().clone())
            .filter(|id| !self.made_up_ids.contains(id))
            .collect();
        // What lies between is matched by its place.
        let from_start = shown.len().min(cells.len()) - same_at_end;
        let pairs = (0..from_start)
            .map(|index| (index, index))
            .chain((1..=same_at_end).map(|index| (shown.len() - index, cells.len() - index)))
            .collect::<Vec<_>>();
        for (shown_index, index) in pairs {
            if let Some((shown_id, _)) = shown.get(shown_index)
                && let Some(cell) = cells.get_mut(index)
                && self.made_up_ids.contains(cell.id())
                && taken.insert(shown_id.clone())
            {
                let (nbformat::v4::Cell::Code { id, .. }
                | nbformat::v4::Cell::Markdown { id, .. }
                | nbformat::v4::Cell::Raw { id, .. }) = cell;
                *id = shown_id.clone();
            }
        }
    }
}

fn parse_notebook_text(content: &str) -> Result<ParsedNotebook> {
    let layout = FileLayout::of(content);
    if content.trim().is_empty() {
        return Ok(ParsedNotebook {
            notebook: nbformat::v4::Notebook {
                nbformat: 4,
                nbformat_minor: 5,
                cells: vec![],
                metadata: Default::default(),
            },
            originals: Vec::new(),
            layout,
            made_up_ids: HashSet::default(),
        });
    }

    let mut json: serde_json::Value = serde_json::from_str(content)?;
    // Version 3 has neither this list nor ids.
    let has_id: Vec<bool> = json
        .get("cells")
        .and_then(|cells| cells.as_array())
        .into_iter()
        .flatten()
        .map(|cell| cell.get("id").is_some_and(|id| !id.is_null()))
        .collect();
    let notebook = if prepare_for_parsing(&mut json) {
        nbformat::parse_notebook(&serde_json::to_string(&json)?)?
    } else {
        nbformat::parse_notebook(content)?
    };

    let is_version_4 = !matches!(notebook, nbformat::Notebook::V3(_));
    let notebook = match notebook {
        nbformat::Notebook::V4(notebook) => notebook,
        // 4.1 - 4.4 are converted to 4.5
        nbformat::Notebook::Legacy(legacy_notebook) => {
            // TODO: Decide if we want to mutate the notebook by including Cell IDs
            // and any other conversions
            nbformat::upgrade_legacy_notebook(legacy_notebook)?
        }
        nbformat::Notebook::V3(v3_notebook) => nbformat::upgrade_v3_notebook(v3_notebook)?,
    };
    let originals = if is_version_4 {
        read_originals(content, &notebook.cells)
    } else {
        vec![CellOriginal::default(); notebook.cells.len()]
    };
    let made_up_ids = notebook
        .cells
        .iter()
        .enumerate()
        .filter(|(index, _)| !has_id.get(*index).copied().unwrap_or_default())
        .map(|(_, cell)| cell.id().clone())
        .collect();

    Ok(ParsedNotebook {
        notebook,
        originals,
        layout,
        made_up_ids,
    })
}

/// A large notebook takes long enough to read to hold up the window.
fn parse_buffer(buffer: &Buffer, cx: &App) -> Task<Result<ParsedNotebook>> {
    let content = buffer.as_rope().clone();
    cx.background_spawn(async move { parse_notebook_text(&content.to_string()) })
}

/// Takes from the file's text what has to be written back as it is.
fn read_originals(content: &str, cells: &[nbformat::v4::Cell]) -> Vec<CellOriginal> {
    #[derive(serde::Deserialize)]
    struct OriginalNotebook<'a> {
        #[serde(borrow)]
        cells: Vec<&'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct OriginalCell<'a> {
        #[serde(borrow, default)]
        outputs: Option<&'a RawValue>,
        #[serde(borrow, default)]
        attachments: Option<&'a RawValue>,
    }

    let original_cells = serde_json::from_str::<OriginalNotebook>(content)
        .log_err()
        .map(|notebook| notebook.cells)
        .filter(|original_cells| original_cells.len() == cells.len());
    let Some(original_cells) = original_cells else {
        return vec![CellOriginal::default(); cells.len()];
    };
    let keep = |json: Option<&RawValue>| json.map(|json| Arc::from(json.to_owned()));
    original_cells
        .into_iter()
        .zip(cells)
        .map(|(original, cell)| {
            // Each on its own, so that one with a repeated key does not cost the
            // others their exact copy.
            let Some(original) = serde_json::from_str::<OriginalCell>(original.get()).log_err()
            else {
                return CellOriginal::default();
            };
            match cell {
                nbformat::v4::Cell::Code { .. } => CellOriginal {
                    outputs: keep(original.outputs),
                    attachments: None,
                },
                nbformat::v4::Cell::Markdown { .. } => CellOriginal::default(),
                nbformat::v4::Cell::Raw { .. } => CellOriginal {
                    outputs: None,
                    attachments: keep(original.attachments),
                },
            }
        })
        .collect()
}

/// Changes what nbformat cannot take as it is, and returns whether anything
/// changed.
fn prepare_for_parsing(json: &mut serde_json::Value) -> bool {
    match json.get("nbformat").and_then(|version| version.as_i64()) {
        Some(3) => bound_heading_levels(json),
        Some(4) => prepare_version_4(json),
        _ => false,
    }
}

/// nbformat repeats `#` as often as a version 3 heading's level says, so that a
/// negative or huge one takes all memory.
fn bound_heading_levels(json: &mut serde_json::Value) -> bool {
    let Some(worksheets) = json
        .get_mut("worksheets")
        .and_then(|worksheets| worksheets.as_array_mut())
    else {
        return false;
    };
    let levels = worksheets
        .iter_mut()
        .filter_map(|worksheet| worksheet.get_mut("cells")?.as_array_mut())
        .flatten()
        .filter_map(|cell| cell.get_mut("level"));

    let mut changed = false;
    for level in levels {
        let bounded = match (level.as_i64(), level.as_u64()) {
            (Some(level), _) => level.clamp(1, 6),
            (None, Some(_)) => 6,
            // Not a whole number, which nbformat rejects.
            (None, None) => continue,
        };
        if level.as_i64() != Some(bounded) {
            *level = bounded.into();
            changed = true;
        }
    }
    changed
}

/// Holds a cell's `scrolled` while nbformat, which only knows `true` and
/// `false`, cannot: the schema also allows `"auto"`.
const SET_ASIDE_SCROLLED: &str = "x-zode-scrolled";

/// Changes what nbformat would reject or lose in a version 4 file: cells with
/// no id, a `scrolled` that is not a boolean, and outputs it cannot read, which
/// it would drop without an error.
fn prepare_version_4(json: &mut serde_json::Value) -> bool {
    let Some(cells) = json.get_mut("cells").and_then(|cells| cells.as_array_mut()) else {
        return false;
    };

    let mut changed = false;
    for cell in cells {
        let Some(cell) = cell.as_object_mut() else {
            continue;
        };
        if !cell.contains_key("id") {
            cell.insert("id".to_string(), Uuid::new_v4().to_string().into());
            changed = true;
        }
        if let Some(metadata) = cell
            .get_mut("metadata")
            .and_then(|metadata| metadata.as_object_mut())
            && metadata
                .get("scrolled")
                .is_some_and(|scrolled| !scrolled.is_boolean())
            && let Some(scrolled) = metadata.remove("scrolled")
        {
            metadata.insert(SET_ASIDE_SCROLLED.to_string(), scrolled);
            changed = true;
        }
        let Some(outputs) = cell
            .get_mut("outputs")
            .and_then(|outputs| outputs.as_array_mut())
        else {
            continue;
        };
        for output in outputs {
            if nbformat::v4::Output::deserialize(&*output).is_err() {
                *output = serde_json::json!({
                    "output_type": "display_data",
                    "metadata": {},
                    "data": { UNREADABLE_OUTPUT_MIME: output.take() },
                });
                changed = true;
            }
        }
    }
    changed
}

/// Puts back what `prepare_version_4` set aside.
fn restore_set_aside(notebook: &mut serde_json::Value) {
    let Some(cells) = notebook
        .get_mut("cells")
        .and_then(|cells| cells.as_array_mut())
    else {
        return;
    };
    for cell in cells {
        if let Some(metadata) = cell
            .get_mut("metadata")
            .and_then(|metadata| metadata.as_object_mut())
            && let Some(scrolled) = metadata.remove(SET_ASIDE_SCROLLED)
        {
            metadata.insert("scrolled".to_string(), scrolled);
        }
        let outputs = cell
            .get_mut("outputs")
            .and_then(|outputs| outputs.as_array_mut())
            .into_iter()
            .flatten();
        for output in outputs {
            if let Some(original) = output
                .get_mut("data")
                .and_then(|data| data.get_mut(UNREADABLE_OUTPUT_MIME))
            {
                *output = original.take();
            }
        }
    }
}

/// How the file lays out its JSON. A save keeps it, so that it rewrites only
/// what changed.
#[derive(Clone)]
struct FileLayout {
    /// `None` for a file written on one line.
    indent: Option<String>,
    final_newline: bool,
}

/// The layout Jupyter writes.
impl Default for FileLayout {
    fn default() -> Self {
        Self {
            indent: Some(" ".to_string()),
            final_newline: true,
        }
    }
}

impl FileLayout {
    fn of(content: &str) -> Self {
        let json = content.trim_end();
        if json.is_empty() {
            return Self::default();
        }
        Self {
            indent: json.lines().nth(1).map(|line| {
                line.chars()
                    .take_while(|character| matches!(character, ' ' | '\t'))
                    .collect()
            }),
            final_newline: content.ends_with('\n'),
        }
    }
}

/// A notebook's JSON, with some of it taken over from the file as text.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum NotebookJson<'a> {
    Value(&'a serde_json::Value),
    Original(&'a RawValue),
    Cells(Vec<BTreeMap<&'a str, NotebookJson<'a>>>),
}

impl<'a> NotebookJson<'a> {
    fn fields(value: &'a serde_json::Value) -> BTreeMap<&'a str, Self> {
        value
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.as_str(), Self::Value(value)))
            .collect()
    }
}

/// Jupyter writes sorted keys; matching it keeps a save from reordering the file.
/// `originals` has one entry for each cell.
fn serialize_notebook(
    notebook: &nbformat::v4::Notebook,
    originals: &[CellOriginal],
    layout: &FileLayout,
) -> Result<String> {
    let mut value = serde_json::to_value(notebook)?;
    // nbformat's types write these absent fields as `null`, which the notebook
    // schema rejects.
    for (section, field) in [
        ("kernelspec", "language"),
        ("language_info", "codemirror_mode"),
        ("language_info", "version"),
    ] {
        if let Some(section) = value
            .get_mut("metadata")
            .and_then(|metadata| metadata.get_mut(section))
            .and_then(|section| section.as_object_mut())
            && section.get(field).is_some_and(|value| value.is_null())
        {
            section.remove(field);
        }
    }
    restore_set_aside(&mut value);
    value.sort_all_objects();

    let cells = value
        .get("cells")
        .and_then(|cells| cells.as_array())
        .context(mark("a notebook has cells"))?
        .iter()
        .zip(originals)
        .map(|(cell, original)| {
            let mut cell = NotebookJson::fields(cell);
            for (key, original) in [
                ("outputs", &original.outputs),
                ("attachments", &original.attachments),
            ] {
                if let Some(original) = original {
                    cell.insert(key, NotebookJson::Original(original));
                }
            }
            cell
        })
        .collect();
    let mut value = NotebookJson::fields(&value);
    value.insert("cells", NotebookJson::Cells(cells));

    let mut output = match &layout.indent {
        Some(indent) => {
            let mut output = Vec::new();
            let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
            value.serialize(&mut serde_json::Serializer::with_formatter(
                &mut output,
                formatter,
            ))?;
            output
        }
        None => serde_json::to_vec(&value)?,
    };
    if layout.final_newline {
        output.push(b'\n');
    }
    Ok(String::from_utf8(output)?)
}

pub struct NotebookEditor {
    languages: Arc<LanguageRegistry>,
    project: Entity<Project>,
    worktree_id: project::WorktreeId,
    focus_handle: FocusHandle,
    notebook_item: Entity<NotebookItem>,
    notebook_language: Shared<Task<Option<Arc<Language>>>>,
    remote_id: Option<ViewId>,
    cell_list: ListState,
    /// Changed by what the user does to enter or leave a cell, and by nothing
    /// else. Where the keyboard happens to be says nothing about it: the
    /// workspace hands it to the notebook after every prompt and change of tab.
    notebook_mode: NotebookMode,
    selected_cell_index: usize,
    /// Has the keyboard in edit mode when the selected cell has no editor, so
    /// that the letters still being typed are not taken for commands.
    idle_focus_handle: FocusHandle,
    cell_order: Vec<CellId>,
    /// Bumped by every change that no cell's buffer records.
    change_count: usize,
    saved_change_count: usize,
    /// When the workspace was last told of a change that no save has begun to
    /// write since.
    edit_reported_at: Option<Instant>,
    /// Reads the file's newer contents.
    follow_task: Task<()>,
    /// Why the file's newer contents could not be shown.
    load_error: Option<Message>,
    cell_map: HashMap<CellId, Cell>,
    /// Images attached to cells that are not Markdown at the moment. Only a
    /// Markdown cell can write them to the file.
    set_aside_attachments: HashMap<CellId, serde_json::Value>,
    cell_history: CellHistory,
    kernel: Kernel,
    kernel_specification: Option<KernelSpecification>,
    execution_requests: HashMap<String, CellId>,
    /// Whether the user picked the kernel, rather than the notebook's metadata.
    kernel_chosen: bool,
    /// What the current kernel reports to.
    kernel_relay: Option<Entity<KernelRelay>>,
    workspace: Option<WeakEntity<Workspace>>,
    /// Runs asked for while the kernel was still starting.
    pending_requests: Vec<JupyterMessage>,
    kernel_picker_handle: PopoverMenuHandle<Picker<KernelPickerDelegate>>,
}

impl NotebookEditor {
    pub fn new(
        project: Entity<Project>,
        notebook_item: Entity<NotebookItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        let languages = project.read(cx).languages().clone();
        let language_name = notebook_item.read(cx).language_name();
        let worktree_id = notebook_item.read(cx).project_path.worktree_id;
        let buffer = notebook_item.read(cx).buffer.clone();

        let notebook_language = notebook_item.read(cx).notebook_language();
        let notebook_language = cx
            .spawn_in(window, async move |_, _| notebook_language.await)
            .shared();

        let cells = notebook_item.read(cx).notebook.cells.clone();
        let originals = notebook_item.read(cx).originals.clone();

        let mut editor = Self {
            project,
            languages,
            worktree_id,
            focus_handle: focus_handle.clone(),
            notebook_item: notebook_item.clone(),
            notebook_language,
            remote_id: None,
            cell_list: ListState::new(0, gpui::ListAlignment::Top, px(1000.)),
            notebook_mode: NotebookMode::Command,
            selected_cell_index: 0,
            idle_focus_handle: cx.focus_handle(),
            cell_order: Vec::new(),
            change_count: 0,
            saved_change_count: 0,
            edit_reported_at: None,
            follow_task: Task::ready(()),
            load_error: None,
            cell_map: HashMap::default(),
            set_aside_attachments: HashMap::default(),
            cell_history: CellHistory::default(),
            kernel: Kernel::Shutdown,
            kernel_specification: None,
            execution_requests: HashMap::default(),
            kernel_chosen: false,
            kernel_relay: None,
            workspace: None,
            pending_requests: Vec::new(),
            kernel_picker_handle: PopoverMenuHandle::default(),
        };
        editor.load_cells(&cells, &originals, window, cx);
        editor.refresh_language(cx);

        cx.subscribe(&notebook_item, |this, _item, _event, cx| {
            this.refresh_language(cx);
        })
        .detach();
        cx.subscribe_in(&buffer, window, Self::on_buffer_event)
            .detach();
        // Whoever was typing in a cell goes on typing there when the keyboard
        // comes back to the notebook. This is heard while a frame is drawn, and
        // a focus moved then would not be drawn again.
        cx.on_focus(&focus_handle, window, |_, window, cx| {
            cx.defer_in(window, |this, window, cx| {
                if this.notebook_mode == NotebookMode::Edit && this.focus_handle.is_focused(window)
                {
                    this.focus_selected_cell(window, cx);
                }
            });
        })
        .detach();
        // A kernel does not outlive its notebook, which may go together with its
        // window.
        cx.on_release(|this, cx| {
            if let Kernel::RunningKernel(kernel) = &mut this.kernel {
                kernel.force_shutdown(cx).detach_and_log_err(cx);
            }
        })
        .detach();
        cx.on_app_quit(|this, _| match &mut this.kernel {
            Kernel::RunningKernel(kernel) => kernel.kill(),
            _ => Task::ready(()),
        })
        .detach();

        editor
    }

    /// Shows these cells. Those shown already keep their editors, and with them
    /// the cursor and the undo history.
    fn load_cells(
        &mut self,
        cells: &[nbformat::v4::Cell],
        originals: &[CellOriginal],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut shown_cells = std::mem::take(&mut self.cell_map);
        self.cell_order = Vec::with_capacity(cells.len());
        self.set_aside_attachments = HashMap::default();
        let mut limits = OutputLimits::from_file();
        for (cell, original) in cells.iter().zip(originals) {
            let shown_cell = shown_cells
                .remove(cell.id())
                .filter(|shown| shown.reload(cell, original, &mut limits, window, cx));
            let entity = match shown_cell {
                Some(shown_cell) => shown_cell,
                None => self.create_cell(cell, original.clone(), &mut limits, window, cx),
            };
            self.cell_order.push(cell.id().clone());
            self.cell_map.insert(cell.id().clone(), entity);
        }
        self.splice_cell_list(0..self.cell_list.item_count(), self.cell_order.len(), cx);
    }

    /// Tells the list that `count` cells of `cell_order` took the place of those
    /// in `replaced`.
    fn splice_cell_list(&self, replaced: Range<usize>, count: usize, cx: &App) {
        let start = replaced.start;
        // The list goes on drawing the cell with the keyboard once it is scrolled
        // out of sight. Not drawn, it would lose the keyboard to command mode.
        let focus_handles = self.cell_order.iter().skip(start).take(count).map(|id| {
            let editor = self.cell_map.get(id)?.editor(cx)?;
            Some(editor.focus_handle(cx))
        });
        self.cell_list.splice_focusable(replaced, focus_handles);
    }

    /// Builds a cell and listens to it. Every cell the editor holds comes from here.
    fn create_cell(
        &mut self,
        cell: &nbformat::v4::Cell,
        original: CellOriginal,
        limits: &mut OutputLimits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Cell {
        let entity = Cell::load(
            cell,
            original,
            &self.languages,
            self.notebook_language.clone(),
            limits,
            window,
            cx,
        );

        match &entity {
            Cell::Code(code_cell) => {
                cx.subscribe_in(
                    code_cell,
                    window,
                    |this, _cell, event, window, cx| match event {
                        CellEvent::Run(cell_id) => this.execute_cell(cell_id.clone(), window, cx),
                        CellEvent::FocusedIn(cell_id) => this.select_cell_by_id(cell_id, cx),
                    },
                )
                .detach();
            }
            Cell::Markdown(markdown_cell) => {
                cx.subscribe(
                    markdown_cell,
                    |_this, cell, event: &MarkdownCellEvent, cx| match event {
                        // Running is handled by the action; either way the
                        // rendered text has to catch up with the editor.
                        MarkdownCellEvent::FinishedEditing | MarkdownCellEvent::Run(_) => {
                            cell.update(cx, |cell, cx| {
                                cell.reparse_markdown(cx);
                            });
                        }
                    },
                )
                .detach();
            }
            Cell::Raw(_) => {}
        }

        if let Some(cell_editor) = entity.editor(cx).cloned() {
            let read_only = !self.can_edit(cx);
            cell_editor.update(cx, |editor, _| editor.set_read_only(read_only));
            let cell_id = cell.id().clone();
            cx.subscribe_in(
                &cell_editor,
                window,
                move |this, _editor, event, window, cx| match event {
                    editor::EditorEvent::Focused => this.select_cell_by_id(&cell_id, cx),
                    editor::EditorEvent::BufferEdited => {
                        this.cell_text_changed(window, cx);
                        this.report_edit(cx);
                    }
                    editor::EditorEvent::DirtyChanged => this.cell_text_changed(window, cx),
                    _ => {}
                },
            )
            .detach();
        }

        entity
    }

    fn refresh_language(&mut self, cx: &mut Context<Self>) {
        let notebook_language = self.notebook_item.read(cx).notebook_language();
        let task = cx.spawn(async move |this, cx| {
            let language = notebook_language.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    for cell in this.cell_map.values() {
                        if let Cell::Code(code_cell) = cell {
                            code_cell.update(cx, |cell, cx| {
                                cell.set_language(language.clone(), cx);
                            });
                        }
                    }
                });
            }
            language
        });
        self.notebook_language = task.shared();
    }

    fn can_edit(&self, cx: &App) -> bool {
        self.capability(cx).editable()
    }

    fn has_unsaved_changes(&self, cx: &App) -> bool {
        self.change_count != self.saved_change_count
            || self.cell_map.values().any(|cell| cell.is_dirty(cx))
    }

    /// Records a change that would alter the saved file without editing any
    /// cell's text: cells added, removed, moved or converted, and outputs.
    fn record_change(&mut self, cx: &mut Context<Self>) {
        self.change_count += 1;
        self.sync_dirty_state(cx);
        self.report_edit(cx);
    }

    /// Records a change that a kernel made, not the user. Every edit starts the
    /// wait before an automatic save anew, so a cell that keeps printing would
    /// put it off for as long as it runs.
    fn record_output_change(&mut self, cx: &mut Context<Self>) {
        if !self.is_save_waiting(cx) {
            self.record_change(cx);
            return;
        }
        self.change_count += 1;
        self.sync_dirty_state(cx);
    }

    fn report_edit(&mut self, cx: &mut Context<Self>) {
        self.edit_reported_at = Some(cx.background_executor().now());
        cx.emit(ItemEvent::Edit);
    }

    /// Whether the workspace is about to save the last reported edit by itself.
    fn is_save_waiting(&self, cx: &App) -> bool {
        let Some(reported_at) = self.edit_reported_at else {
            return false;
        };
        let project_path = &self.notebook_item.read(cx).project_path;
        let settings = WorkspaceSettings::get(Some(project_path.into()), cx);
        let AutosaveSetting::AfterDelay { milliseconds } = settings.autosave else {
            return false;
        };
        let waited = cx.background_executor().now() - reported_at;
        waited < Duration::from_millis(milliseconds.0).saturating_add(AUTOSAVE_OVERDUE)
    }

    /// Undoing the last change leaves nothing to keep from the newer text the
    /// buffer may hold by now.
    fn cell_text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_dirty_state(cx);
        if !self.has_unsaved_changes(cx) {
            self.follow_buffer(window, cx);
        }
    }

    fn sync_dirty_state(&mut self, cx: &mut Context<Self>) {
        let has_unsaved_changes = self.has_unsaved_changes(cx);
        self.notebook_item.update(cx, |item, _| {
            item.has_unsaved_changes = has_unsaved_changes;
        });
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    pub fn to_notebook(&self, cx: &App) -> nbformat::v4::Notebook {
        let cells: Vec<nbformat::v4::Cell> = self
            .cell_order
            .iter()
            .filter_map(|cell_id| {
                self.cell_map
                    .get(cell_id)
                    .map(|cell| cell.to_nbformat_cell(cx))
            })
            .collect();

        let metadata = self.notebook_item.read(cx).notebook.metadata.clone();

        nbformat::v4::Notebook {
            metadata,
            nbformat: 4,
            nbformat_minor: 5,
            cells,
        }
    }

    /// In the order of the cells `to_notebook` gives.
    fn cell_originals(&self, cx: &App) -> Vec<CellOriginal> {
        self.cell_order
            .iter()
            .filter_map(|cell_id| Some(self.cell_map.get(cell_id)?.original(cx)))
            .collect()
    }

    fn on_buffer_event(
        &mut self,
        _buffer: &Entity<Buffer>,
        event: &BufferEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            BufferEvent::FileHandleChanged => self.follow_file(cx),
            BufferEvent::Reloaded | BufferEvent::Saved => self.follow_buffer(window, cx),
            BufferEvent::CapabilityChanged => {
                let read_only = !self.can_edit(cx);
                for cell in self.cell_map.values() {
                    if let Some(editor) = cell.editor(cx).cloned() {
                        editor.update(cx, |editor, _| editor.set_read_only(read_only));
                    }
                }
                cx.emit(ItemEvent::UpdateTab);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Takes over the file's new name and place after a rename or a save elsewhere.
    fn follow_file(&mut self, cx: &mut Context<Self>) {
        let buffer = self.notebook_item.read(cx).buffer.clone();
        let mtime = disk_mtime(buffer.read(cx));
        self.notebook_item.update(cx, |item, _| {
            if mtime == item.baseline.mtime {
                item.baseline.superseded_mtime = None;
            }
        });
        if let Some(project_path) = buffer.read(cx).project_path(cx) {
            self.worktree_id = project_path.worktree_id;
            self.notebook_item
                .update(cx, |item, _| item.project_path = project_path);
        }
        cx.emit(ItemEvent::UpdateTab);
        cx.emit(ItemEvent::UpdateBreadcrumbs);
        cx.notify();
    }

    /// Shows what the buffer now holds, unless that would discard cells or
    /// running work. Those stay, and saving them asks first.
    fn follow_buffer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let item = self.notebook_item.read(cx);
        let buffer = item.buffer.read(cx);
        if buffer.version() == item.baseline.buffer_version {
            let mtime = buffer.saved_mtime();
            self.notebook_item
                .update(cx, |item, _| item.baseline.mtime = mtime);
            return;
        }
        // Cells that stay need the text read only to take back what was said of it.
        let keeps_its_cells = self.keeps_its_cells(cx);
        let baseline = DiskBaseline::of(buffer);
        let parsed =
            (!keeps_its_cells || self.load_error.is_some()).then(|| parse_buffer(buffer, cx));
        if keeps_its_cells {
            cx.emit(ItemEvent::UpdateTab);
        }
        let Some(parsed) = parsed else {
            return;
        };
        self.follow_task = cx.spawn_in(window, async move |this, cx| {
            let parsed = parsed.await;
            // Nothing to show once the notebook is closed.
            this.update_in(cx, |this, window, cx| {
                this.follow_parsed(parsed, baseline, window, cx)
            })
            .ok();
        });
    }

    fn follow_parsed(
        &mut self,
        parsed: Result<ParsedNotebook>,
        baseline: DiskBaseline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item = self.notebook_item.read(cx);
        if item.baseline.buffer_version == baseline.buffer_version {
            return;
        }
        if item.buffer.read(cx).version() != baseline.buffer_version {
            cx.emit(ItemEvent::UpdateTab);
            return;
        }
        if self.keeps_its_cells(cx) {
            if parsed.is_ok() && self.load_error.take().is_some() {
                cx.notify();
            }
            cx.emit(ItemEvent::UpdateTab);
            return;
        }
        match parsed {
            Ok(parsed) => self.show_notebook(parsed, baseline, window, cx),
            Err(error) => self.report_unreadable(error, cx),
        }
    }

    /// Whether showing newer text would discard changes or running work.
    fn keeps_its_cells(&self, cx: &App) -> bool {
        self.has_unsaved_changes(cx) || !self.execution_requests.is_empty()
    }

    fn report_unreadable(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.load_error = Some(tr_message!(
            "The file changed and can no longer be read as a notebook: {error}",
            error = Message::of(&error)
        ));
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    /// Replaces the cells with `parsed`, which is what the buffer held at `baseline`.
    fn show_notebook(
        &mut self,
        mut parsed: ParsedNotebook,
        baseline: DiskBaseline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.edit_cursor(cx);
        let selected_id = self.cell_order.get(self.selected_cell_index).cloned();
        let mut scroll_top = self.cell_list.logical_scroll_top();
        let top_id = self.cell_order.get(scroll_top.item_ix).cloned();
        let shown: Vec<_> = self
            .cell_order
            .iter()
            .filter_map(|id| Some((id.clone(), self.cell_map.get(id)?.current_source(cx))))
            .collect();
        parsed.keep_made_up_ids(&shown);

        self.abandon_runs(cx);
        self.load_cells(&parsed.notebook.cells, &parsed.originals, window, cx);
        // What was taken out belongs to the notebook that was shown before.
        self.cell_history.clear();
        if let Some(index) = top_id.and_then(|id| self.cell_index(&id)) {
            scroll_top.item_ix = index;
        }
        self.cell_list.scroll_to(scroll_top);
        self.notebook_item.update(cx, |item, _| {
            item.baseline = baseline;
            item.notebook = parsed.notebook;
            item.originals = parsed.originals;
            item.layout = parsed.layout;
        });
        self.selected_cell_index = selected_id
            .and_then(|selected| self.cell_index(&selected))
            .unwrap_or_else(|| {
                self.selected_cell_index
                    .min(self.cell_order.len().saturating_sub(1))
            });
        self.saved_change_count = self.change_count;
        self.load_error = None;
        self.refresh_language(cx);
        if let Some(cursor) = cursor {
            self.restore_cursor(cursor, window, cx);
        }
        self.sync_dirty_state(cx);
    }

    /// Whether the buffer has unsaved text that this notebook did not put there.
    fn holds_text_of_another_tab(&self, cx: &App) -> bool {
        let item = self.notebook_item.read(cx);
        let buffer = item.buffer.read(cx);
        buffer.is_dirty() && item.own_unsaved_version.as_ref() != Some(&buffer.version())
    }

    /// Whether the file is no longer the one these cells came from.
    fn file_changed_on_disk(&self, cx: &App) -> bool {
        let item = self.notebook_item.read(cx);
        let Some(mtime) = disk_mtime(item.buffer.read(cx)) else {
            return false;
        };
        Some(mtime) != item.baseline.mtime && Some(mtime) != item.baseline.superseded_mtime
    }

    /// The cells in their order and the state of their texts: what changes when
    /// the user edits the notebook by hand.
    fn text_versions(&self, cx: &App) -> Vec<(CellId, Option<(EntityId, clock::Global)>)> {
        self.cell_order
            .iter()
            .map(|cell_id| {
                let buffer = self
                    .cell_map
                    .get(cell_id)
                    .and_then(|cell| cell.editor(cx))
                    .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
                let version = buffer.map(|buffer| (buffer.entity_id(), buffer.read(cx).version()));
                (cell_id.clone(), version)
            })
            .collect()
    }

    fn cell_index(&self, cell_id: &CellId) -> Option<usize> {
        self.cell_order.iter().position(|id| id == cell_id)
    }

    /// Where the user is typing, in edit mode. The keyboard may be elsewhere at
    /// the moment, with a prompt or another window.
    fn edit_cursor(&self, cx: &mut Context<Self>) -> Option<CellCursor> {
        if self.notebook_mode != NotebookMode::Edit {
            return None;
        }
        let index = self.selected_cell_index;
        let cell_id = self.cell_order.get(index).cloned();
        let editor = self
            .get_selected_cell()
            .and_then(|cell| cell.editor(cx).cloned());
        let (text, offset) = match &editor {
            Some(editor) => editor.update(cx, |editor, cx| {
                let snapshot = editor.display_snapshot(cx);
                let cursor = editor.selections.newest::<MultiBufferOffset>(&snapshot);
                (editor.text(cx), cursor.head().0)
            }),
            None => (String::new(), 0),
        };
        Some(CellCursor {
            editor,
            cell_id,
            index,
            text,
            offset,
        })
    }

    /// Puts the cursor back into the cell it was in before the cells were
    /// replaced, or into the one now in its place. The mode stays the user's.
    fn restore_cursor(&mut self, cursor: CellCursor, window: &mut Window, cx: &mut Context<Self>) {
        let had_keyboard = self.focus_handle.is_focused(window)
            || self.idle_focus_handle.is_focused(window)
            || cursor
                .editor
                .as_ref()
                .is_some_and(|editor| editor.focus_handle(cx).contains_focused(window, cx));
        let index = cursor.cell_id.as_ref().and_then(|id| self.cell_index(id));
        let nearest = index.unwrap_or(cursor.index);
        let target = (nearest..self.cell_order.len())
            .chain((0..nearest.min(self.cell_order.len())).rev())
            .find_map(|index| {
                let editor = self.cell_map.get(self.cell_order.get(index)?)?.editor(cx)?;
                Some((index, editor.clone()))
            });
        if let Some((index, editor)) = target {
            self.selected_cell_index = index;
            if cursor.editor.as_ref() != Some(&editor) {
                editor.update(cx, |editor, cx| {
                    let text = editor.text(cx);
                    let unchanged = cursor
                        .text
                        .bytes()
                        .zip(text.bytes())
                        .take(cursor.offset)
                        .take_while(|(before, now)| before == now)
                        .count();
                    let offset = MultiBufferOffset(text.floor_char_boundary(unchanged));
                    editor.change_selections(Default::default(), window, cx, |selections| {
                        selections.select_ranges([offset..offset]);
                    });
                });
            }
        }
        // A notebook in a tab behind, or under a prompt, takes the keyboard from
        // nobody. It goes to the cell when it comes back.
        if had_keyboard {
            self.focus_selected_cell(window, cx);
        } else {
            self.sync_markdown_editing(cx);
        }
    }

    fn cell_buffers(&self, cx: &App) -> Vec<Entity<Buffer>> {
        self.cell_map
            .values()
            .filter_map(|cell| cell.editor(cx)?.read(cx).buffer().read(cx).as_singleton())
            .collect()
    }

    /// Writes the notebook through the project, so that it lands on whichever
    /// machine holds the files. Nothing counts as saved until the write succeeds.
    fn write_notebook(
        &mut self,
        project: Entity<Project>,
        save_as: Option<ProjectPath>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if save_as.is_none() && !self.can_edit(cx) {
            return Task::ready(Err(anyhow::anyhow!(mark("This notebook is read-only"))));
        }
        let buffer = self.notebook_item.read(cx).buffer.clone();
        let is_copy = save_as.is_some();
        // A conflict there is now is one the user was asked about, and answered
        // by overwriting. Nobody was asked about one that shows later.
        let told_of_conflict = !is_copy && self.has_conflict(cx);
        let known_version = buffer.read(cx).version();
        let told_mtime = told_of_conflict
            .then(|| disk_mtime(buffer.read(cx)))
            .flatten();
        // Without changes of its own, the notebook has nothing to put in the
        // place of text it does not show.
        let shows_older_text = !is_copy
            && !told_of_conflict
            && known_version != self.notebook_item.read(cx).baseline.buffer_version;
        // A copy takes the file's text along, and nobody is asked about replacing it.
        if (is_copy || shows_older_text) && self.holds_text_of_another_tab(cx) {
            return Task::ready(Err(anyhow::anyhow!(OTHER_TAB_HAS_CHANGES)));
        }
        if shows_older_text {
            let reason = match &self.load_error {
                Some(load_error) => load_error.clone(),
                None => CHANGED_WHILE_SAVING.into(),
            };
            return Task::ready(Err(anyhow::anyhow!(reason)));
        }
        let fs = project.read(cx).fs().clone();
        self.edit_reported_at = None;
        let save_turn = self.notebook_item.read(cx).save_turn.clone();
        let turn = save_turn.try_lock_owned();

        cx.spawn(async move |this, cx| {
            let _turn = match turn {
                Some(turn) => turn,
                None => save_turn.lock_owned().await,
            };
            let (new_contents, change_count, saved_versions, replaced_version) =
                this.update(cx, |this, cx| {
                    let item = this.notebook_item.read(cx);
                    let version = buffer.read(cx).version();
                    anyhow::ensure!(
                        version == known_version || version == item.baseline.buffer_version,
                        CHANGED_WHILE_SAVING
                    );
                    // Taken now, so that typing done while the write is in flight
                    // stays unsaved.
                    let saved_versions: Vec<_> = this
                        .cell_buffers(cx)
                        .into_iter()
                        .map(|buffer| {
                            let version = buffer.read(cx).version();
                            (buffer, version)
                        })
                        .collect();
                    // Writing unchanged cells anew could still change the file, which
                    // may be of an older version or laid out in another way. The
                    // buffer can also hold text that is in no file yet.
                    let up_to_date = version == item.baseline.buffer_version
                        && !this.has_unsaved_changes(cx)
                        && !buffer.read(cx).is_dirty();
                    let new_contents = (!up_to_date).then(|| {
                        (
                            this.to_notebook(cx),
                            this.cell_originals(cx),
                            item.layout.clone(),
                        )
                    });
                    Ok((new_contents, this.change_count, saved_versions, version))
                })??;

            let mut diff = None;
            let mut written = None;
            if let Some((notebook, originals, layout)) = new_contents {
                let (notebook, originals, json) = cx
                    .background_spawn(async move {
                        let json = serialize_notebook(&notebook, &originals, &layout)
                            .context(mark("Failed to serialize notebook"))?;
                        anyhow::Ok((notebook, originals, json))
                    })
                    .await?;
                // The buffer never lets go of text it once held, so replacing all of
                // it would keep one more copy of the notebook with every save.
                let changes = buffer.read_with(cx, |buffer, cx| buffer.diff(json, cx));
                diff = Some(changes.await);
                written = Some((notebook.cells, originals));
            }

            // A local project hears of a change some time after it happened, so
            // the file itself is asked, as late as can be. What happens to it
            // between this look and the write goes unseen.
            let local_path = buffer.read_with(cx, |buffer, cx| {
                Some(buffer.file()?.as_local()?.abs_path(cx))
            });
            let time_of_local_file = match &local_path {
                Some(path) if !is_copy => fs
                    .metadata(path)
                    .await
                    .context(mark("Failed to look at the notebook's file before saving"))?
                    .map(|metadata| metadata.mtime),
                _ => None,
            };

            let (save, mtime_before_save, own_text) = this.update(cx, |this, cx| {
                anyhow::ensure!(
                    buffer.read(cx).version() == replaced_version,
                    CHANGED_WHILE_SAVING
                );
                let mtime_before_save = disk_mtime(buffer.read(cx));
                let baseline = this.notebook_item.read(cx).baseline.clone();
                if !is_copy {
                    let is_local = local_path.is_some();
                    let time_on_disk = if is_local {
                        time_of_local_file
                    } else {
                        mtime_before_save
                    };
                    // The file also moves on when the save before this one finishes,
                    // and a project on another machine reports that late.
                    let is_known = time_on_disk.is_none()
                        || time_on_disk == baseline.mtime
                        || time_on_disk == buffer.read(cx).saved_mtime()
                        || (told_of_conflict && time_on_disk == told_mtime)
                        || (!is_local && time_on_disk == baseline.superseded_mtime);
                    anyhow::ensure!(is_known, CHANGED_WHILE_SAVING);
                }
                let transaction = diff.and_then(|diff| {
                    buffer.update(cx, |buffer, cx| {
                        let line_ending = buffer.line_ending();
                        // Alone in the history, this text can be taken back alone
                        // should the write fail.
                        buffer.finalize_last_transaction();
                        let transaction = buffer.apply_diff(
                            Diff {
                                line_ending,
                                ..diff
                            },
                            cx,
                        );
                        buffer.finalize_last_transaction();
                        transaction
                    })
                });
                let written_version = buffer.read(cx).version();
                // The cells and the buffer agree from here, so the save's own events
                // are not news.
                this.notebook_item.update(cx, |item, _| {
                    item.baseline.buffer_version = written_version.clone();
                    if transaction.is_some() {
                        item.own_unsaved_version = Some(written_version.clone());
                    }
                });
                let save = project.update(cx, |project, cx| match save_as {
                    Some(path) => project.save_buffer_as(buffer.clone(), path, cx),
                    None => project.save_buffer(buffer.clone(), cx),
                });
                let own_text = transaction.map(|transaction| UnwrittenText {
                    transaction,
                    written_version,
                    replaced_baseline: (replaced_version == baseline.buffer_version)
                        .then_some(baseline.buffer_version),
                });
                Ok((save, mtime_before_save, own_text))
            })??;
            // The next save waits for this one to finish. Before that it could not
            // tell the time this one gives the file from a change by someone else.
            if let Err(error) = save.await {
                if let Some(own_text) = own_text {
                    let restored_version = own_text.take_back(&buffer, cx);
                    // Nothing to set right once the notebook is closed.
                    this.update(cx, |this, cx| {
                        this.notebook_item.update(cx, |item, _| {
                            if let Some(restored_version) = restored_version {
                                item.baseline.buffer_version = restored_version;
                            }
                            item.own_unsaved_version = None;
                        });
                        cx.emit(ItemEvent::UpdateTab);
                    })
                    .ok();
                }
                return Err(error);
            }

            this.update(cx, |this, cx| {
                if is_copy {
                    this.follow_read_only_setting(cx);
                }
                this.saved_change_count = change_count;
                this.load_error = None;
                for (cell_buffer, version) in saved_versions {
                    cell_buffer.update(cx, |buffer, cx| buffer.did_save(version, None, cx));
                }
                let saved_mtime = buffer.read(cx).saved_mtime();
                this.notebook_item.update(cx, |item, _| {
                    if let Some((cells, originals)) = written {
                        item.notebook.cells = cells;
                        item.originals = originals;
                    }
                    item.baseline.mtime = saved_mtime;
                    item.baseline.superseded_mtime = mtime_before_save;
                    item.own_unsaved_version = None;
                });
                this.follow_file(cx);
                this.sync_dirty_state(cx);
            })
        })
    }

    /// Decides anew whether the notebook can be edited, now that it has moved to
    /// another path.
    fn follow_read_only_setting(&mut self, cx: &mut Context<Self>) {
        self.notebook_item
            .read(cx)
            .buffer
            .clone()
            .update(cx, |buffer, cx| {
                let Some(file) = buffer.file() else {
                    return;
                };
                // Set by whoever shares the project, whatever the path.
                if buffer.capability() == Capability::ReadOnly {
                    return;
                }
                let location = settings::SettingsLocation {
                    worktree_id: file.worktree_id(cx),
                    path: file.path().as_ref(),
                };
                let settings = WorktreeSettings::get(Some(location), cx);
                // A file opened on its own is its worktree's root, with an empty path.
                let is_read_only = if file.path().is_empty() {
                    settings.is_std_path_read_only(&file.full_path(cx))
                } else {
                    settings.is_path_read_only(file.path())
                };
                let capability = if is_read_only {
                    Capability::Read
                } else {
                    Capability::ReadWrite
                };
                buffer.set_capability(capability, cx);
            });
    }

    /// The kernel the notebook asks for: the one in use, the one it names, or
    /// one for its language. Never an unrelated one, which would take the code
    /// for something else.
    fn matching_kernel(&self, cx: &App) -> Option<KernelSpecification> {
        if let Some(kernel) = &self.kernel_specification {
            return Some(kernel.clone());
        }

        let store = ReplStore::global(cx);
        let store = store.read(cx);
        let item = self.notebook_item.read(cx);
        let worktree_id = self.worktree_id;
        let project = self.project.read(cx);
        // A remote project's code must not run on this machine. WSL is this machine.
        let elsewhere = project.is_remote()
            && !matches!(
                project.remote_connection_options(cx),
                Some(RemoteConnectionOptions::Wsl(_))
            );
        let usable = || {
            store
                .kernel_specifications_for_worktree(worktree_id)
                .filter(move |kernel| {
                    kernel.has_ipykernel()
                        && (!elsewhere
                            || matches!(
                                kernel,
                                KernelSpecification::SshRemote(_)
                                    | KernelSpecification::JupyterServer(_)
                            ))
                })
        };
        let preference = |kernel: &&KernelSpecification| {
            let rank = if store.selected_kernel(worktree_id) == Some(*kernel) {
                0
            } else if store.is_recommended_kernel(worktree_id, kernel) {
                1
            } else if matches!(kernel, KernelSpecification::Jupyter(_)) {
                2
            } else {
                3
            };
            (rank, kernel.name())
        };

        let named = item
            .notebook
            .metadata
            .kernelspec
            .as_ref()
            .and_then(|recorded| {
                usable()
                    .filter(|kernel| kernel.name().as_ref() == recorded.name)
                    .min_by_key(preference)
            });
        named
            .or_else(|| match item.language_name() {
                Some(language) => usable()
                    .filter(|kernel| kernel.language().eq_ignore_ascii_case(&language))
                    .min_by_key(preference),
                None => usable().find(|kernel| store.selected_kernel(worktree_id) == Some(*kernel)),
            })
            .cloned()
    }

    fn working_directory(&self, cx: &App) -> PathBuf {
        let path = &self.notebook_item.read(cx).project_path;
        self.project
            .read(cx)
            .worktree_for_id(path.worktree_id, cx)
            .and_then(|worktree| {
                let worktree = worktree.read(cx);
                match path.path.parent() {
                    Some(directory) => Some(worktree.absolutize(directory)),
                    // A file opened on its own is the whole worktree.
                    None => worktree.abs_path().parent().map(Path::to_path_buf),
                }
            })
            .filter(|directory| !directory.as_os_str().is_empty())
            .unwrap_or_else(std::env::temp_dir)
    }

    /// What the next kernel reports to. Replacing it stops the previous kernel
    /// from being heard.
    fn new_kernel_relay(&mut self, cx: &mut Context<Self>) -> Entity<KernelRelay> {
        let editor = cx.weak_entity();
        let relay = cx.new(|_| KernelRelay { editor });
        self.kernel_relay = Some(relay.clone());
        relay
    }

    fn kernel_name(&self) -> String {
        self.kernel_specification
            .as_ref()
            .map(|spec| spec.name().to_string())
            .unwrap_or_else(|| t("Select Kernel").to_string())
    }

    fn kernel_tooltip(&self) -> String {
        let mut tooltip = tr!(
            "Kernel: {kernel} ({status}). Click to change.",
            kernel = self.kernel_name(),
            status = self.kernel.status().shown()
        );
        if let Kernel::ErroredLaunch(error) = &self.kernel {
            tooltip.push('\n');
            tooltip.push_str(error.shown());
        }
        tooltip
    }

    fn notify_user(&self, message: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        // The workspace may be in the middle of an update.
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<NotebookEditor>(), message),
                        cx,
                    )
                })
                .ok();
        });
    }

    /// Starts the kernel the notebook asks for, looking for kernels first when
    /// none is chosen yet.
    fn launch_kernel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(spec) = self.kernel_specification.clone() {
            self.launch_kernel_with_spec(spec, window, cx);
            return;
        }

        let project = self.project.clone();
        let worktree_id = self.worktree_id;
        let (machine, environments) = ReplStore::global(cx).update(cx, |store, cx| {
            let environments = (!store.has_python_kernelspecs(worktree_id))
                .then(|| store.refresh_python_kernelspecs(worktree_id, &project, cx));
            (store.discover_kernelspecs(cx), environments)
        });
        let task = cx
            .spawn_in(window, async move |this, cx| {
                machine.await;
                if let Some(environments) = environments {
                    environments.await.log_err();
                }
                this.update_in(cx, |this, window, cx| match this.matching_kernel(cx) {
                    Some(spec) => this.launch_kernel_with_spec(spec, window, cx),
                    None => this.ask_for_kernel(window, cx),
                })
                .log_err();
            })
            .shared();
        self.kernel = Kernel::StartingKernel(task);
        cx.notify();
    }

    fn ask_for_kernel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.kernel = Kernel::Shutdown;
        self.abandon_runs(cx);
        self.kernel_picker_handle.show(window, cx);
        if !self.kernel_picker_handle.is_deployed() {
            self.notify_user(
                t("No kernel matches this notebook. Choose one to run it.").to_string(),
                cx,
            );
        }
        cx.notify();
    }

    fn launch_kernel_with_spec(
        &mut self,
        spec: KernelSpecification,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let relay = self.new_kernel_relay(cx);
        let entity_id = relay.entity_id();
        let working_directory = self.working_directory(cx);
        let fs = self.project.read(cx).fs().clone();

        self.kernel_specification = Some(spec.clone());

        let kernel_task = match spec {
            KernelSpecification::Jupyter(local_spec) => NativeRunningKernel::new(
                local_spec,
                entity_id,
                working_directory,
                fs,
                relay,
                window,
                cx,
            ),
            KernelSpecification::PythonEnv(env_spec) => NativeRunningKernel::new(
                env_spec.as_local_spec(),
                entity_id,
                working_directory,
                fs,
                relay,
                window,
                cx,
            ),
            KernelSpecification::JupyterServer(remote_spec) => {
                RemoteRunningKernel::new(remote_spec, working_directory, relay, window, cx)
            }

            KernelSpecification::SshRemote(spec) => {
                let project = self.project.clone();
                SshRunningKernel::new(spec, working_directory, project, relay, window, cx)
            }
            KernelSpecification::WslRemote(spec) => {
                WslRunningKernel::new(spec, entity_id, working_directory, fs, relay, window, cx)
            }
        };

        let pending_kernel = cx
            .spawn(async move |this, cx| {
                let kernel = kernel_task.await;

                match kernel {
                    Ok(kernel) => {
                        this.update(cx, |editor, cx| {
                            editor.kernel_launched(entity_id, kernel, cx)
                        })
                        .log_err();
                    }
                    Err(err) => {
                        log::error!("Kernel failed to start: {:?}", err);
                        this.update(cx, |editor, cx| {
                            editor.kernel_errored(Message::of(&err), cx);
                        })
                        .log_err();
                    }
                }
            })
            .shared();

        self.kernel = Kernel::StartingKernel(pending_kernel);
        cx.notify();
    }

    // Note: Python environments are only detected as kernels if ipykernel is installed.
    // Users need to run `pip install ipykernel` (or `uv pip install ipykernel`) in their
    // virtual environment for it to appear in the kernel selector.
    // This happens because we have an ipykernel check inside the function python_env_kernel_specification in mod.rs L:121

    fn change_kernel(
        &mut self,
        spec: KernelSpecification,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Kernel::RunningKernel(kernel) = &mut self.kernel {
            kernel.force_shutdown(cx).detach_and_log_err(cx);
        }

        self.abandon_runs(cx);
        self.kernel_chosen = true;

        self.launch_kernel_with_spec(spec, window, cx);
    }

    fn restart_kernel(&mut self, _: &RestartKernel, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(spec) = self.kernel_specification.clone() {
            if let Kernel::RunningKernel(kernel) = &mut self.kernel {
                kernel.force_shutdown(cx).detach_and_log_err(cx);
            }

            self.kernel = Kernel::Restarting;
            self.abandon_runs(cx);
            cx.notify();

            self.launch_kernel_with_spec(spec, window, cx);
        }
    }

    fn interrupt_kernel(
        &mut self,
        _: &InterruptKernel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Kernel::RunningKernel(kernel) = &self.kernel {
            let interrupt_request = runtimelib::InterruptRequest {};
            let message: JupyterMessage = interrupt_request.into();
            kernel.request_tx().try_send(message).log_err();
            cx.notify();
        }
    }

    /// Takes over the kernel that reports to `relay`, unless it has already reported
    /// its end. Dropping it stops what is left of it.
    fn kernel_launched(
        &mut self,
        relay: EntityId,
        kernel: Box<dyn RunningKernel>,
        cx: &mut Context<Self>,
    ) {
        if self.kernel_relay.as_ref().map(Entity::entity_id) == Some(relay) {
            self.kernel_ready(kernel, cx);
        }
    }

    fn kernel_ready(&mut self, kernel: Box<dyn RunningKernel>, cx: &mut Context<Self>) {
        self.kernel = Kernel::RunningKernel(kernel);
        self.record_kernel(cx);
        for message in std::mem::take(&mut self.pending_requests) {
            self.send_to_kernel(message, cx);
        }
        cx.notify();
    }

    /// Writes the running kernel into the notebook, if the user chose it or the
    /// notebook names none.
    fn record_kernel(&mut self, cx: &mut Context<Self>) {
        let Some(spec) = &self.kernel_specification else {
            return;
        };
        let recorded = &self.notebook_item.read(cx).notebook.metadata.kernelspec;
        if recorded
            .as_ref()
            .is_some_and(|recorded| !self.kernel_chosen || recorded.name == spec.name().as_ref())
        {
            return;
        }

        let display_name = match spec {
            KernelSpecification::Jupyter(spec) => &spec.kernelspec.display_name,
            KernelSpecification::PythonEnv(spec) => &spec.kernelspec.display_name,
            KernelSpecification::JupyterServer(spec) => &spec.kernelspec.display_name,
            KernelSpecification::SshRemote(spec) => &spec.kernelspec.display_name,
            KernelSpecification::WslRemote(spec) => &spec.kernelspec.display_name,
        };
        let kernelspec = serde_json::from_value(serde_json::json!({
            "display_name": display_name,
            "name": spec.name().as_ref(),
            "language": spec.language().as_ref(),
        }));
        let Some(kernelspec) = kernelspec.log_err() else {
            return;
        };
        self.notebook_item.update(cx, |item, cx| {
            item.notebook.metadata.kernelspec = Some(kernelspec);
            cx.emit(());
        });
        self.record_change(cx);
    }

    fn send_to_kernel(&mut self, message: JupyterMessage, cx: &mut Context<Self>) {
        let Kernel::RunningKernel(kernel) = &mut self.kernel else {
            return;
        };
        let request_id = message.header.msg_id.clone();
        let sent = kernel.request_tx().try_send(message).log_err().is_some();

        let Some(cell_id) = self.execution_requests.get(&request_id) else {
            return;
        };
        let Some(Cell::Code(cell)) = self.cell_map.get(cell_id).cloned() else {
            return;
        };
        if !sent {
            self.execution_requests.remove(&request_id);
            cell.update(cx, |cell, cx| {
                cell.cancel_execution();
                cx.notify();
            });
            return;
        }
        // Cleared only now: a run that never reaches a kernel keeps the old output.
        let had_outputs = cell.update(cx, |cell, cx| {
            let had_outputs = cell.has_outputs();
            if had_outputs {
                cell.clear_outputs();
                cx.notify();
            }
            had_outputs
        });
        if had_outputs {
            self.record_change(cx);
        }
    }

    /// Forgets what only the kernel in use can answer or update, now that it is gone.
    fn abandon_runs(&mut self, cx: &mut Context<Self>) {
        self.pending_requests.clear();
        self.execution_requests.clear();
        for cell in self.cell_map.values() {
            if let Cell::Code(code_cell) = cell {
                code_cell.update(cx, |cell, cx| {
                    cell.forget_display_ids();
                    if cell.is_executing() {
                        cell.cancel_execution();
                        cx.notify();
                    }
                });
            }
        }
    }

    fn forget_requests(&mut self, cell_id: &CellId) {
        self.execution_requests.retain(|_, id| id != cell_id);
        self.pending_requests
            .retain(|message| self.execution_requests.contains_key(&message.header.msg_id));
    }

    fn execute_cell(&mut self, cell_id: CellId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Cell::Code(cell)) = self.cell_map.get(&cell_id).cloned() else {
            return;
        };
        let code = cell.read(cx).current_source(cx);
        // Replies to an earlier run of this cell no longer belong to it.
        self.forget_requests(&cell_id);
        cell.update(cx, |cell, cx| {
            cell.start_execution();
            cx.notify();
        });

        let request = ExecuteRequest {
            code,
            ..Default::default()
        };
        let message: JupyterMessage = request.into();
        self.execution_requests
            .insert(message.header.msg_id.clone(), cell_id);

        match &self.kernel {
            Kernel::RunningKernel(_) => self.send_to_kernel(message, cx),
            Kernel::StartingKernel(_) | Kernel::Restarting => self.pending_requests.push(message),
            // Opening a notebook starts no kernel; the first run does.
            Kernel::ErroredLaunch(_) | Kernel::ShuttingDown | Kernel::Shutdown => {
                self.pending_requests.push(message);
                self.launch_kernel(window, cx);
            }
        }
    }

    fn get_selected_cell(&self) -> Option<&Cell> {
        self.cell_order
            .get(self.selected_cell_index)
            .and_then(|cell_id| self.cell_map.get(cell_id))
    }

    fn has_outputs(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.cell_map.values().any(|cell| {
            if let Cell::Code(code_cell) = cell {
                code_cell.read(cx).has_outputs()
            } else {
                false
            }
        })
    }

    fn clear_outputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit(cx) || !self.has_outputs(window, cx) {
            return;
        }
        for cell in self.cell_map.values() {
            if let Cell::Code(code_cell) = cell {
                code_cell.update(cx, |cell, cx| {
                    cell.clear_outputs();
                    cx.notify();
                });
            }
        }
        self.record_change(cx);
    }

    /// Not a change to the notebook, so it works in one that cannot be edited.
    fn draw_svg_outputs(&mut self, cx: &mut Context<Self>) {
        for cell_id in &self.cell_order {
            if let Some(Cell::Code(cell)) = self.cell_map.get(cell_id) {
                cell.update(cx, |cell, cx| cell.draw_svg_outputs(cx));
            }
        }
    }

    fn run_cells(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for cell_id in self.cell_order.clone() {
            self.execute_cell(cell_id, window, cx);
        }
    }

    fn run_current_cell(&mut self, _: &Run, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell_id) = self.cell_order.get(self.selected_cell_index).cloned() else {
            return;
        };
        let Some(cell) = self.cell_map.get(&cell_id) else {
            return;
        };
        match cell {
            Cell::Code(_) => {
                self.execute_cell(cell_id, window, cx);
            }
            Cell::Markdown(markdown_cell) => {
                // for markdown, finish editing and move to next cell
                let is_editing = markdown_cell.read(cx).is_editing();
                if is_editing {
                    markdown_cell.update(cx, |cell, cx| {
                        cell.run(cx);
                    });
                    self.enter_command_mode(window, cx);
                }
            }
            Cell::Raw(_) => {}
        }
    }

    fn run_and_advance(&mut self, _: &RunAndAdvance, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cell_id) = self.cell_order.get(self.selected_cell_index).cloned() {
            if let Some(cell) = self.cell_map.get(&cell_id) {
                match cell {
                    Cell::Code(_) => {
                        self.execute_cell(cell_id, window, cx);
                    }
                    Cell::Markdown(markdown_cell) => {
                        if markdown_cell.read(cx).is_editing() {
                            markdown_cell.update(cx, |cell, cx| {
                                cell.run(cx);
                            });
                        }
                    }
                    Cell::Raw(_) => {}
                }
            }
        }

        let is_last_cell = self.selected_cell_index == self.cell_count().saturating_sub(1);
        if is_last_cell {
            self.add_code_block(window, cx);
            self.enter_command_mode(window, cx);
        } else {
            self.advance_in_command_mode(window, cx);
        }
    }

    fn enter_edit_mode(&mut self, _: &EnterEditMode, window: &mut Window, cx: &mut Context<Self>) {
        // A cell without an editor has nothing to put the cursor in.
        let has_editor = self
            .get_selected_cell()
            .is_some_and(|cell| cell.editor(cx).is_some());
        if !has_editor {
            return;
        }
        self.notebook_mode = NotebookMode::Edit;
        self.focus_selected_cell(window, cx);
        cx.notify();
    }

    fn enter_command_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notebook_mode = NotebookMode::Command;
        self.sync_markdown_editing(cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Puts the keyboard where edit mode types: into the selected cell's editor,
    /// or on the idle handle when that cell has none.
    fn focus_selected_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_markdown_editing(cx);
        let focus_handle = self
            .get_selected_cell()
            .and_then(|cell| cell.editor(cx))
            .map(|editor| editor.focus_handle(cx))
            .unwrap_or_else(|| self.idle_focus_handle.clone());
        window.focus(&focus_handle, cx);
    }

    /// A Markdown cell shows its editor for as long as it is the cell being
    /// typed in. Its editor losing the keyboard to a prompt or another window
    /// does not end that; the user leaving the cell does, and that is known here.
    fn sync_markdown_editing(&self, cx: &mut Context<Self>) {
        let edited_id = (self.notebook_mode == NotebookMode::Edit)
            .then(|| self.cell_order.get(self.selected_cell_index))
            .flatten();
        for (cell_id, cell) in &self.cell_map {
            let Cell::Markdown(cell) = cell else {
                continue;
            };
            let editing = Some(cell_id) == edited_id;
            if cell.read(cx).is_editing() != editing {
                cell.update(cx, |cell, cx| cell.set_editing(editing, cx));
            }
        }
    }

    fn handle_enter_command_mode(
        &mut self,
        _: &EnterCommandMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_command_mode(window, cx);
    }

    /// Advances to the next cell while staying in command mode (used by RunAndAdvance and shift-enter).
    fn advance_in_command_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.cell_count();
        if count == 0 {
            return;
        }
        if self.selected_cell_index < count - 1 {
            self.selected_cell_index += 1;
            self.cell_list
                .scroll_to_reveal_item(self.selected_cell_index);
        }
        self.enter_command_mode(window, cx);
    }

    // Discussion can be done on this default implementation
    /// Moves focus to the next cell editor (used when already in edit mode).
    fn move_to_next_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cell_order.is_empty() && self.selected_cell_index < self.cell_order.len() - 1 {
            self.selected_cell_index += 1;
            // focus the new cell's editor
            if let Some(cell_id) = self.cell_order.get(self.selected_cell_index) {
                if let Some(cell) = self.cell_map.get(cell_id) {
                    match cell {
                        Cell::Code(code_cell) => {
                            let editor = code_cell.read(cx).editor();
                            window.focus(&editor.focus_handle(cx), cx);
                        }
                        Cell::Markdown(markdown_cell) => {
                            // Don't auto-enter edit mode for next markdown cell
                            // Just select it
                        }
                        Cell::Raw(_) => {}
                    }
                }
            }
            cx.notify();
        } else {
            // in the end, could optionally create a new cell
            // For now, just stay on the current cell
        }
    }

    fn swap_with_selected(&mut self, other_index: usize, cx: &mut Context<Self>) {
        if !self.can_edit(cx)
            || self.selected_cell_index >= self.cell_order.len()
            || other_index >= self.cell_order.len()
        {
            return;
        }
        self.cell_order.swap(self.selected_cell_index, other_index);
        for index in [self.selected_cell_index, other_index] {
            self.splice_cell_list(index..index + 1, 1, cx);
        }
        self.selected_cell_index = other_index;
        self.cell_list.scroll_to_reveal_item(other_index);
        self.record_change(cx);
    }

    fn move_cell_up(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_cell_index.checked_sub(1) {
            self.swap_with_selected(index, cx);
        }
    }

    fn move_cell_down(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.swap_with_selected(self.selected_cell_index + 1, cx);
    }

    /// Adds an empty cell at `index` and selects it.
    fn place_empty_cell(
        &mut self,
        kind: CellType,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(metadata) = empty_cell_metadata() else {
            return;
        };
        let cell_id: CellId = Uuid::new_v4().into();
        let cell = self.create_cell(
            &nbformat_cell(kind, cell_id.clone(), metadata, ""),
            CellOriginal::default(),
            &mut OutputLimits::from_file(),
            window,
            cx,
        );
        let index = index.min(self.cell_order.len());
        self.cell_order.insert(index, cell_id.clone());
        self.cell_map.insert(cell_id, cell);
        self.splice_cell_list(index..index, 1, cx);
        self.cell_list.scroll_to_reveal_item(index);
        self.selected_cell_index = index;
    }

    fn insert_cell(
        &mut self,
        kind: CellType,
        position: InsertPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit(cx) {
            return;
        }
        let index = match position {
            InsertPosition::Above => self.selected_cell_index,
            InsertPosition::Below if self.cell_order.is_empty() => 0,
            InsertPosition::Below => self.selected_cell_index + 1,
        };
        self.place_empty_cell(kind, index, window, cx);
        self.record_change(cx);
        self.enter_edit_mode(&EnterEditMode, window, cx);
    }

    fn add_markdown_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_cell(CellType::Markdown, InsertPosition::Below, window, cx);
    }

    fn add_code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_cell(CellType::Code, InsertPosition::Below, window, cx);
    }

    fn delete_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit(cx) {
            return;
        }
        let Some(change) = self.take_out_cell(self.selected_cell_index, window, cx) else {
            return;
        };
        self.cell_history.record(change);
        self.cell_list
            .scroll_to_reveal_item(self.selected_cell_index);
        self.record_change(cx);
        self.enter_command_mode(window, cx);
    }

    /// Changes the selected cell's kind, keeping its id, metadata and text.
    fn convert_cell(&mut self, kind: CellType, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit(cx) {
            return;
        }
        let index = self.selected_cell_index;
        let Some(cell_id) = self.cell_order.get(index).cloned() else {
            return;
        };
        let Some(cell) = self.cell_map.get(&cell_id) else {
            return;
        };
        let current_kind = match cell {
            Cell::Code(_) => CellType::Code,
            Cell::Markdown(_) => CellType::Markdown,
            Cell::Raw(_) => CellType::Raw,
        };
        if current_kind == kind {
            return;
        }
        let source = cell.current_source(cx);
        let previous = cell.to_nbformat_cell(cx);
        let cursor = self.edit_cursor(cx);
        let set_aside_before = self.set_aside_attachments.get(&cell_id).cloned();

        let mut replacement =
            nbformat_cell(kind, cell_id.clone(), previous.metadata().clone(), &source);
        let attachments = match previous {
            nbformat::v4::Cell::Markdown { attachments, .. } => attachments,
            nbformat::v4::Cell::Raw { .. } => cell
                .original(cx)
                .attachments
                .and_then(|attachments| serde_json::from_str(attachments.get()).log_err()),
            nbformat::v4::Cell::Code { .. } => None,
        };
        if let Some(attachments) = attachments {
            self.set_aside_attachments
                .insert(cell_id.clone(), attachments);
        }
        if let nbformat::v4::Cell::Markdown { attachments, .. } = &mut replacement {
            *attachments = self.set_aside_attachments.remove(&cell_id);
        }

        let converted = self.create_cell(
            &replacement,
            CellOriginal::default(),
            &mut OutputLimits::from_file(),
            window,
            cx,
        );
        self.forget_requests(&cell_id);
        let runs = run_count(&converted, cx);
        if let Some(replaced) = self.cell_map.insert(cell_id, converted) {
            stop_showing_run(&replaced, cx);
            self.cell_history.record(CellChange::Replace {
                held: HeldCell {
                    cell: replaced,
                    set_aside_attachments: set_aside_before,
                },
                runs,
            });
        }
        self.splice_cell_list(index..index + 1, 1, cx);
        self.record_change(cx);
        // Whoever was typing in the cell goes on typing in it.
        if let Some(cursor) = cursor {
            self.restore_cursor(cursor, window, cx);
        }
    }

    fn cell_count(&self) -> usize {
        self.cell_order.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_cell_index
    }

    fn select_cell_by_id(&mut self, cell_id: &CellId, cx: &mut Context<Self>) {
        if let Some(index) = self.cell_index(cell_id) {
            self.selected_cell_index = index;
            self.notebook_mode = NotebookMode::Edit;
            self.sync_markdown_editing(cx);
            cx.notify();
        }
    }

    pub fn set_selected_index(
        &mut self,
        index: usize,
        jump_to_index: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // let previous_index = self.selected_cell_index;
        self.selected_cell_index = index;
        let current_index = self.selected_cell_index;

        // in the future we may have some `on_cell_change` event that we want to fire here

        if jump_to_index {
            self.jump_to_cell(current_index, window, cx);
        }
    }

    fn select_next(
        &mut self,
        _: &menu::SelectNext,
        selection_mode: SelectionMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.cell_count();
        if count > 0 {
            let index = self.selected_index();
            let ix = if index == count - 1 {
                count - 1
            } else {
                index + 1
            };
            self.set_selected_index(ix, true, window, cx);

            if selection_mode == SelectionMode::SelectAndMove
                && let Some(cell) = self.get_selected_cell()
            {
                cell.move_to(MovementDirection::Start, window, cx);
            }

            cx.notify();
        }
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        selection_mode: SelectionMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.cell_count();
        if count > 0 {
            let index = self.selected_index();
            let ix = if index == 0 { 0 } else { index - 1 };
            self.set_selected_index(ix, true, window, cx);

            if selection_mode == SelectionMode::SelectAndMove
                && let Some(cell) = self.get_selected_cell()
            {
                cell.move_to(MovementDirection::End, window, cx);
            }

            cx.notify();
        }
    }

    pub fn select_first(
        &mut self,
        _: &menu::SelectFirst,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.cell_count();
        if count > 0 {
            self.set_selected_index(0, true, window, cx);
            cx.notify();
        }
    }

    pub fn select_last(
        &mut self,
        _: &menu::SelectLast,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.cell_count();
        if count > 0 {
            self.set_selected_index(count - 1, true, window, cx);
            cx.notify();
        }
    }

    fn jump_to_cell(&mut self, index: usize, _window: &mut Window, _cx: &mut Context<Self>) {
        self.cell_list.scroll_to_reveal_item(index);
    }

    fn button_group(window: &mut Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap(DynamicSpacing::Base04.rems(cx))
            .items_center()
            .w(px(CONTROL_SIZE + 4.0))
            .overflow_hidden()
            .rounded(px(5.))
            .bg(cx.theme().colors().title_bar_background)
            .p_px()
            .border_1()
            .border_color(cx.theme().colors().border)
    }

    fn render_notebook_control(
        id: impl Into<SharedString>,
        icon: IconName,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> IconButton {
        let id: ElementId = ElementId::Name(id.into());
        IconButton::new(id, icon).width(px(CONTROL_SIZE))
    }

    fn render_notebook_controls(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_outputs = self.has_outputs(window, cx);
        let can_edit = self.can_edit(cx);

        v_flex()
            .max_w(px(CONTROL_SIZE + 4.0))
            .items_center()
            .gap(DynamicSpacing::Base16.rems(cx))
            .justify_between()
            .flex_none()
            .h_full()
            .py(DynamicSpacing::Base12.px(cx))
            .child(
                v_flex()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .child(
                        Self::button_group(window, cx)
                            .child(
                                Self::render_notebook_control(
                                    "run-all-cells",
                                    IconName::PlayFilled,
                                    window,
                                    cx,
                                )
                                .tooltip(move |window, cx| {
                                    Tooltip::for_action(t("Execute all cells"), &RunAll, cx)
                                })
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.run_cells(window, cx)),
                                ),
                            )
                            .child(
                                Self::render_notebook_control(
                                    "clear-all-outputs",
                                    IconName::ListX,
                                    window,
                                    cx,
                                )
                                .disabled(!can_edit || !has_outputs)
                                .tooltip(move |window, cx| {
                                    Tooltip::for_action(t("Clear all outputs"), &ClearOutputs, cx)
                                })
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.clear_outputs(window, cx)
                                    }),
                                ),
                            ),
                    )
                    .child(
                        Self::button_group(window, cx)
                            .child(
                                Self::render_notebook_control(
                                    "move-cell-up",
                                    IconName::ArrowUp,
                                    window,
                                    cx,
                                )
                                .disabled(!can_edit || self.selected_cell_index == 0)
                                .tooltip(move |window, cx| {
                                    Tooltip::for_action(t("Move cell up"), &MoveCellUp, cx)
                                })
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.move_cell_up(window, cx)
                                    }),
                                ),
                            )
                            .child(
                                Self::render_notebook_control(
                                    "move-cell-down",
                                    IconName::ArrowDown,
                                    window,
                                    cx,
                                )
                                .disabled(
                                    !can_edit
                                        || self.selected_cell_index + 1 >= self.cell_order.len(),
                                )
                                .tooltip(move |window, cx| {
                                    Tooltip::for_action(t("Move cell down"), &MoveCellDown, cx)
                                })
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.move_cell_down(window, cx),
                                )),
                            ),
                    )
                    .child(self.render_cell_controls(window, cx))
                    .child(
                        Self::button_group(window, cx)
                            .child(
                                Self::render_notebook_control(
                                    "new-markdown-cell",
                                    IconName::Plus,
                                    window,
                                    cx,
                                )
                                .disabled(!can_edit)
                                .tooltip(move |window, cx| {
                                    Tooltip::for_action(
                                        t("Add markdown block"),
                                        &AddMarkdownBlock,
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.add_markdown_block(window, cx),
                                )),
                            )
                            .child(
                                Self::render_notebook_control(
                                    "new-code-cell",
                                    IconName::Code,
                                    window,
                                    cx,
                                )
                                .disabled(!can_edit)
                                .tooltip(move |window, cx| {
                                    Tooltip::for_action(t("Add code block"), &AddCodeBlock, cx)
                                })
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.add_code_block(window, cx),
                                )),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .items_center()
                    .child(
                        Self::render_notebook_control("more-menu", IconName::Ellipsis, window, cx)
                            .tooltip(move |window, cx| {
                                (Tooltip::text(t("More options")))(window, cx)
                            }),
                    )
                    .child(Self::button_group(window, cx).child({
                        let kernel_status = self.kernel.status();
                        let (icon, icon_color) = match &kernel_status {
                            KernelStatus::Idle => (IconName::ReplNeutral, Color::Success),
                            KernelStatus::Busy => (IconName::ReplNeutral, Color::Warning),
                            KernelStatus::Starting => (IconName::ReplNeutral, Color::Muted),
                            KernelStatus::Error => (IconName::ReplNeutral, Color::Error),
                            KernelStatus::ShuttingDown => (IconName::ReplNeutral, Color::Muted),
                            KernelStatus::Shutdown => (IconName::ReplNeutral, Color::Disabled),
                            KernelStatus::Restarting => (IconName::ReplNeutral, Color::Warning),
                        };
                        let kernel_name = self
                            .kernel_specification
                            .as_ref()
                            .map(|spec| spec.name().to_string())
                            .unwrap_or_else(|| t("Select Kernel").to_string());
                        IconButton::new("repl", icon)
                            .icon_color(icon_color)
                            .tooltip(move |window, cx| {
                                Tooltip::text(tr!(
                                    "{kernel} ({status}). Click to change kernel.",
                                    kernel = kernel_name,
                                    status = kernel_status.shown()
                                ))(window, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.kernel_picker_handle.toggle(window, cx);
                            }))
                    })),
            )
    }

    fn render_cell_controls(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected_is_markdown = matches!(self.get_selected_cell(), Some(Cell::Markdown(_)));
        let can_change = self.can_edit(cx) && self.get_selected_cell().is_some();
        let convert = Self::render_notebook_control(
            "convert-cell",
            if selected_is_markdown {
                IconName::Code
            } else {
                IconName::FileMarkdown
            },
            window,
            cx,
        )
        .disabled(!can_change);
        let convert =
            if selected_is_markdown {
                convert
                    .tooltip(|_window, cx| {
                        Tooltip::for_action(t("Convert to code"), &ConvertToCode, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.convert_cell(CellType::Code, window, cx)
                    }))
            } else {
                convert
                    .tooltip(|_window, cx| {
                        Tooltip::for_action(t("Convert to Markdown"), &ConvertToMarkdown, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.convert_cell(CellType::Markdown, window, cx)
                    }))
            };

        Self::button_group(window, cx).child(convert).child(
            Self::render_notebook_control("delete-cell", IconName::Trash, window, cx)
                .disabled(!can_change)
                .tooltip(|_window, cx| Tooltip::for_action(t("Delete cell"), &DeleteCell, cx))
                .on_click(cx.listener(|this, _, window, cx| this.delete_cell(window, cx))),
        )
    }

    fn render_kernel_status_bar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let kernel_status = self.kernel.status();

        let (status_icon, status_color) = match &kernel_status {
            KernelStatus::Idle => (IconName::Circle, Color::Success),
            KernelStatus::Busy => (IconName::ArrowCircle, Color::Warning),
            KernelStatus::Starting => (IconName::ArrowCircle, Color::Muted),
            KernelStatus::Error => (IconName::XCircle, Color::Error),
            KernelStatus::ShuttingDown => (IconName::ArrowCircle, Color::Muted),
            KernelStatus::Shutdown => (IconName::Circle, Color::Muted),
            KernelStatus::Restarting => (IconName::ArrowCircle, Color::Warning),
        };

        let is_spinning = matches!(
            kernel_status,
            KernelStatus::Busy
                | KernelStatus::Starting
                | KernelStatus::ShuttingDown
                | KernelStatus::Restarting
        );

        let status_icon_element = if is_spinning {
            Icon::new(status_icon)
                .size(IconSize::Small)
                .color(status_color)
                .with_rotate_animation(2)
                .into_any_element()
        } else {
            Icon::new(status_icon)
                .size(IconSize::Small)
                .color(status_color)
                .into_any_element()
        };

        let worktree_id = self.worktree_id;
        let kernel_picker_handle = self.kernel_picker_handle.clone();
        let project = self.project.clone();
        let view = cx.entity().downgrade();

        h_flex()
            .w_full()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .justify_between()
            .bg(cx.theme().colors().status_bar_background)
            .child(
                KernelSelector::new(
                    Box::new(move |spec: KernelSpecification, window, cx| {
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |this, cx| {
                                this.change_kernel(spec, window, cx);
                            });
                        }
                    }),
                    worktree_id,
                    Button::new("kernel-selector", self.kernel_name())
                        .label_size(LabelSize::Small)
                        .start_icon(
                            Icon::new(status_icon)
                                .size(IconSize::Small)
                                .color(status_color),
                        ),
                    Tooltip::text(self.kernel_tooltip()),
                )
                .with_handle(kernel_picker_handle)
                .discover_on_open(move |cx| {
                    ReplStore::global(cx).update(cx, |store, cx| {
                        store.ensure_kernelspecs(cx);
                        store
                            .refresh_python_kernelspecs(worktree_id, &project, cx)
                            .detach_and_log_err(cx);
                    });
                }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        IconButton::new("restart-kernel", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(|window, cx| {
                                Tooltip::for_action(t("Restart Kernel"), &RestartKernel, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.restart_kernel(&RestartKernel, window, cx);
                            })),
                    )
                    .child(
                        IconButton::new("interrupt-kernel", IconName::Stop)
                            .icon_size(IconSize::Small)
                            .disabled(!matches!(kernel_status, KernelStatus::Busy))
                            .tooltip(|window, cx| {
                                Tooltip::for_action(t("Interrupt Kernel"), &InterruptKernel, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.interrupt_kernel(&InterruptKernel, window, cx);
                            })),
                    ),
            )
    }

    fn cell_list(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        list(self.cell_list.clone(), move |index, window, cx| {
            view.update(cx, |this, cx| {
                let cell = this
                    .cell_order
                    .get(index)
                    .and_then(|cell_id| this.cell_map.get(cell_id));
                match cell {
                    Some(cell) => this.render_cell(index, cell, window, cx).into_any_element(),
                    None => div().into_any_element(),
                }
            })
        })
        .size_full()
    }

    fn cell_position(&self, index: usize) -> CellPosition {
        match index {
            0 => CellPosition::First,
            index if index == self.cell_count() - 1 => CellPosition::Last,
            _ => CellPosition::Middle,
        }
    }

    fn render_cell(
        &self,
        index: usize,
        cell: &Cell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cell_position = self.cell_position(index);

        let is_selected = index == self.selected_cell_index;

        match cell {
            Cell::Code(cell) => {
                cell.update(cx, |cell, _cx| {
                    cell.set_selected(is_selected)
                        .set_cell_position(cell_position);
                });
                cell.clone().into_any_element()
            }
            Cell::Markdown(cell) => {
                cell.update(cx, |cell, _cx| {
                    cell.set_selected(is_selected)
                        .set_cell_position(cell_position);
                });
                cell.clone().into_any_element()
            }
            Cell::Raw(cell) => {
                cell.update(cx, |cell, _cx| {
                    cell.set_selected(is_selected)
                        .set_cell_position(cell_position);
                });
                cell.clone().into_any_element()
            }
        }
    }
}

impl Render for NotebookEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut key_context = KeyContext::new_with_defaults();
        key_context.add("NotebookEditor");
        // Command mode's keys are plain letters. They apply in command mode only,
        // and not while something inside the notebook, like the kernel search
        // box, takes text.
        let takes_commands =
            self.notebook_mode == NotebookMode::Command && self.focus_handle.is_focused(window);
        key_context.set(
            "notebook_mode",
            if takes_commands { "command" } else { "edit" },
        );

        v_flex()
            .size_full()
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            // A click that no cell's text and no button took for itself leaves the
            // cell.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.enter_command_mode(window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &DeleteCell, window, cx| this.delete_cell(window, cx)))
            .on_action(
                cx.listener(|this, _: &UndoCellChange, window, cx| {
                    this.undo_cell_change(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &RedoCellChange, window, cx| {
                    this.redo_cell_change(window, cx)
                }),
            )
            // From the menu, outside a cell's text: a cell's editor takes them
            // for itself while it has the keyboard.
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.undo_cell_change(window, cx)))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.redo_cell_change(window, cx)))
            .on_action(cx.listener(|this, _: &ConvertToMarkdown, window, cx| {
                this.convert_cell(CellType::Markdown, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ConvertToCode, window, cx| {
                this.convert_cell(CellType::Code, window, cx)
            }))
            .on_action(cx.listener(|this, _: &AddCodeBlockAbove, window, cx| {
                this.insert_cell(CellType::Code, InsertPosition::Above, window, cx)
            }))
            .on_action(cx.listener(|this, _: &AddMarkdownBlockAbove, window, cx| {
                this.insert_cell(CellType::Markdown, InsertPosition::Above, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ClearOutputs, window, cx| this.clear_outputs(window, cx)),
            )
            .on_action(cx.listener(|this, _: &DrawSvgOutputs, _, cx| this.draw_svg_outputs(cx)))
            .on_action(
                cx.listener(|this, _: &Run, window, cx| this.run_current_cell(&Run, window, cx)),
            )
            .on_action(
                cx.listener(|this, action, window, cx| this.run_and_advance(action, window, cx)),
            )
            .on_action(cx.listener(|this, _: &RunAll, window, cx| this.run_cells(window, cx)))
            .on_action(
                cx.listener(|this, _: &MoveCellUp, window, cx| this.move_cell_up(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveCellDown, window, cx| this.move_cell_down(window, cx)),
            )
            .on_action(cx.listener(|this, _: &AddMarkdownBlock, window, cx| {
                this.add_markdown_block(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &AddCodeBlock, window, cx| this.add_code_block(window, cx)),
            )
            .on_action(
                cx.listener(|this, action, window, cx| this.enter_edit_mode(action, window, cx)),
            )
            .on_action(cx.listener(|this, action, window, cx| {
                this.handle_enter_command_mode(action, window, cx)
            }))
            .on_action(cx.listener(|this, action, window, cx| {
                this.select_next(action, SelectionMode::SelectOnly, window, cx)
            }))
            .on_action(cx.listener(|this, action, window, cx| {
                this.select_previous(action, SelectionMode::SelectOnly, window, cx)
            }))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.select_next(
                    &Default::default(),
                    SelectionMode::SelectAndMove,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.select_previous(
                    &Default::default(),
                    SelectionMode::SelectAndMove,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &NotebookMoveDown, window, cx| {
                let Some(cell) = this.get_selected_cell() else {
                    return;
                };

                let Some(editor) = cell.editor(cx).cloned() else {
                    return;
                };

                let is_at_last_line = editor.update(cx, |editor, cx| {
                    let display_snapshot = editor.display_snapshot(cx);
                    let selections = editor.selections.all_display(&display_snapshot);
                    if let Some(selection) = selections.last() {
                        let head = selection.head();
                        let cursor_row = head.row();
                        let max_row = display_snapshot.max_point().row();

                        cursor_row >= max_row
                    } else {
                        false
                    }
                });

                if is_at_last_line {
                    this.select_next(
                        &Default::default(),
                        SelectionMode::SelectAndMove,
                        window,
                        cx,
                    );
                } else {
                    editor.update(cx, |editor, cx| {
                        editor.move_down(&Default::default(), window, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &NotebookMoveUp, window, cx| {
                let Some(cell) = this.get_selected_cell() else {
                    return;
                };

                let Some(editor) = cell.editor(cx).cloned() else {
                    return;
                };

                let is_at_first_line = editor.update(cx, |editor, cx| {
                    let display_snapshot = editor.display_snapshot(cx);
                    let selections = editor.selections.all_display(&display_snapshot);
                    if let Some(selection) = selections.first() {
                        let head = selection.head();
                        let cursor_row = head.row();

                        cursor_row.0 == 0
                    } else {
                        false
                    }
                });

                if is_at_first_line {
                    this.select_previous(
                        &Default::default(),
                        SelectionMode::SelectAndMove,
                        window,
                        cx,
                    );
                } else {
                    editor.update(cx, |editor, cx| {
                        editor.move_up(&Default::default(), window, cx);
                    });
                }
            }))
            .on_action(
                cx.listener(|this, action, window, cx| this.restart_kernel(action, window, cx)),
            )
            .on_action(
                cx.listener(|this, action, window, cx| this.interrupt_kernel(action, window, cx)),
            )
            .child(
                div()
                    .track_focus(&self.idle_focus_handle)
                    .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                        this.enter_command_mode(window, cx)
                    })),
            )
            .when_some(self.load_error.clone(), |this, error| {
                this.child(
                    div()
                        .w_full()
                        .px_2()
                        .py_1()
                        .child(Label::new(error.shown().to_string()).color(Color::Error)),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .h_full()
                    .gap_2()
                    .child(div().flex_1().h_full().child(self.cell_list(window, cx)))
                    .child(self.render_notebook_controls(window, cx)),
            )
            .child(self.render_kernel_status_bar(window, cx))
    }
}

impl Focusable for NotebookEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Where the user was typing.
struct CellCursor {
    /// None when the selected cell had no editor, or there was no cell.
    editor: Option<Entity<Editor>>,
    cell_id: Option<CellId>,
    index: usize,
    text: String,
    offset: usize,
}

/// What the cells were last read from or written to, to tell when the file moves
/// on without them.
#[derive(Clone)]
struct DiskBaseline {
    buffer_version: clock::Global,
    mtime: Option<MTime>,
    /// A save can finish before the file handle reports its new time, most
    /// visibly in remote projects. The time from before it is not a change, until
    /// the new one has been seen.
    superseded_mtime: Option<MTime>,
}

impl DiskBaseline {
    fn of(buffer: &Buffer) -> Self {
        Self {
            buffer_version: buffer.version(),
            mtime: buffer.saved_mtime(),
            superseded_mtime: None,
        }
    }
}

/// Text a save put into the buffer before the file had it.
struct UnwrittenText {
    transaction: language::TransactionId,
    written_version: clock::Global,
    /// The version the cells were read from, when that is the text replaced.
    replaced_baseline: Option<clock::Global>,
}

impl UnwrittenText {
    /// Takes the text out of the buffer and its history after a write that
    /// failed: text that is in no file is not left for the other tabs of the
    /// file to find, to save or to undo. Returns the buffer's version when it
    /// holds again what the notebook's cells were read from. It does not after
    /// overwriting another tab's text, or when another tab typed meanwhile.
    fn take_back(self, buffer: &Entity<Buffer>, cx: &mut gpui::AsyncApp) -> Option<clock::Global> {
        buffer.update(cx, |buffer, cx| {
            let untouched_since = buffer.version() == self.written_version;
            buffer.undo_transaction(self.transaction, cx);
            buffer.forget_transaction(self.transaction);
            self.replaced_baseline
                .filter(|_| untouched_since)
                .map(|_| buffer.version())
        })
    }
}

fn disk_mtime(buffer: &Buffer) -> Option<MTime> {
    buffer.file()?.disk_state().mtime()
}

// Intended to be a NotebookBuffer
pub struct NotebookItem {
    /// The file's text. Holding it keeps the path and disk state current.
    buffer: Entity<Buffer>,
    baseline: DiskBaseline,
    /// The buffer's version while it holds text that a save of this notebook put
    /// there and no file has yet. Unsaved text of any other version is another
    /// tab's.
    own_unsaved_version: Option<clock::Global>,
    layout: FileLayout,
    /// Held during a save, so that saves asked for at once, also from other tabs of
    /// the file, happen in the order they were asked for.
    save_turn: Arc<Mutex<()>>,
    project_path: ProjectPath,
    languages: Arc<LanguageRegistry>,
    // Raw notebook data
    notebook: nbformat::v4::Notebook,
    /// One for each of the notebook's cells.
    originals: Vec<CellOriginal>,
    /// Kept up to date by the one editor showing this item.
    has_unsaved_changes: bool,
}

impl project::ProjectItem for NotebookItem {
    fn try_open(
        project: &Entity<Project>,
        path: &ProjectPath,
        cx: &mut App,
    ) -> Option<Task<anyhow::Result<Entity<Self>>>> {
        let path = path.clone();
        let project = project.clone();
        let languages = project.read(cx).languages().clone();

        // A file opened on its own is its worktree's root, with an empty path.
        let is_notebook = project
            .read(cx)
            .absolute_path(&path, cx)
            .is_some_and(|abs_path| abs_path.extension().is_some_and(|ext| ext == "ipynb"));

        if is_notebook {
            Some(cx.spawn(async move |cx| {
                let buffer = project
                    .update(cx, |project, cx| project.open_buffer(path.clone(), cx))
                    .await?;
                let (parsed, baseline) = buffer.read_with(cx, |buffer, cx| {
                    (parse_buffer(buffer, cx), DiskBaseline::of(buffer))
                });
                let ParsedNotebook {
                    notebook,
                    originals,
                    layout,
                    made_up_ids: _,
                } = parsed.await?;

                // Opening a path with no file behind it gives an empty buffer.
                project
                    .update(cx, |project, cx| {
                        project.entry_for_path(&path, cx).map(|entry| entry.id)
                    })
                    .context(mark("Entry not found"))?;

                let save_turn = cx.update(|cx| save_turn_of(buffer.entity_id(), cx));
                Ok(cx.new(|_| NotebookItem {
                    buffer,
                    baseline,
                    own_unsaved_version: None,
                    layout,
                    save_turn,
                    project_path: path,
                    languages,
                    notebook,
                    originals,
                    has_unsaved_changes: false,
                }))
            }))
        } else {
            None
        }
    }

    fn entry_id(&self, cx: &App) -> Option<ProjectEntryId> {
        project::File::from_dyn(self.buffer.read(cx).file())?.project_entry_id()
    }

    fn project_path(&self, _: &App) -> Option<ProjectPath> {
        Some(self.project_path.clone())
    }

    fn is_dirty(&self) -> bool {
        self.has_unsaved_changes
    }
}

impl NotebookItem {
    pub fn language_name(&self) -> Option<String> {
        self.notebook
            .metadata
            .language_info
            .as_ref()
            .map(|l| l.name.clone())
            .or(self
                .notebook
                .metadata
                .kernelspec
                .as_ref()
                .and_then(|spec| spec.language.clone()))
    }

    pub fn notebook_language(&self) -> impl Future<Output = Option<Arc<Language>>> + use<> {
        let language_name = self.language_name();
        let languages = self.languages.clone();

        async move {
            if let Some(language_name) = language_name {
                languages.language_for_name(&language_name).await.ok()
            } else {
                None
            }
        }
    }
}

impl EventEmitter<()> for NotebookItem {}

impl EventEmitter<ItemEvent> for NotebookEditor {}

// pub struct NotebookControls {
//     pane_focused: bool,
//     active_item: Option<Box<dyn ItemHandle>>,
//     // subscription: Option<Subscription>,
// }

// impl NotebookControls {
//     pub fn new() -> Self {
//         Self {
//             pane_focused: false,
//             active_item: Default::default(),
//             // subscription: Default::default(),
//         }
//     }
// }

// impl EventEmitter<ToolbarItemEvent> for NotebookControls {}

// impl Render for NotebookControls {
//     fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
//         div().child("notebook controls")
//     }
// }

// impl ToolbarItemView for NotebookControls {
//     fn set_active_pane_item(
//         &mut self,
//         active_pane_item: Option<&dyn workspace::ItemHandle>,
//         window: &mut Window, cx: &mut Context<Self>,
//     ) -> workspace::ToolbarItemLocation {
//         cx.notify();
//         self.active_item = None;

//         let Some(item) = active_pane_item else {
//             return ToolbarItemLocation::Hidden;
//         };

//         ToolbarItemLocation::PrimaryLeft
//     }

//     fn pane_focus_update(&mut self, pane_focused: bool, _window: &mut Window, _cx: &mut Context<Self>) {
//         self.pane_focused = pane_focused;
//     }
// }

impl Item for NotebookEditor {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn can_split(&self) -> bool {
        true
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.workspace = Some(workspace.weak_handle());
    }

    fn clone_on_split(
        &self,
        _workspace_id: Option<workspace::WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>>
    where
        Self: Sized,
    {
        // Each view keeps its own cells, so each needs its own item: with a
        // shared one, closing a tab would skip asking to save its changes
        // because another tab "still has it open".
        let has_unsaved_changes = self.has_unsaved_changes(cx);
        let cells = self.to_notebook(cx).cells;
        let set_aside_attachments = self.set_aside_attachments.clone();
        let item = self.notebook_item.read(cx);
        let mut notebook = item.notebook.clone();
        notebook.cells = cells;
        let copy = NotebookItem {
            buffer: item.buffer.clone(),
            baseline: item.baseline.clone(),
            own_unsaved_version: None,
            layout: item.layout.clone(),
            save_turn: item.save_turn.clone(),
            project_path: item.project_path.clone(),
            languages: item.languages.clone(),
            notebook,
            originals: self.cell_originals(cx),
            has_unsaved_changes,
        };
        let copy = cx.new(|_| copy);

        Task::ready(Some(cx.new(|cx| {
            let mut editor = Self::new(self.project.clone(), copy, window, cx);
            editor.change_count = usize::from(has_unsaved_changes);
            editor.set_aside_attachments = set_aside_attachments;
            editor
        })))
    }

    fn buffer_kind(&self, _: &App) -> workspace::item::ItemBufferKind {
        workspace::item::ItemBufferKind::Singleton
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(gpui::EntityId, &dyn project::ProjectItem),
    ) {
        f(self.notebook_item.entity_id(), self.notebook_item.read(cx))
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        self.notebook_item
            .read(cx)
            .buffer
            .read(cx)
            .file()
            .map(|file| file.file_name(cx).to_string())
            .unwrap_or_default()
            .into()
    }

    fn tab_content(&self, params: TabContentParams, window: &Window, cx: &App) -> AnyElement {
        Label::new(self.tab_content_text(params.detail.unwrap_or(0), cx))
            .single_line()
            .color(params.text_color())
            .when(params.preview, |this| this.italic())
            .into_any_element()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(IconName::Book.into())
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    // TODO
    fn pixel_position_of_cursor(&self, _: &App) -> Option<Point<Pixels>> {
        None
    }

    // TODO
    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        None
    }

    fn set_nav_history(
        &mut self,
        _: workspace::ItemNavHistory,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) {
        // TODO
    }

    fn capability(&self, cx: &App) -> Capability {
        self.notebook_item.read(cx).buffer.read(cx).capability()
    }

    fn toggle_read_only(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let buffer = self.notebook_item.read(cx).buffer.clone();
        buffer.update(cx, |buffer, cx| {
            let capability = match buffer.capability() {
                Capability::ReadWrite => Capability::Read,
                Capability::Read => Capability::ReadWrite,
                Capability::ReadOnly => Capability::ReadOnly,
            };
            buffer.set_capability(capability, cx);
        });
    }

    fn can_save(&self, cx: &App) -> bool {
        self.can_edit(cx)
    }

    fn save(
        &mut self,
        _options: SaveOptions,
        project: Entity<Project>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.write_notebook(project, None, cx)
    }

    fn can_save_as(&self, _cx: &App) -> bool {
        true
    }

    fn save_as(
        &mut self,
        project: Entity<Project>,
        path: ProjectPath,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.write_notebook(project, Some(path), cx)
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let buffer = self.notebook_item.read(cx).buffer.clone();
        // Only the notebook's own changes are given up here.
        let reload = if self.holds_text_of_another_tab(cx) {
            None
        } else {
            // The other tabs of this file share its undo history. Leaving this
            // step out of it would make them undo into broken JSON.
            let push_to_history = true;
            Some(project.update(cx, |project, cx| {
                project.reload_buffers(HashSet::from_iter([buffer.clone()]), push_to_history, cx)
            }))
        };

        // What the user gives up is what the notebook holds now.
        let given_up = self.text_versions(cx);

        cx.spawn_in(window, async move |this, cx| {
            if let Some(reload) = reload {
                reload.await?;
            }
            let (parsed, baseline) = buffer.read_with(cx, |buffer, cx| {
                (parse_buffer(buffer, cx), DiskBaseline::of(buffer))
            });
            let parsed = parsed.await;

            this.update_in(cx, |this, window, cx| {
                anyhow::ensure!(
                    this.text_versions(cx) == given_up,
                    mark(
                        "The notebook was edited while its changes were being discarded. \
                     The changes were kept."
                    )
                );
                match parsed {
                    Ok(parsed) => this.show_notebook(parsed, baseline, window, cx),
                    Err(error) => {
                        // The notebook's own changes are dropped all the same. Its cells
                        // stay those of the last text it could read, and follow the next.
                        let item = this.notebook_item.read(cx);
                        let last_read = ParsedNotebook {
                            notebook: item.notebook.clone(),
                            originals: item.originals.clone(),
                            layout: item.layout.clone(),
                            made_up_ids: HashSet::default(),
                        };
                        let baseline = item.baseline.clone();
                        this.show_notebook(last_read, baseline, window, cx);
                        this.report_unreadable(error, cx);
                    }
                }
                Ok(())
            })?
        })
    }

    fn conflict_prompt(&self, cx: &App) -> Option<ConflictPrompt> {
        if !self.holds_text_of_another_tab(cx) {
            return None;
        }
        Some(if self.file_changed_on_disk(cx) {
            OVERWRITE_DISK_AND_OTHER_TAB
        } else {
            OVERWRITE_OTHER_TAB
        })
    }

    /// The file, or the text other views of it are editing, is no longer what
    /// these cells came from, and saving them would replace it. A notebook with
    /// nothing of its own to save replaces nothing.
    fn has_conflict(&self, cx: &App) -> bool {
        if !self.has_unsaved_changes(cx) {
            return false;
        }
        let item = self.notebook_item.read(cx);
        item.buffer.read(cx).version() != item.baseline.buffer_version
            || self.file_changed_on_disk(cx)
    }

    fn has_deleted_file(&self, cx: &App) -> bool {
        self.notebook_item
            .read(cx)
            .buffer
            .read(cx)
            .file()
            .is_some_and(|file| file.disk_state() == DiskState::Deleted)
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.has_unsaved_changes(cx)
    }
}

impl ProjectItem for NotebookEditor {
    type Item = NotebookItem;

    fn for_project_item(
        project: Entity<Project>,
        _pane: Option<&Pane>,
        item: Entity<Self::Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(project, item, window, cx)
    }

    fn for_broken_project_item(
        abs_path: &Path,
        is_local: bool,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InvalidItemView> {
        Some(InvalidItemView::new(abs_path, is_local, error, window, cx))
    }
}

/// Stands between one kernel and the editor, so that a replaced kernel's late
/// messages are not taken for the current one's.
struct KernelRelay {
    editor: WeakEntity<NotebookEditor>,
}

impl KernelRelay {
    fn forward(
        &self,
        cx: &mut Context<Self>,
        deliver: impl FnOnce(&mut NotebookEditor, &mut Context<NotebookEditor>),
    ) {
        let relay = cx.entity_id();
        // Nothing to tell once the editor is closed.
        self.editor
            .update(cx, |editor, cx| {
                let current = editor.kernel_relay.as_ref().map(Entity::entity_id);
                if current == Some(relay) {
                    deliver(editor, cx);
                }
            })
            .ok();
    }
}

impl KernelSession for KernelRelay {
    fn route(&mut self, message: &JupyterMessage, window: &mut Window, cx: &mut Context<Self>) {
        self.forward(cx, |editor, cx| editor.route(message, window, cx));
    }

    fn kernel_errored(&mut self, error_message: Message, cx: &mut Context<Self>) {
        self.forward(cx, |editor, cx| editor.kernel_errored(error_message, cx));
    }
}

impl KernelSession for NotebookEditor {
    fn route(&mut self, message: &JupyterMessage, window: &mut Window, cx: &mut Context<Self>) {
        // Handle kernel status updates (these are broadcast to all)
        if let JupyterMessageContent::Status(status) = &message.content {
            if let Some(stopped) = kernel_stopped_message(&status.execution_state) {
                self.kernel_errored(stopped, cx);
                return;
            }
            self.kernel.set_execution_state(&status.execution_state);
            cx.notify();
        }

        if let JupyterMessageContent::KernelInfoReply(reply) = &message.content {
            self.kernel.set_kernel_info(reply);

            if let Some(language_info) = serde_json::to_value(&reply.language_info)
                .and_then(serde_json::from_value::<nbformat::v4::LanguageInfo>)
                .log_err()
            {
                self.notebook_item.update(cx, |item, cx| {
                    item.notebook.metadata.language_info = Some(language_info);
                    cx.emit(());
                });
            }
            cx.notify();
        }

        // The output to update can be in any cell, not only the one now running.
        if let JupyterMessageContent::UpdateDisplayData(update) = &message.content
            && let Some(display_id) = &update.transient.display_id
        {
            let mut changed = false;
            for cell in self.cell_map.values() {
                if let Cell::Code(cell) = cell {
                    changed |= cell.update(cx, |cell, cx| {
                        cell.update_display(display_id, update, window, cx)
                    });
                }
            }
            if changed {
                self.record_output_change(cx);
            }
        }

        // Handle cell-specific messages
        if let Some(parent_header) = &message.parent_header
            && let Some(cell_id) = self.execution_requests.get(&parent_header.msg_id)
            && let Some(Cell::Code(cell)) = self.cell_map.get(cell_id)
        {
            // Idle is the last thing a kernel says about a request.
            let finished = matches!(
                &message.content,
                JupyterMessageContent::Status(status)
                    if matches!(status.execution_state, ExecutionState::Idle)
            );
            let changed = cell.update(cx, |cell, cx| {
                if finished {
                    cell.finish_execution();
                }
                cell.handle_message(message, window, cx)
            });
            if finished {
                self.execution_requests.remove(&parent_header.msg_id);
            }
            if changed {
                self.record_output_change(cx);
            }
        }
    }

    fn kernel_errored(&mut self, error_message: Message, cx: &mut Context<Self>) {
        // What a dead kernel's sockets report next would hide why it died.
        self.kernel_relay = None;
        self.notify_user(tr!("Kernel error: {error}", error = error_message), cx);
        self.kernel = Kernel::ErroredLaunch(error_message);
        self.abandon_runs(cx);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "notebook_tests.rs"]
mod tests;
