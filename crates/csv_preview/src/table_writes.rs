//! Every change the table makes to the source editor's buffer, and what is said when one is
//! not made.

use std::{fmt, slice::from_ref};

use editor::{
    Editor,
    actions::{Redo, Undo},
};
use gpui::{ClipboardItem, Context, ElementId, Window};
use text::BufferSnapshot;
use util::ResultExt as _;
use workspace::{Toast, item::ItemEvent, notifications::NotificationId};

use crate::{
    CsvPreviewView, can_add_column,
    delimiter::is_tsv,
    editing::{
        Side, TextEdit, delete_column_edits, delete_row_edit, insert_column_edits, insert_row_edit,
        keeps_delimiter, write_cell_edit, write_quoted_cell_edit,
    },
    parser::ParsedRecord,
    table_data_engine::sorting_by_column::AppliedSorting,
    targets::{CellTarget, RecordTarget},
    types::{AnyColumn, DisplayRow},
};

/// How much of a value that was not written is shown; all of it can be copied.
const SHOWN_VALUE_CHARACTERS: usize = 200;

/// Why the table did not write to the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteFailure {
    ReadOnly,
    RowChanged,
    ColumnsChanged,
    RowGone,
    UnterminatedQuote,
    DelimiterWouldChange,
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            WriteFailure::ReadOnly => "the file is read-only",
            WriteFailure::RowChanged => "the row was changed elsewhere",
            WriteFailure::ColumnsChanged => "the columns were changed elsewhere",
            WriteFailure::RowGone => "the row is no longer there",
            WriteFailure::UnterminatedQuote => "a quote in that row is never closed",
            WriteFailure::DelimiterWouldChange => {
                "the file would then be opened with another delimiter"
            }
        })
    }
}

struct UnwrittenChange;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableOperation {
    InsertRowAbove,
    InsertRowBelow,
    DeleteRow,
    InsertColumnLeft,
    InsertColumnRight,
    DeleteColumn,
}

/// What the table wrote, for as long as it does not show it.
pub(crate) struct OwnWrite {
    /// The buffer right after the write.
    pub source: BufferSnapshot,
    /// The operation and the record and column it was done at; `None` when it was one cell, which
    /// moves nothing.
    operation: Option<(TableOperation, usize, usize)>,
}

impl OwnWrite {
    /// Where the write took the cell that was in `column` of the record at `record_index`.
    pub(crate) fn moved(
        &self,
        (record_index, column): (usize, AnyColumn),
    ) -> Option<(usize, AnyColumn)> {
        let Some((operation, at_record, at_column)) = self.operation else {
            return Some((record_index, column));
        };
        Some((
            operation.moved_record(at_record, record_index)?,
            AnyColumn(operation.moved_column(at_column, column.0)?),
        ))
    }
}

impl TableOperation {
    /// Where the record at `record_index` is once this was done on the one at `at`.
    fn moved_record(self, at: usize, record_index: usize) -> Option<usize> {
        match self {
            TableOperation::InsertRowAbove if at <= record_index => Some(record_index + 1),
            TableOperation::InsertRowBelow if at < record_index => Some(record_index + 1),
            TableOperation::DeleteRow if at < record_index => Some(record_index - 1),
            TableOperation::DeleteRow if at == record_index => None,
            _ => Some(record_index),
        }
    }

    /// Where `column` is once this was done on the one at `at`.
    fn moved_column(self, at: usize, column: usize) -> Option<usize> {
        match self {
            TableOperation::InsertColumnLeft if at <= column => Some(column + 1),
            TableOperation::InsertColumnRight if at < column => Some(column + 1),
            TableOperation::DeleteColumn if at < column => Some(column - 1),
            TableOperation::DeleteColumn if at == column => None,
            _ => Some(column),
        }
    }

    fn moves_columns(self) -> bool {
        matches!(
            self,
            TableOperation::InsertColumnLeft
                | TableOperation::InsertColumnRight
                | TableOperation::DeleteColumn
        )
    }

    /// Whether this, done on the record at `record_index`, would reach into a quote that is never
    /// closed. Such a quote holds the rest of the file, so only the last record can have one.
    fn reaches_unclosed_quote(self, records: &[ParsedRecord], record_index: usize) -> bool {
        let reached = match self {
            TableOperation::InsertRowAbove => None,
            TableOperation::InsertRowBelow | TableOperation::DeleteRow => records.get(record_index),
            _ => records.last(),
        };
        reached.is_some_and(|record| record.unterminated)
    }
}

impl CsvPreviewView {
    pub(crate) fn is_writable(&self, cx: &Context<Self>) -> bool {
        let editor = self.editor_state().editor.read(cx);
        editor.buffer().read(cx).is_singleton() && !editor.read_only(cx)
    }

