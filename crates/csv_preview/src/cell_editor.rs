//! The editor that sits over a cell while its value is being changed.

use editor::{Editor, EditorEvent, EditorMode, MultiBuffer, actions::SelectAll};
use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};
use language::Buffer;
use text::BufferSnapshot;
use ui::SharedString;
use workspace::item::ItemEvent;

use crate::{
    CsvPreviewView,
    selection::{CellPosition, Movement},
    table_writes::{TableChange, WriteFailure},
    targets::CellTarget,
};

pub(crate) struct CellEditor {
    pub cell: CellPosition,
    pub target: CellTarget,
    original: SharedString,
    /// What the editor was opened with, when the table had yet to show something of its own. The
    /// original is only what it showed then, so whatever is typed counts, even the same again.
    opened_with: Option<BufferSnapshot>,
    pub editor: Entity<Editor>,
    _subscription: Subscription,
}

impl CellEditor {
    /// What was typed, if it differs from the value the editor was opened on.
    pub(crate) fn changed_value(&self, cx: &ui::App) -> Option<String> {
        let editor = self.editor.read(cx);
        let value = editor.text(cx);
        let is_typed_in = || {
            let buffer = editor.buffer().read(cx).as_singleton();
            let opened_with = self.opened_with.as_ref();
            opened_with
                .zip(buffer)
                .is_some_and(|(opened_with, buffer)| {
                    buffer.read(cx).version() != *opened_with.version()
                })
        };
        (value != self.original.as_ref() || is_typed_in()).then_some(value)
    }
}

impl CsvPreviewView {
    pub(crate) fn start_editing(
        &mut self,
        cell: CellPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_aim(cell);
        self.open_aimed_cell(window, cx);
    }

    /// Opens the cell only if it still reads as it did when the user pointed at it. An empty cell
    /// looks the same whatever row it is in, so the user would not see that it is another.
    pub(crate) fn open_aimed_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(window, cx);
        if !self.is_writable(cx) {
            return;
        }
        let Some(aimed) = self.resolve_aim(cx) else {
            return;
        };
        let (cell, unshown) = match self.find_cell(&aimed) {
            Ok(record_index) => (
                self.cell_at(record_index, aimed.column),
                self.unshown_value(record_index, aimed.column),
            ),
            Err(failure) => {
                self.report_unwritten(failure, None, cx);
                return;
            }
        };
        // Committing the cell that was open can have taken this row out of the filtered view.
        let Some(cell) = cell else {
            return;
        };
        let Some(target) = self.cell_target(cell) else {
            return;
        };
        let original = unshown.map_or_else(|| self.cell_value(cell), SharedString::from);
        let editor = cx.new(|cx| {
            // The buffer starts out holding the value: filling an empty one would be a step that
            // undo takes back, leaving the cell empty.
            let buffer = cx.new(|cx| Buffer::local(original.to_string(), cx));
            let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
            let mode = EditorMode::AutoHeight {
                min_lines: 1,
                max_lines: Some(6),
            };
            let mut editor = Editor::new(mode, buffer, None, window, cx);
            editor.set_use_modal_editing(false);
            editor.select_all(&SelectAll, window, cx);
            editor
        });
        let opened_with = self
            .has_unshown_changes()
            .then(|| editor.read(cx).buffer().read(cx).as_singleton())
            .flatten()
            .map(|buffer| buffer.read(cx).text_snapshot());
        let subscription = cx.subscribe_in(&editor, window, Self::handle_cell_editor_event);
        window.focus(&editor.focus_handle(cx), cx);
        self.selected = Some(cell);
        // The selection follows its record, which may have left the view; an editor that is not
        // drawn takes no input.
        self.scroll_to_selection(window, cx);
        self.cell_editor = Some(CellEditor {
            cell,
            target,
            original,
            opened_with,
            editor,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn handle_cell_editor_event(
        &mut self,
        editor: &Entity<Editor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // The editor's own right-click menu takes focus from it without ending the edit.
            EditorEvent::Blurred if !editor.focus_handle(cx).contains_focused(window, cx) => {
                self.commit_edit(window, cx);
            }
            EditorEvent::BufferEdited => {
                cx.emit(ItemEvent::UpdateTab);
                cx.notify();
            }
            _ => {}
        }
    }

    fn end_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<CellEditor> {
        let cell_editor = self.cell_editor.take()?;
        // A commit caused by focus moving elsewhere must leave the focus where it went.
        if cell_editor
            .editor
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            window.focus(&self.focus_handle, cx);
        }
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
        Some(cell_editor)
    }

    /// Writes the value being edited, if there is one and it differs. A value that cannot be
    /// written is reported along with what was typed, and why is returned; one that has to wait
    /// is reported when its turn comes.
    pub(crate) fn commit_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<WriteFailure> {
        let cell_editor = self.end_editing(window, cx)?;
        let failure = cell_editor.changed_value(cx).and_then(|value| {
            let change = TableChange::Cell {
                target: cell_editor.target.clone(),
                value: value.clone(),
                is_typed: true,
            };
            let failure = self.write(change, window, cx).err()?;
            self.report_unwritten(failure, Some(value), cx);
            Some(failure)
        });
        // A write still to be shown brings the rows up to date then.
        if self.own_write.is_none() && self.waiting.is_empty() {
            self.release_edited_row(cx);
        }
        failure
    }

    pub(crate) fn commit_and_move(
        &mut self,
        movement: Movement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_edit(window, cx);
        // The selection is gone if the row under the editor became another one.
        if self.selected.is_some() {
            self.move_selection(movement, window, cx);
        }
    }

    pub(crate) fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_editing(window, cx);
        self.release_edited_row(cx);
    }

    /// Keeps the editor over its row after a re-parse. A cell that changed underneath keeps it
    /// too: that is told when the value is committed. A row that is gone takes the editor along.
    pub(crate) fn relocate_cell_editor(&mut self, cx: &mut Context<Self>) {
        let Some(mut cell_editor) = self.cell_editor.take() else {
            return;
        };
        if let Some(record_index) = self.locate_record(&cell_editor.target.record) {
            let row = self.display_row_of_record(record_index);
            // An editor that is not drawn takes no input.
            if row != cell_editor.cell.row {
                self.scroll_to_row(row, cx);
            }
            cell_editor.cell = CellPosition::new(row, cell_editor.target.column);
            self.cell_editor = Some(cell_editor);
            return;
        }

        if let Some(value) = cell_editor.changed_value(cx) {
            self.report_unwritten(WriteFailure::RowGone, Some(value), cx);
        }
        // No window here: the next frame gives the table its focus back.
        self.restore_focus = true;
        cx.emit(ItemEvent::UpdateTab);
    }
}
