use editor::{Editor, EditorEvent};
use gpui::{
    AppContext, Entity, FocusHandle, ListAlignment, Subscription, Task, WeakEntity, actions,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use ui::{
    AbsoluteLength, ResizableColumnsState, TableInteractionState, TableResizeBehavior, prelude::*,
};
use workspace::{Pane, SplitDirection, Workspace, item::ItemEvent};

use crate::{
    cell_editor::CellEditor,
    history::UnshownStep,
    parser::EditorState,
    renderer::TableContextMenu,
    selection::CellPosition,
    settings::CsvPreviewSettings,
    table_data_engine::TableDataEngine,
    table_writes::{OwnWrite, WriteFailure},
    targets::Aim,
    types::TableLikeContent,
    waiting::Waiting,
};

mod cell_editor;
mod delimiter;
mod editing;
mod filter_field;
mod history;
mod item;
mod kept_rows;
mod moving;
mod parser;
mod renderer;
mod selection;
mod settings;
mod table_data_engine;
mod table_writes;
mod targets;
#[cfg(test)]
mod tests;
mod types;
mod waiting;

actions!(
    csv,
    [
        OpenPreview,
        OpenPreviewToTheSide,
        /// Moves the selected row above the row shown before it.
        MoveRowUp,
        /// Moves the selected row below the row shown after it.
        MoveRowDown,
        /// Moves the selected column one place to the left.
        MoveColumnLeft,
        /// Moves the selected column one place to the right.
        MoveColumnRight,
    ]
);

/// Each shown column is an element in every row on screen, so a line with very many delimiters is
/// not drawn in full.
const MAX_SHOWN_COLUMNS: usize = 500;

/// A column added to a file this wide would push one out of the shown ones.
fn can_add_column(column_count: usize) -> bool {
    column_count < MAX_SHOWN_COLUMNS
}

pub struct CsvPreviewView {
    pub(crate) engine: TableDataEngine,

    pub(crate) focus_handle: FocusHandle,
    active_editor_state: EditorState,
    pub(crate) table_interaction_state: Entity<TableInteractionState>,
    pub(crate) column_widths: ColumnWidths,
    pub(crate) parsing_task: Option<Task<anyhow::Result<()>>>,
    pub(crate) settings: CsvPreviewSettings,
    /// Performance metrics for debugging and monitoring CSV operations.
    pub(crate) performance_metrics: PerformanceMetrics,
    pub(crate) list_state: gpui::ListState,
    /// Time when the last parsing operation ended, used for smart debouncing
    pub(crate) last_parse_end_time: Option<std::time::Instant>,
    /// Set once the table has pointed at something to write: what the columns mean must not
    /// change under the user's own edits.
    pub(crate) pinned_delimiter: Option<delimiter::Delimiter>,
    /// The delimiter picked by hand; `None` leaves it to the file.
    pub(crate) chosen_delimiter: Option<delimiter::Delimiter>,
    pub(crate) filter_editor: Entity<Editor>,
    _filter_subscription: Subscription,
    /// Set when a move lands where there is no window to scroll with.
    pub(crate) reveal_selection: bool,
    /// The address of the link the button went down on.
    pub(crate) pressed_link: Option<String>,
    pub(crate) selected: Option<CellPosition>,
    pub(crate) aim: Option<Aim>,
    /// What the table wrote last, until it shows it.
    pub(crate) own_write: Option<OwnWrite>,
    /// The undo or redo made last, until the table shows it.
    pub(crate) history_step: Option<UnshownStep>,
    /// Set when the delimiter is picked, until the table shows the file split by it.
    pub(crate) is_split_outdated: bool,
    /// What is to be done once the table has caught up with a large file.
    pub(crate) waiting: Waiting,
    pub(crate) cell_editor: Option<CellEditor>,
    pub(crate) context_menu: Option<TableContextMenu>,
    /// Set when the cell editor is dropped where there is no window to move the focus with.
    pub(crate) restore_focus: bool,
    /// Where a change that could not be made is reported.
    pub(crate) workspace: WeakEntity<Workspace>,
    pub(crate) unwritten_values: usize,
    /// Has a test treat a short text as a large file.
    #[cfg(test)]
    pub(crate) parsed_here_bytes: Option<usize>,
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        CsvPreviewView::register(workspace);
    })
    .detach()
}

impl CsvPreviewView {
    pub(crate) fn shown_column_count(&self) -> usize {
        self.engine.contents.number_of_cols.min(MAX_SHOWN_COLUMNS)
    }

