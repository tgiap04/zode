//! Every change the table makes to the source editor's buffer, and what is said when one is
//! not made.

use std::{fmt, slice::from_ref};

use gpui::{ClipboardItem, Context, ElementId, Window};
use i18n::{t, tr};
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
    moving::{move_row_edits, swap_column_edits},
    parser::ParsedRecord,
    targets::{CellTarget, RecordTarget},
    types::{AnyColumn, DataRow, DisplayRow},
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
    RowsSorted,
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            WriteFailure::ReadOnly => t("the file is read-only"),
            WriteFailure::RowChanged => t("the row was changed elsewhere"),
            WriteFailure::ColumnsChanged => t("the columns were changed elsewhere"),
            WriteFailure::RowGone => t("the row is no longer there"),
            WriteFailure::UnterminatedQuote => t("a quote in that row is never closed"),
            WriteFailure::DelimiterWouldChange => {
                t("the file would then be opened with another delimiter")
            }
            WriteFailure::RowsSorted => t("rows cannot be moved while the table is sorted"),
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
    MoveRowUp,
    MoveRowDown,
    MoveColumnLeft,
    MoveColumnRight,
}

/// What the table wrote, for as long as it does not show it.
pub(crate) struct OwnWrite {
    /// The buffer right after the write.
    pub source: BufferSnapshot,
    /// `None` when it was one cell, which moves nothing.
    change: Option<Change>,
}

/// An operation on rows or columns, and where it was done.
#[derive(Clone, Copy)]
pub(crate) struct Change {
    operation: TableOperation,
    record_index: usize,
    column: usize,
    /// Where a moved row went; the record itself for anything else.
    destination: usize,
}

impl OwnWrite {
    /// Where the write took the cell that was in `column` of the record at `record_index`.
    pub(crate) fn moved(
        &self,
        (record_index, column): (usize, AnyColumn),
    ) -> Option<(usize, AnyColumn)> {
        let column = match self.change {
            Some(change) => change.operation.moved_column(change.column, column.0)?,
            None => column.0,
        };
        Some((self.moved_record(record_index)?, AnyColumn(column)))
    }

    /// Where the write took the record at `record_index`.
    pub(crate) fn moved_record(&self, record_index: usize) -> Option<usize> {
        let Some(change) = self.change else {
            return Some(record_index);
        };
        change
            .operation
            .moved_record(change.record_index, change.destination, record_index)
    }

    /// The row the write added, at the column it was asked for from.
    pub(crate) fn inserted_cell(&self) -> Option<(usize, AnyColumn)> {
        let change = self.change?;
        let record_index = match change.operation {
            TableOperation::InsertRowAbove => change.record_index,
            TableOperation::InsertRowBelow => change.record_index + 1,
            _ => return None,
        };
        Some((record_index, AnyColumn(change.column)))
    }

    pub(crate) fn is_move(&self) -> bool {
        self.change.is_some_and(|change| {
            change.operation.moves_rows() || change.operation.is_column_move()
        })
    }
}

impl TableOperation {
    /// Where the record at `record_index` is once this was done on the one at `at`, which a
    /// row move takes to `destination`.
    fn moved_record(self, at: usize, destination: usize, record_index: usize) -> Option<usize> {
        match self {
            _ if self.moves_rows() && record_index == at => Some(destination),
            _ if self.moves_rows() && (destination..at).contains(&record_index) => {
                Some(record_index + 1)
            }
            _ if self.moves_rows() && at < record_index && record_index <= destination => {
                Some(record_index - 1)
            }
            TableOperation::InsertRowAbove if at <= record_index => Some(record_index + 1),
            TableOperation::InsertRowBelow if at < record_index => Some(record_index + 1),
            TableOperation::DeleteRow if at < record_index => Some(record_index - 1),
            TableOperation::DeleteRow if at == record_index => None,
            _ => Some(record_index),
        }
    }

    /// Where `column` is once this was done on the one at `at`.
    pub(crate) fn moved_column(self, at: usize, column: usize) -> Option<usize> {
        match self {
            TableOperation::InsertColumnLeft if at <= column => Some(column + 1),
            TableOperation::InsertColumnRight if at < column => Some(column + 1),
            TableOperation::DeleteColumn if at < column => Some(column - 1),
            TableOperation::DeleteColumn if at == column => None,
            TableOperation::MoveColumnLeft if at == column => Some(column.saturating_sub(1)),
            TableOperation::MoveColumnLeft if at == column + 1 => Some(at),
            TableOperation::MoveColumnRight if at == column => Some(column + 1),
            TableOperation::MoveColumnRight if at + 1 == column => Some(at),
            _ => Some(column),
        }
    }

    pub(crate) fn moves_rows(self) -> bool {
        matches!(
            self,
            TableOperation::MoveRowUp | TableOperation::MoveRowDown
        )
    }