    pub(crate) fn display_row_of_record(&self, record_index: usize) -> Option<DisplayRow> {
        let data_row = record_index.checked_sub(1)?;
        self.engine
            .d2d_mapping()
            .sorted_rows
            .iter()
            .position(|row| row.0 == data_row)
            .map(DisplayRow)
    }

    fn require_writable(&self, cx: &Context<Self>) -> Result<(), WriteFailure> {
        self.is_writable(cx)
            .then_some(())
            .ok_or(WriteFailure::ReadOnly)
    }

    /// Writes `value` into the targeted cell of the buffer as it is now.
    pub(crate) fn write_cell(
        &mut self,
        target: &CellTarget,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), WriteFailure> {
        self.require_writable(cx)?;
        self.sync_contents(cx);
        let record_index = match self.find_cell(target) {
            Ok(record_index) => record_index,
            // Nothing is lost when somebody else has already written the same.
            Err(_) if self.already_written(target, value) => return Ok(()),
            Err(failure) => return Err(failure),
        };
        let contents = &self.engine.contents;
        if contents
            .records
            .get(record_index)
            .is_some_and(|record| record.unterminated)
        {
            return Err(WriteFailure::UnterminatedQuote);
        }
        let extension = self.source_extension(cx);
        let text = contents
            .source
            .as_ref()
            .ok_or(WriteFailure::RowGone)?
            .text();
        let (records, delimiter) = (&contents.records, contents.delimiter);
        let keeps = |edit: &TextEdit| {
            keeps_delimiter(&text, from_ref(edit), delimiter, extension.as_deref())
        };
        let column = target.column.0;
        let mut edit = write_cell_edit(records, record_index, column, value, delimiter)
            .ok_or(WriteFailure::UnterminatedQuote)?;
        if !keeps(&edit) {
            edit = write_quoted_cell_edit(records, record_index, column, value, delimiter)
                .filter(keeps)
                .ok_or(WriteFailure::DelimiterWouldChange)?;
        }
        self.apply_edits(vec![edit], None, window, cx);
        Ok(())
    }