    pub(crate) fn sync_column_widths(&self, cx: &mut Context<Self>) {
        // plus 1 for the row identifier column
        let cols = self.shown_column_count() + 1;
        let line_number_width = self.calculate_row_identifier_column_width();

        let mut widths: Vec<AbsoluteLength> = vec![AbsoluteLength::Pixels(px(150.)); cols];
        widths[0] = AbsoluteLength::Pixels(px(line_number_width));

        let mut resize_behaviors = vec![TableResizeBehavior::Resizable; cols];
        resize_behaviors[0] = TableResizeBehavior::None;

        self.column_widths.widths.update(cx, |state, _cx| {
            if state.cols() != cols {
                *state = ResizableColumnsState::new(cols, widths, resize_behaviors);
            } else {
                state.set_column_configuration(
                    0,
                    AbsoluteLength::Pixels(px(line_number_width)),
                    TableResizeBehavior::None,
                );
            }
        });
    }

    pub fn register(workspace: &mut Workspace) {
        workspace
            .register_action(|workspace, _: &OpenPreview, window, cx| {
                let Some(editor) = Self::resolve_active_item_as_csv_editor(workspace, cx) else {
                    return;
                };
                let pane = workspace.active_pane().clone();
                Self::open_in_pane(&pane, &editor, true, window, cx);
            })
            .register_action(|workspace, _: &OpenPreviewToTheSide, window, cx| {
                let Some(editor) = Self::resolve_active_item_as_csv_editor(workspace, cx) else {
                    return;
                };
                let pane = workspace
                    .find_pane_in_direction(SplitDirection::Right, cx)
                    .unwrap_or_else(|| {
                        workspace.split_pane(
                            workspace.active_pane().clone(),
                            SplitDirection::Right,
                            window,
                            cx,
                        )
                    });
                Self::open_in_pane(&pane, &editor, false, window, cx);
            });
    }

    /// Goes to the table of `editor` in `pane`, or adds one there.
    fn open_in_pane(
        pane: &Entity<Pane>,
        editor: &Entity<Editor>,
        focus_new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let existing = pane
            .read(cx)
            .items_of_type::<CsvPreviewView>()
            .find(|view| view.read(cx).active_editor_state.editor == *editor);
        let index = existing.and_then(|view| pane.read(cx).index_for_item(&view));
        if let Some(index) = index {
            pane.update(cx, |pane, cx| {
                pane.activate_item(index, true, true, window, cx);
            });
        } else {
            let csv_preview = Box::new(Self::new(editor, window, cx));
            pane.update(cx, |pane, cx| {
                pane.add_item(csv_preview, focus_new_tab, focus_new_tab, None, window, cx);
            });
        }
        cx.notify();
    }

    fn new(
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let contents = TableLikeContent::default();
        let workspace = cx.weak_entity();
        let table_interaction_state = cx.new(|cx| {
            TableInteractionState::new(cx).with_custom_scrollbar(ui::Scrollbars::for_settings::<
                editor::EditorSettingsScrollbarProxy,
            >())
        });

        cx.new(|cx| {
            let (filter_editor, filter_subscription) = Self::new_filter_editor(window, cx);
            let subscription = cx.subscribe(
                editor,
                |this: &mut CsvPreviewView, _editor, event: &EditorEvent, cx| match event {
                    // `Edited` is only this editor's own typing; another view of the same
                    // buffer shows up as `BufferEdited`.
                    EditorEvent::Edited { .. } | EditorEvent::BufferEdited => {
                        this.parse_csv_from_active_editor(true, cx);
                    }
                    EditorEvent::DirtyChanged => {
                        this.parse_csv_from_active_editor(true, cx);
                        cx.emit(ItemEvent::UpdateTab);
                    }
                    EditorEvent::Saved
                    | EditorEvent::TitleChanged
                    | EditorEvent::FileHandleChanged => cx.emit(ItemEvent::UpdateTab),
                    _ => {}
                },
            );

            let mut view = CsvPreviewView {
                focus_handle: cx.focus_handle(),
                active_editor_state: EditorState {
                    editor: editor.clone(),
                    _subscription: subscription,
                },
                table_interaction_state,
                column_widths: ColumnWidths::new(cx, 1),
                parsing_task: None,
                performance_metrics: PerformanceMetrics::default(),
                list_state: gpui::ListState::new(contents.rows.len(), ListAlignment::Top, px(1.)),
                settings: CsvPreviewSettings::default(),
                last_parse_end_time: None,
                pinned_delimiter: None,
                chosen_delimiter: None,
                filter_editor,
                _filter_subscription: filter_subscription,
                reveal_selection: false,
                pressed_link: None,
                selected: None,
                aim: None,
                own_write: None,
                history_step: None,
                is_split_outdated: false,
                waiting: Waiting::default(),
                cell_editor: None,
                context_menu: None,
                restore_focus: false,
                workspace,
                unwritten_values: 0,
                #[cfg(test)]
                parsed_here_bytes: None,
                engine: TableDataEngine::default(),
            };

            let view_id = cx.entity_id();
            cx.on_release(move |view, cx| {
                view.report_given_up(WriteFailure::TableClosed, view_id, cx);
            })
            .detach();
            view.parse_csv_from_active_editor(false, cx);
            view
        })
    }