    fn is_column_move(self) -> bool {
        matches!(
            self,
            TableOperation::MoveColumnLeft | TableOperation::MoveColumnRight
        )
    }

    /// Whether this changes which column is where.
    fn moves_columns(self) -> bool {
        self.is_column_move()
            || matches!(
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
            TableOperation::InsertRowBelow
            | TableOperation::DeleteRow
            | TableOperation::MoveRowUp
            | TableOperation::MoveRowDown => records.get(record_index),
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
        self.engine.d2d_mapping().display_row_of(DataRow(data_row))
    }

    /// Where a move would take the record or the column, if there is room for it. A row moves
    /// past the one shown next to it, which in a filtered table may be far away in the file.
    pub(crate) fn move_destination(
        &self,
        operation: TableOperation,
        record_index: usize,
        column: usize,
    ) -> Option<usize> {
        match operation {
            // A sorted table does not show the order of the file, which is what a move changes.
            TableOperation::MoveRowUp | TableOperation::MoveRowDown
                if self.engine.applied_sorting.is_none() =>
            {
                let row = self.display_row_of_record(record_index)?;
                let neighbor = if operation == TableOperation::MoveRowUp {
                    row.0.checked_sub(1)?
                } else {
                    row.0 + 1
                };
                self.record_index(Some(DisplayRow(neighbor)))
            }
            TableOperation::MoveColumnLeft => column.checked_sub(1),
            TableOperation::MoveColumnRight => {
                (column + 1 < self.shown_column_count()).then_some(column + 1)
            }
            _ => None,
        }
    }

    /// A move asked for with a key, which acts on the selected cell.
    pub(crate) fn move_selected(
        &mut self,
        operation: TableOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // These keys are the cell editor's, the menu's or the filter's while one has the focus.
        if self.cell_editor.is_some()
            || self.context_menu.is_some()
            || self.is_filter_focused(window, cx)
        {
            cx.propagate();
            return;
        }
        // Showing the last write here would parse the whole file on this thread at every repeat
        // of a held key, so a move asked for before the table has caught up is dropped.
        if self.own_write.is_some() {
            return;
        }
        let Some(cell) = self.selected else {
            return;
        };
        let Some(record_index) = self.record_index(cell.row) else {
            return;
        };
        if operation.moves_rows() {
            // Record 0 is the header.
            if record_index == 0 {
                return;
            }
            if self.engine.applied_sorting.is_some() {
                self.report_unwritten(WriteFailure::RowsSorted, None, cx);
                return;
            }
        }
        if self
            .move_destination(operation, record_index, cell.column.0)
            .is_none()
        {
            return;
        }
        let Some(target) = self.record_target(record_index) else {
            return;
        };
        self.perform(operation, &target, Some(cell.column), window, cx);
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
                    tr!(
                        "The cell was not written: {failure}. You typed: {shown}",
                        failure,
                        shown
                    ),
                )
                .on_click(t("Copy Value"), move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(typed.clone()));
                })
            }
            None => Toast::new(
                NotificationId::unique::<UnwrittenChange>(),
                tr!("The table changed nothing: {failure}.", failure),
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
        if operation.moves_rows() && self.engine.applied_sorting.is_some() {
            self.report_unwritten(WriteFailure::RowsSorted, None, cx);
            return;
        }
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
        let destination =
            self.move_destination(operation, record_index, column.map_or(0, |column| column.0));
        let row_destination = destination
            .filter(|_| operation.moves_rows())
            .unwrap_or(record_index);
        let extension = self.source_extension(cx);
        let is_tsv = is_tsv(extension.as_deref());
        let contents = &self.engine.contents;
        let Some(source) = contents.source.as_ref() else {
            return;
        };
        let records = &contents.records;
        if operation.reaches_unclosed_quote(records, record_index.max(row_destination)) {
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
            (TableOperation::MoveRowUp | TableOperation::MoveRowDown, _) => destination
                .map(|to| move_row_edits(&text, records, record_index, to))
                .unwrap_or_default(),
            (TableOperation::MoveColumnLeft | TableOperation::MoveColumnRight, Some(column)) => {
                destination
                    .map(|to| swap_column_edits(&text, records, column.min(to), delimiter))
                    .unwrap_or_default()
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
        let change = Change {
            operation,
            record_index,
            column,
            destination: row_destination,
        };
        self.apply_edits(edits, Some(change), window, cx);
    }

    /// Applies the edits to the source buffer, which the table shows as it is, as one undo step.
    fn apply_edits(
        &mut self,
        edits: Vec<TextEdit>,
        change: Option<Change>,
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
            .map(|source| OwnWrite { source, change });
        self.parse_own_change(cx);
        cx.emit(ItemEvent::Edit);
        cx.emit(ItemEvent::UpdateTab);
    }
}