    pub(crate) fn clear_selected_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What the user has just typed counts as seen, even where the table is still to show it.
        self.show_own_write(cx);
        let Some(cell) = self.selected else {
            return;
        };
        if self.cell_value(cell).is_empty() {
            return;
        }
        let Some(target) = self.cell_target(cell) else {
            return;
        };
        if let Err(failure) = self.write_cell(&target, "", window, cx) {
            self.report_unwritten(failure, None, cx);
        }
    }

    /// Says that a change was not made, and hands back what was typed, if anything was.
    pub(crate) fn report_unwritten(
        &mut self,
        failure: WriteFailure,
        typed: Option<String>,
        cx: &mut Context<Self>,
    ) {
        log::warn!("The table did not write a change: {failure}");
        let toast = match typed {
            Some(typed) => {
                // Each value gets a notice of its own: replacing one would lose what it holds.
                self.unwritten_values += 1;
                let id = NotificationId::composite::<UnwrittenChange>(ElementId::Name(
                    format!("{}-{}", cx.entity_id(), self.unwritten_values).into(),
                ));
                let shown = util::truncate_and_trailoff(&typed, SHOWN_VALUE_CHARACTERS);
                Toast::new(
                    id,
                    format!("The cell was not written: {failure}. You typed: {shown}"),
                )
                .on_click("Copy Value", move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(typed.clone()));
                })
            }
            None => Toast::new(
                NotificationId::unique::<UnwrittenChange>(),
                format!("The table changed nothing: {failure}."),
            ),
        };
        let workspace = self.workspace.clone();
        // Deferred, because a commit can run while the workspace is being updated.
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| workspace.show_toast(toast, cx))
                .log_err();
        });
    }

    /// A row or column operation on the record and column a context menu was opened on.
    pub(crate) fn perform(
        &mut self,
        operation: TableOperation,
        target: &RecordTarget,
        column: Option<AnyColumn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(failure) = self.require_writable(cx) {
            self.report_unwritten(failure, None, cx);
            return;
        }
        self.sync_contents(cx);
        let found = self.find_record(target).and_then(|record_index| {
            if operation.moves_columns() {
                self.require_same_columns(target)?;
            }
            Ok(record_index)
        });
        let record_index = match found {
            Ok(record_index) => record_index,
            Err(failure) => {
                self.report_unwritten(failure, None, cx);
                return;
            }
        };
        let extension = self.source_extension(cx);
        let is_tsv = is_tsv(extension.as_deref());
        let contents = &self.engine.contents;
        let Some(source) = contents.source.as_ref() else {
            return;
        };
        let records = &contents.records;
        if operation.reaches_unclosed_quote(records, record_index) {
            self.report_unwritten(WriteFailure::UnterminatedQuote, None, cx);
            return;
        }
        let (delimiter, column_count) = (contents.delimiter, contents.number_of_cols);
        let column = column.map(|column| column.0);
        let text = source.text();
        let insert_row =
            |side| insert_row_edit(&text, records, record_index, side, column_count, delimiter);

        let edits: Vec<TextEdit> = match (operation, column) {
            (TableOperation::InsertRowAbove, _) => insert_row(Side::Before).into_iter().collect(),
            (TableOperation::InsertRowBelow, _) => insert_row(Side::After).into_iter().collect(),
            // Record 0 is the header.
            (TableOperation::DeleteRow, _) if record_index > 0 => {
                delete_row_edit(&text, records, record_index)
                    .into_iter()
                    .collect()
            }
            (TableOperation::InsertColumnLeft, Some(column)) if can_add_column(column_count) => {
                insert_column_edits(records, column, Side::Before, delimiter)
            }
            (TableOperation::InsertColumnRight, Some(column)) if can_add_column(column_count) => {
                insert_column_edits(records, column, Side::After, delimiter)
            }
            (TableOperation::DeleteColumn, Some(column)) if column_count > 1 => {
                delete_column_edits(records, column, delimiter, is_tsv)
            }
            _ => Vec::new(),
        };
        if edits.is_empty() {
            // The menu offers only what can be done, so the file is no longer what it was then.
            let failure = if operation.moves_columns() {
                WriteFailure::ColumnsChanged
            } else {
                WriteFailure::RowChanged
            };
            self.report_unwritten(failure, None, cx);
            return;
        }
        if !keeps_delimiter(&text, &edits, delimiter, extension.as_deref()) {
            self.report_unwritten(WriteFailure::DelimiterWouldChange, None, cx);
            return;
        }

        let column = column.unwrap_or(0);
        self.shift_sorting(operation, column);
        self.apply_edits(edits, Some((operation, record_index, column)), window, cx);
    }

    /// Keeps the sort on the column it was applied to when columns move under it.
    fn shift_sorting(&mut self, operation: TableOperation, column: usize) {
        let Some(sorting) = self.engine.applied_sorting else {
            return;
        };
        let sorted = operation.moved_column(column, sorting.col_idx.0);
        self.engine.applied_sorting = sorted.map(|column| AppliedSorting {
            col_idx: AnyColumn(column),
            ..sorting
        });
    }

    /// Applies the edits to the source buffer, which the table shows as it is, as one undo step.
    fn apply_edits(
        &mut self,
        edits: Vec<TextEdit>,
        operation: Option<(TableOperation, usize, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.editor_state().editor.clone();
        editor.update(cx, |editor, cx| {
            // Without this, two quick writes would be undone together.
            editor.finalize_last_transaction(cx);
            editor.transact(window, cx, |editor, _, cx| {
                if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                    buffer.update(cx, |buffer, cx| {
                        buffer.edit(edits, None, cx);
                    });
                }
            });
            editor.finalize_last_transaction(cx);
        });
        let buffer = self.editor_state().editor.read(cx).buffer().read(cx);
        self.own_write = buffer
            .as_singleton()
            .map(|buffer| buffer.read(cx).text_snapshot())
            // A write that left the buffer alone moved nothing either.
            .filter(|source| {
                let shown = self.engine.contents.source.as_ref();
                shown.is_none_or(|shown| shown.version() != source.version())
            })
            .map(|source| OwnWrite { source, operation });
        self.parse_own_change(cx);
        cx.emit(ItemEvent::Edit);
        cx.emit(ItemEvent::UpdateTab);
    }

    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_history(window, cx, |editor, window, cx| {
            editor.undo(&Undo, window, cx)
        });
    }

    pub(crate) fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_history(window, cx, |editor, window, cx| {
            editor.redo(&Redo, window, cx)
        });
    }

    /// Both sides of the step are read from the buffer as it is, not from what the table has got
    /// round to showing, so that what happens to the sort does not depend on the parse.
    fn step_history(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        step: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>),
    ) {
        self.sync_contents(cx);
        let columns = self.engine.contents.number_of_cols;
        let editor = self.editor_state().editor.clone();
        editor.update(cx, |editor, cx| step(editor, window, cx));
        self.sync_contents(cx);
        // Undo and redo do not say which columns moved, so a sort by position cannot follow.
        if self.engine.contents.number_of_cols != columns {
            self.engine.applied_sorting = None;
            self.apply_sort();
        }
        cx.emit(ItemEvent::Edit);
    }
}
