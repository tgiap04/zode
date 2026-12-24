//! The rows a filtered table shows whatever they read: the one under the cell editor, and the
//! ones added from the table, which are empty until they are filled in.

use std::collections::{HashMap, HashSet};

use gpui::Context;
use text::TransactionId;

use crate::{CsvPreviewView, table_writes::OwnWrite, targets::RecordTarget, types::DataRow};

/// An added row as the table showed it before its contents were replaced.
pub(crate) struct AddedRow {
    record_index: usize,
    target: Option<RecordTarget>,
}

/// The added rows as each step of the undo history showed them. Undo and redo take away what a
/// row is otherwise recognized by: its text, the text around it or its number of fields.
#[derive(Default)]
pub(crate) struct AddedRowsHistory {
    shown_step: Option<TransactionId>,
    rows_at: HashMap<Option<TransactionId>, HashSet<DataRow>>,
}

impl AddedRowsHistory {
    /// Notes that the table shows `step`. `added_rows` were followed from what it showed before,
    /// and on the way back to a step are replaced by the ones it had then.
    fn show(&mut self, step: Option<TransactionId>, added_rows: &mut HashSet<DataRow>) {
        if step != self.shown_step
            && let Some(rows) = self.rows_at.get(&step)
        {
            added_rows.clone_from(rows);
        }
        self.shown_step = step;
        self.rows_at.insert(step, added_rows.clone());
    }
}

impl CsvPreviewView {
    /// Taken while the table still shows the rows as they were.
    pub(crate) fn remember_added_rows(&self) -> Vec<AddedRow> {
        self.engine
            .added_rows
            .iter()
            .map(|data_row| {
                let record_index = **data_row + 1;
                AddedRow {
                    record_index,
                    target: self.remember_record(record_index),
                }
            })
            .collect()
    }

    /// Finds them in the new contents, along with the row `own_write` added, if it added one.
    pub(crate) fn follow_added_rows(
        &mut self,
        added_rows: Vec<AddedRow>,
        own_write: Option<&OwnWrite>,
        cx: &Context<Self>,
    ) {
        let inserted = own_write
            .filter(|_| self.engine.is_filtered())
            .and_then(OwnWrite::inserted_cell)
            .map(|(record_index, _)| record_index);
        let found: HashSet<DataRow> = added_rows
            .into_iter()
            .filter_map(|added_row| match own_write {
                Some(own_write) => own_write.moved_record(added_row.record_index),
                None => self.recognize_record(&added_row.target?),
            })
            .chain(inserted)
            // Record 0 is the header.
            .filter_map(|record_index| record_index.checked_sub(1).map(DataRow))
            .collect();
        self.engine.added_rows = found;
        self.show_history_step(cx);
    }

    fn show_history_step(&mut self, cx: &Context<Self>) {
        let buffer = self.editor_state().editor.read(cx).buffer().read(cx);
        let Some(buffer) = buffer.as_singleton() else {
            return;
        };
        let buffer = buffer.read(cx);
        // Contents that the buffer has already left behind stand for no step of its history.
        let source = self.engine.contents.source.as_ref();
        if source.is_none_or(|source| *source.version() != buffer.version()) {
            return;
        }
        let step = buffer.peek_undo_stack().map(|entry| entry.transaction_id());
        self.engine
            .added_rows_history
            .show(step, &mut self.engine.added_rows);
    }

    /// The row the cell editor was over is from now on shown only if the filter lets it through.
    pub(crate) fn release_edited_row(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_place();
        if self.engine.release_edited_row() {
            self.reset_list_state();
            self.selected =
                selected.and_then(|(record_index, column)| self.cell_at(record_index, column));
            cx.notify();
        }
    }
}
