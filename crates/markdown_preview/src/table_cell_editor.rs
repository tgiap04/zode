//! The editor over the one cell of the open table that is being edited.

use std::ops::Range;
use std::rc::Rc;

use editor::{Editor, EditorEvent, EditorMode, MultiBuffer, MultiBufferOffset};
use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};
use language::{Buffer, language_settings::SoftWrap};

use crate::markdown_preview_view::MarkdownPreviewView;
use crate::markup_hiding::refresh_cell_markup;
use crate::table_grid::TableGrid;
use crate::table_menu::table_menu;
use crate::table_model::{CellPosition, Table};
use crate::table_shown::ShownTable;

/// What is selected in a cell as it is entered, in offsets of its text.
pub(crate) enum CellSelection {
    All,
    At(usize),
    Range(Range<usize>),
}

impl MarkdownPreviewView {
    /// The grid over `table`, with the cell holding `selection` of its source being edited.
    pub(crate) fn new_table_grid(
        &mut self,
        table: Table,
        selection: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, TableGrid) {
        let (start_cell, start) = table.cell_at(selection.start);
        let (cell, end) = table.cell_at(selection.end);
        let selection = if start_cell == cell && start < end {
            CellSelection::Range(start..end)
        } else {
            CellSelection::At(end)
        };
        let shown = Rc::new(ShownTable::new(&table));
        let (editor, subscription) = self.new_cell_editor(&table, cell, selection, window, cx);
        let grid = TableGrid {
            base: table.clone(),
            table,
            cell,
            anchor: None,
            shown,
            step: None,
            _subscription: subscription,
        };
        (editor, grid)
    }

    fn new_cell_editor(
        &mut self,
        table: &Table,
        cell: CellPosition,
        selection: CellSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, Subscription) {
        let text = table.cell(cell);
        let range = match selection {
            CellSelection::All => 0..text.len(),
            CellSelection::At(offset) => {
                let offset = text.floor_char_boundary(offset.min(text.len()));
                offset..offset
            }
            CellSelection::Range(range) => range,
        };
        let columns = table.columns();
        let view = cx.weak_entity();
        let editor = cx.new(|cx| {
            // The buffer starts out holding the value: filling an empty one would be a step of
            // its own.
            let buffer = cx.new(|cx| Buffer::local(text, cx));
            let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
            let mode = EditorMode::AutoHeight {
                min_lines: 1,
                max_lines: None,
            };
            let mut editor = Editor::new(mode, buffer, None, window, cx);
            editor.set_use_modal_editing(false);
            editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
            editor.set_show_completions_on_input(Some(false));
            editor.set_custom_context_menu(move |editor, _, window, cx| {
                let focus = editor.focus_handle(cx);
                Some(table_menu(
                    view.clone(),
                    cell,
                    columns,
                    Some(focus),
                    window,
                    cx,
                ))
            });
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferOffset(range.start)..MultiBufferOffset(range.end)])
            });
            refresh_cell_markup(&mut editor, cell.row == 0, window, cx);
            editor
        });
        let subscription = cx.subscribe_in(&editor, window, Self::cell_editor_event);
        (editor, subscription)
    }

    fn cell_editor_event(
        &mut self,
        editor: &Entity<Editor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            event,
            EditorEvent::SelectionsChanged { .. }
                | EditorEvent::BufferEdited
                | EditorEvent::Edited { .. }
        ) {
            return;
        }
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        let Some(grid) = &edit.grid else {
            return;
        };
        let header = grid.cell.row == 0;
        if let EditorEvent::SelectionsChanged { local: true } = event {
            edit.reveal_cursor = true;
            cx.notify();
        }
        editor.update(cx, |editor, cx| {
            refresh_cell_markup(editor, header, window, cx)
        });
        if matches!(event, EditorEvent::Edited { .. }) {
            self.write_cell(cx);
        }
    }

    /// Enters another cell of the open table.
    pub(crate) fn focus_cell(
        &mut self,
        cell: CellPosition,
        selection: CellSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(grid) = self.block_edit.as_ref().and_then(|edit| edit.grid.as_ref()) else {
            return;
        };
        let table = grid.table.clone();
        let cell = CellPosition {
            row: cell.row.min(table.rows().saturating_sub(1)),
            column: cell.column.min(table.columns().saturating_sub(1)),
        };
        // An edit from elsewhere must not take the focus from where it is.
        let had_focus = self.block_has_focus(window, cx);
        let (editor, subscription) = self.new_cell_editor(&table, cell, selection, window, cx);
        if had_focus {
            window.focus(&editor.focus_handle(cx), cx);
        }
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        let Some(grid) = &mut edit.grid else {
            return;
        };
        grid.cell = cell;
        grid.base = table;
        grid.step = None;
        grid._subscription = subscription;
        edit.editor = editor;
        edit.reveal_cursor = true;
        self.anchor_cell(cx);
        cx.notify();
    }
}