    pub(crate) fn editor_state(&self) -> &EditorState {
        &self.active_editor_state
    }
    pub(crate) fn apply_sort(&mut self) {
        let selected = self.selected_place();
        self.performance_metrics.record("Sort", || {
            self.engine.calculate_d2d_mapping();
        });
        self.selected =
            selected.and_then(|(record_index, column)| self.cell_at(record_index, column));
    }

    /// Update ordered indices when ordering or content changes
    pub(crate) fn apply_filter_sort(&mut self) {
        self.performance_metrics.record("Filter&sort", || {
            self.engine.calculate_d2d_mapping();
        });

        self.reset_list_state();
    }

    pub(crate) fn reset_list_state(&mut self) {
        // Update list state with filtered row count
        let visible_rows = self.engine.d2d_mapping().visible_row_count();
        self.list_state = gpui::ListState::new(visible_rows, ListAlignment::Top, px(100.));
    }

    pub fn resolve_active_item_as_csv_editor(
        workspace: &Workspace,
        cx: &mut Context<Workspace>,
    ) -> Option<Entity<Editor>> {
        let editor = workspace
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx))?;
        Self::is_csv_file(&editor, cx).then_some(editor)
    }

    fn is_csv_file(editor: &Entity<Editor>, cx: &App) -> bool {
        editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| {
                buffer
                    .read(cx)
                    .file()
                    .and_then(|file| file.path().extension())
                    .map(|extension| {
                        extension.eq_ignore_ascii_case("csv")
                            || extension.eq_ignore_ascii_case("tsv")
                    })
            })
            .unwrap_or(false)
    }
}

#[derive(Debug, Default)]
pub struct PerformanceMetrics {
    /// Map of timing metrics with their duration and measurement time.
    pub timings: HashMap<&'static str, (Duration, Instant)>,
    /// List of display indices that were rendered in the current frame.
    pub rendered_indices: Vec<usize>,
}
impl PerformanceMetrics {
    pub fn record<F, R>(&mut self, name: &'static str, mut f: F) -> R
    where
        F: FnMut() -> R,
    {
        let start_time = Instant::now();
        let ret = f();
        let duration = start_time.elapsed();
        self.timings.insert(name, (duration, Instant::now()));
        ret
    }

    /// Displays all metrics sorted A-Z in format: `{name}: {took}ms {ago}s ago`
    pub fn display(&self) -> String {
        let mut metrics = self.timings.iter().collect::<Vec<_>>();
        metrics.sort_by_key(|&(name, _)| *name);
        metrics
            .iter()
            .map(|(name, (duration, time))| {
                let took = duration.as_secs_f32() * 1000.;
                let ago = time.elapsed().as_secs();
                format!("{name}: {took:.2}ms {ago}s ago")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Get timing for a specific metric
    pub fn get_timing(&self, name: &str) -> Option<Duration> {
        self.timings.get(name).map(|(duration, _)| *duration)
    }
}

/// Holds state of column widths for a table component in CSV preview.
pub(crate) struct ColumnWidths {
    pub widths: Entity<ResizableColumnsState>,
}

impl ColumnWidths {
    pub(crate) fn new(cx: &mut Context<CsvPreviewView>, cols: usize) -> Self {
        Self {
            widths: cx.new(|_cx| {
                ResizableColumnsState::new(
                    cols,
                    vec![AbsoluteLength::Pixels(px(150.)); cols],
                    vec![ui::TableResizeBehavior::Resizable; cols],
                )
            }),
        }
    }
}
