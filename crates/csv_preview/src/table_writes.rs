//! Every change the table makes to the source editor's buffer, and what is said when one is
//! not made.

use std::fmt;

use gpui::{App, ClipboardItem, Context, ElementId, EntityId, Window};
use i18n::{t, tr};
use text::BufferSnapshot;
use util::ResultExt as _;
use workspace::{Toast, item::ItemEvent, notifications::NotificationId};

use crate::{
    CsvPreviewView, can_add_column,
    delimiter::{Delimiter, is_tsv},
    editing::{
        Side, TextEdit, delete_column_edits, delete_row_edit, first_that_keeps_delimiter,
        insert_column_edits, insert_row_edit, is_split_alike, write_cell_edit,
        write_quoted_cell_edit,
    },
    moving::{move_row_edits, swap_column_edits},
    parser::ParsedRecord,
    targets::{CellTarget, RecordTarget},
    types::{AnyColumn, DataRow, DisplayRow},
    waiting::WaitingAction,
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
    KeepsChanging,
    Reloaded,
    TableClosed,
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
            WriteFailure::KeepsChanging => t("the file keeps changing"),
            WriteFailure::Reloaded => t("the file was reloaded first"),
            WriteFailure::TableClosed => t("the table was closed first"),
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
    effect: WriteEffect,
}

/// What a write does to the table, told by where things were before it.
pub(crate) enum WriteEffect {
    /// One cell, which moves nothing.
    Cell {
        record_index: usize,
        column: AnyColumn,
        value: String,
    },
    Operation(Change),
}

/// Something to be written, with where.
#[derive(Clone)]
pub(crate) enum TableChange {
    Cell {
        target: CellTarget,
        value: String,
        /// Whether the user typed the value, and so gets it back if it cannot be written.
        is_typed: bool,
    },
    Operation {
        operation: TableOperation,
        target: RecordTarget,
        column: Option<AnyColumn>,
    },
}

impl TableChange {
    pub(crate) fn into_typed_value(self) -> Option<String> {
        match self {
            TableChange::Cell {
                value,
                is_typed: true,
                ..
            } => Some(value),
            _ => None,
        }
    }

    pub(crate) fn target_mut(&mut self) -> (&mut RecordTarget, Option<&mut AnyColumn>) {
        match self {
            TableChange::Cell { target, .. } => (&mut target.record, Some(&mut target.column)),
            TableChange::Operation { target, column, .. } => (target, column.as_mut()),
        }
    }

    /// Whether it is about its column. An operation on a row only remembers the one it was asked
    /// for from.
    pub(crate) fn needs_column(&self) -> bool {
        match self {
            TableChange::Cell { .. } => true,
            TableChange::Operation { operation, .. } => operation.moves_columns(),
        }
    }

    fn is_move(&self) -> bool {
        match self {
            TableChange::Cell { .. } => false,
            TableChange::Operation { operation, .. } => operation.is_move(),
        }
    }
}

/// Edits that make a change to the table's text, the best first: the first that leaves the file
/// split the way it is gets made.
struct PlannedChange {
    candidates: Vec<Vec<TextEdit>>,
    effect: WriteEffect,
}

/// A planned change to a large file, which has to be parsed to tell whether it stays split the
/// way it is.
pub(crate) struct DelimiterCheck {
    pub source: BufferSnapshot,
    pub candidates: Vec<Vec<TextEdit>>,
    pub delimiter: Delimiter,
    pub extension: Option<String>,
    pub effect: WriteEffect,
}

pub(crate) enum Attempt {
    Made,
    /// The file already reads that way.
    Needless,
    NeedsCheck(DelimiterCheck),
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
    fn change(&self) -> Option<Change> {
        match self.effect {
            WriteEffect::Cell { .. } => None,
            WriteEffect::Operation(change) => Some(change),
        }
    }

    /// The value written into `column` of the record at `record_index`, if that is what it was.
    fn value_of(&self, record_index: usize, column: AnyColumn) -> Option<&str> {
        match &self.effect {
            WriteEffect::Cell {
                record_index: written_record,
                column: written_column,
                value,
            } if *written_record == record_index && *written_column == column => Some(value),
            _ => None,
        }
    }

    /// Where the write took `column`.
    pub(crate) fn moved_column(&self, column: AnyColumn) -> Option<AnyColumn> {
        let Some(change) = self.change() else {
            return Some(column);
        };
        change
            .operation
            .moved_column(change.column, column.0)
            .map(AnyColumn)
    }

    /// Where the write took the cell that was in `column` of the record at `record_index`.
    pub(crate) fn moved(
        &self,
        (record_index, column): (usize, AnyColumn),
    ) -> Option<(usize, AnyColumn)> {
        let column = self.moved_column(column)?;
        Some((self.moved_record(record_index)?, column))
    }

    /// Where the write took the record at `record_index`.
    pub(crate) fn moved_record(&self, record_index: usize) -> Option<usize> {
        let Some(change) = self.change() else {
            return Some(record_index);
        };
        change
            .operation
            .moved_record(change.record_index, change.destination, record_index)
    }

