//! Undo and redo from the table, and where the sort goes when columns move.

use editor::actions::{Redo, Undo};
use gpui::{Context, Window};
use text::BufferSnapshot;
use ui::SharedString;
use workspace::item::ItemEvent;

use crate::{
    CsvPreviewView, table_data_engine::sorting_by_column::AppliedSorting,
    table_writes::TableOperation, types::AnyColumn, waiting::WaitingAction,
};

/// A step through the undo history that the table does not show yet, or several in a row.
pub(crate) struct UnshownStep {
    /// The buffer right after the last of them.
    pub source: BufferSnapshot,
    /// Whether nothing but the table's own changes led there from what the table shows.
    pub is_alone: bool,
    count: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum HistoryStep {
    Undo,
    Redo,
}

/// The sorted column before a step through the history, which does not say which columns moved.
pub(crate) struct SortedColumns {
    column_count: usize,
    column: usize,
    header: Option<SharedString>,
    values: Vec<SharedString>,
    /// The places and values of the columns on either side.
    neighbors: Vec<(usize, Vec<SharedString>)>,
}

impl CsvPreviewView {
    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_history(HistoryStep::Undo, window, cx);
    }

    pub(crate) fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_history(HistoryStep::Redo, window, cx);
    }

    /// The history is the buffer's, so a step through it waits for what was to be written before
    /// it, but not for the table to show that.
    fn step_history(&mut self, step: HistoryStep, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting.is_empty() {
            self.take_history_step(step, window, cx);
        } else {
            self.wait_with(WaitingAction::Step(step), window, cx);
        }
    }

    pub(crate) fn take_history_step(
        &mut self,
        step: HistoryStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catch_up(cx);
        let before = self.buffer_snapshot(cx);
        self.editor_state()
            .editor
            .clone()
            .update(cx, |editor, cx| match step {
                HistoryStep::Undo => editor.undo(&Undo, window, cx),
                HistoryStep::Redo => editor.redo(&Redo, window, cx),
            });
        if let Some((before, source)) = before.zip(self.buffer_snapshot(cx))
            && before.version() != source.version()
        {
            let previous = self.history_step.take();
            let known = match (&previous, &self.own_write) {
                (Some(previous), _) => Some(&previous.source),
                (None, Some(own_write)) => Some(&own_write.source),
                (None, None) => self.engine.contents.source.as_ref(),
            };
            let follows = known.is_some_and(|known| known.version() == before.version());
            self.history_step = Some(UnshownStep {
                is_alone: follows && previous.as_ref().is_none_or(|previous| previous.is_alone),
                count: previous.map_or(0, |previous| previous.count) + 1,
                source,
            });
        }
        if !self.catch_up(cx) {
            self.parse_own_change(cx);
        }
        cx.emit(ItemEvent::Edit);
    }

    /// Taken while the table still shows what was there before the step.
    pub(crate) fn sorted_columns(&self) -> Option<SortedColumns> {
        let column = self.engine.applied_sorting?.col_idx.0;
        let neighbors = [column.checked_sub(1), Some(column + 1)]
            .into_iter()
            .flatten()
            .map(|neighbor| (neighbor, self.column_values(neighbor)))
            .collect();
        Some(SortedColumns {
            column_count: self.engine.contents.number_of_cols,
            column,
            header: self.header_of(column),
            values: self.column_values(column),
            neighbors,
        })
    }

    /// A sort by position cannot follow its column through a step, so it is dropped if the column
    /// moved. Two columns can go by the same name, so the values tell whether they changed places.
    pub(crate) fn drop_sort_of_moved_column(
        &mut self,
        history_step: &UnshownStep,
        before: SortedColumns,
    ) {
        let header = self.header_of(before.column);
        let has_moved = self.engine.contents.number_of_cols != before.column_count
            || header != before.header
            || {
                let values = self.column_values(before.column);
                // After several steps the values may have come from farther away.
                let is_in_doubt = || history_step.count > 1 && self.is_header_repeated(&header);
                values != before.values
                    && (is_in_doubt()
                        || before.neighbors.iter().any(|(neighbor, neighbor_values)| {
                            values == *neighbor_values
                                && self.column_values(*neighbor) == before.values
                        }))
            };
        if has_moved {
            self.engine.applied_sorting = None;
            self.apply_sort();
        }
    }

    /// The values of the rows under `column`, in the order of the file.
    fn column_values(&self, column: usize) -> Vec<SharedString> {
        self.engine
            .contents
            .records
            .iter()
            .skip(1)
            .map(|record| {
                record
                    .fields
                    .get(column)
                    .map(|field| field.value.clone())
                    .unwrap_or_default()
            })
            .collect()
    }

    fn header_of(&self, column: usize) -> Option<SharedString> {
        let header = self.engine.contents.headers.get(AnyColumn(column))?;
        header.display_value().cloned()
    }

    fn is_header_repeated(&self, header: &Option<SharedString>) -> bool {
        let columns = 0..self.engine.contents.number_of_cols;
        let same = columns.filter(|column| self.header_of(*column) == *header);
        same.take(2).count() > 1
    }

    /// Keeps the sort on the column it was applied to when columns move under it.
    pub(crate) fn shift_sorting(&mut self, operation: TableOperation, column: usize) {
        let Some(sorting) = self.engine.applied_sorting else {
            return;
        };
        let sorted = operation.moved_column(column, sorting.col_idx.0);
        self.engine.applied_sorting = sorted.map(|column| AppliedSorting {
            col_idx: AnyColumn(column),
            ..sorting
        });
    }
}