    /// The row the write added, at the column it was asked for from.
    pub(crate) fn inserted_cell(&self) -> Option<(usize, AnyColumn)> {
        let change = self.change()?;
        let record_index = match change.operation {
            TableOperation::InsertRowAbove => change.record_index,
            TableOperation::InsertRowBelow => change.record_index + 1,
            _ => return None,
        };
        Some((record_index, AnyColumn(change.column)))
    }

    pub(crate) fn is_move(&self) -> bool {
        self.change()
            .is_some_and(|change| change.operation.is_move())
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

    fn is_move(self) -> bool {
        self.moves_rows() || self.is_column_move()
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

    pub(crate) fn buffer_snapshot(&self, cx: &Context<Self>) -> Option<BufferSnapshot> {
        let buffer = self.editor_state().editor.read(cx).buffer().read(cx);
        Some(buffer.as_singleton()?.read(cx).text_snapshot())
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
        // of a held key, so a move asked for before the table has caught up is dropped. A large
        // file takes long enough to show that only the repeats are.
        let is_repeated = if self.is_parsed_here(cx) {
            self.own_write.is_some()
        } else {
            self.own_write.as_ref().is_some_and(OwnWrite::is_move)
                || self
                    .waiting
                    .latest_changes()
                    .flatten()
                    .any(TableChange::is_move)
        };
        if is_repeated {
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

    pub(crate) fn require_writable(&self, cx: &Context<Self>) -> Result<(), WriteFailure> {
        self.is_writable(cx)
            .then_some(())
            .ok_or(WriteFailure::ReadOnly)
    }

    /// Makes the change to the buffer as it is now, or has it wait until the table shows that.
    /// One that waits and is then refused is reported by itself.
    pub(crate) fn write(
        &mut self,
        change: TableChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), WriteFailure> {
        self.require_writable(cx)?;
        let is_made = self.catch_up(cx)
            && match self.attempt(&change, window, cx)? {
                Attempt::Made | Attempt::Needless => true,
                Attempt::NeedsCheck(_) => false,
            };
        if !is_made {
            self.wait_with(WaitingAction::Change(change), window, cx);
        }
        Ok(())
    }

    /// Makes the change, for a table that shows the buffer as it is.
    pub(crate) fn attempt(
        &mut self,
        change: &TableChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Attempt, WriteFailure> {
        self.require_writable(cx)?;
        let extension = self.source_extension(cx);
        let planned = match change {
            TableChange::Cell { target, value, .. } => self.plan_cell(target, value)?,
            TableChange::Operation {
                operation,
                target,
                column,
            } => Some(self.plan_operation(*operation, target, *column, extension.as_deref())?),
        };
        let Some(PlannedChange {
            mut candidates,
            effect,
        }) = planned
        else {
            return Ok(Attempt::Needless);
        };

        let contents = &self.engine.contents;
        let delimiter = contents.delimiter;
        let source = contents.source.as_ref().ok_or(WriteFailure::RowGone)?;
        let text = source.text();
        let edits = if self.is_parsed_here(cx) {
            first_that_keeps_delimiter(&text, candidates, delimiter, extension.as_deref())
                .ok_or(WriteFailure::DelimiterWouldChange)?
        } else if candidates
            .first()
            .is_some_and(|edits| is_split_alike(&text, edits, delimiter, extension.as_deref()))
        {
            candidates.swap_remove(0)
        } else {
            return Ok(Attempt::NeedsCheck(DelimiterCheck {
                source: source.clone(),
                candidates,
                delimiter,
                extension,
                effect,
            }));
        };
        self.make_change(edits, effect, window, cx);
        Ok(Attempt::Made)
    }

    pub(crate) fn make_change(
        &mut self,
        edits: Vec<TextEdit>,
        effect: WriteEffect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let WriteEffect::Operation(change) = effect {
            self.shift_sorting(change.operation, change.column);
        }
        self.apply_edits(edits, effect, window, cx);
    }

    /// `None` when there is nothing to write.
    fn plan_cell(
        &self,
        target: &CellTarget,
        value: &str,
    ) -> Result<Option<PlannedChange>, WriteFailure> {
        let record_index = match self.find_cell(target) {
            Ok(record_index) => record_index,
            // Nothing is lost when somebody else has already written the same.
            Err(_) if self.already_written(target, value) => return Ok(None),
            Err(failure) => return Err(failure),
        };
        let contents = &self.engine.contents;
        let column = target.column.0;
        let record = contents
            .records
            .get(record_index)
            .ok_or(WriteFailure::RowGone)?;
        let field = record.fields.get(column);
        // What was asked for on what the table showed can be there by the time it is written.
        if field.map_or("", |field| field.value.as_ref()) == value {
            return Ok(None);
        }
        if record.unterminated {
            return Err(WriteFailure::UnterminatedQuote);
        }
        let (records, delimiter) = (&contents.records, contents.delimiter);
        let edit = write_cell_edit(records, record_index, column, value, delimiter)
            .ok_or(WriteFailure::UnterminatedQuote)?;
        let quoted = write_quoted_cell_edit(records, record_index, column, value, delimiter);
        Ok(Some(PlannedChange {
            candidates: [Some(edit), quoted]
                .into_iter()
                .flatten()
                .map(|edit| vec![edit])
                .collect(),
            effect: WriteEffect::Cell {
                record_index,
                column: target.column,
                value: value.to_string(),
            },
        }))
    }

    /// Whether the table still has something of its own to show or to do.
    pub(crate) fn has_unshown_changes(&self) -> bool {
        self.own_write.is_some()
            || self.history_step.is_some()
            || self.is_split_outdated
            || !self.waiting.is_empty()
    }

    /// The value the table was told to write into a cell and does not show there yet. `None` too
    /// when an undo or a redo leaves it in doubt.
    pub(crate) fn unshown_value(&self, record_index: usize, column: AnyColumn) -> Option<String> {
        for change in self.waiting.latest_changes() {
            if let TableChange::Cell { target, value, .. } = change?
                && target.column == column
                && self.find_cell(target) == Ok(record_index)
            {
                return Some(value.clone());
            }
        }
        if self.history_step.is_some() {
            return None;
        }
        let value = self.own_write.as_ref()?.value_of(record_index, column)?;
        Some(value.to_string())
    }

    pub(crate) fn clear_selected_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What the user has just typed counts as seen, even where the table is still to show it.
        self.show_own_write(cx);
        let Some(cell) = self.selected else {
            return;
        };
        // A cell that still shows as empty can have a value on its way.
        let is_shown = self.is_parsed_here(cx) || !self.is_behind(cx);
        if is_shown && self.waiting.is_empty() && self.cell_value(cell).is_empty() {
            return;
        }
        let Some(target) = self.cell_target(cell) else {
            return;
        };
        let change = TableChange::Cell {
            target,
            value: String::new(),
            is_typed: false,
        };
        if let Err(failure) = self.write(change, window, cx) {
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
        self.show_unwritten(failure, typed, cx.entity_id(), cx);
    }

    pub(crate) fn show_unwritten(
        &mut self,
        failure: WriteFailure,
        typed: Option<String>,
        view: EntityId,
        cx: &mut App,
    ) {
        log::warn!("The table did not write a change: {failure}");
        let toast = match typed {
            Some(typed) => {
                // Each value gets a notice of its own: replacing one would lose what it holds.
                self.unwritten_values += 1;
                let id = NotificationId::composite::<UnwrittenChange>(ElementId::Name(
                    format!("{view}-{}", self.unwritten_values).into(),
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
        let change = TableChange::Operation {
            operation,
            target: target.clone(),
            column,
        };
        if let Err(failure) = self.write(change, window, cx) {
            self.report_unwritten(failure, None, cx);
        }
    }

    fn plan_operation(
        &self,
        operation: TableOperation,
        target: &RecordTarget,
        column: Option<AnyColumn>,
        extension: Option<&str>,
    ) -> Result<PlannedChange, WriteFailure> {
        if operation.moves_rows() && self.engine.applied_sorting.is_some() {
            return Err(WriteFailure::RowsSorted);
        }
        let record_index = self.find_record(target)?;
        if operation.moves_columns() {
            self.require_same_columns(target)?;
        }
        let destination =
            self.move_destination(operation, record_index, column.map_or(0, |column| column.0));
        let row_destination = destination
            .filter(|_| operation.moves_rows())
            .unwrap_or(record_index);
        let is_tsv = is_tsv(extension);
        let contents = &self.engine.contents;
        let source = contents.source.as_ref().ok_or(WriteFailure::RowGone)?;
        let records = &contents.records;
        if operation.reaches_unclosed_quote(records, record_index.max(row_destination)) {
            return Err(WriteFailure::UnterminatedQuote);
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
            return Err(if operation.moves_columns() {
                WriteFailure::ColumnsChanged
            } else {
                WriteFailure::RowChanged
            });
        }
        Ok(PlannedChange {
            candidates: vec![edits],
            effect: WriteEffect::Operation(Change {
                operation,
                record_index,
                column: column.unwrap_or(0),
                destination: row_destination,
            }),
        })
    }

    /// Applies the edits to the source buffer, which the table shows as it is, as one undo step.
    fn apply_edits(
        &mut self,
        edits: Vec<TextEdit>,
        effect: WriteEffect,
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
        self.own_write = self
            .buffer_snapshot(cx)
            // A write that left the buffer alone moved nothing either.
            .filter(|source| {
                let shown = self.engine.contents.source.as_ref();
                shown.is_none_or(|shown| shown.version() != source.version())
            })
            .map(|source| OwnWrite { source, effect });
        self.parse_own_change(cx);
        cx.emit(ItemEvent::Edit);
        cx.emit(ItemEvent::UpdateTab);
    }
}
