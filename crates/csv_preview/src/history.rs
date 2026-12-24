//! Undo and redo from the table, and where the sort goes when columns move.

use editor::{
    Editor,
    actions::{Redo, Undo},
};
use gpui::{Context, Window};
use ui::SharedString;
use workspace::item::ItemEvent;

use crate::{
    CsvPreviewView, table_data_engine::sorting_by_column::AppliedSorting,
    table_writes::TableOperation, types::AnyColumn,
};

/// A column's place and values, and the places and values of its neighbors.
type ColumnsAround = (usize, Vec<SharedString>, Vec<(usize, Vec<SharedString>)>);

impl CsvPreviewView {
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
        let sorted_header = self.sorted_header();
        let beside_sort = self
            .engine
            .applied_sorting
            .map(|sorting| self.sorted_and_neighbor_values(sorting.col_idx.0));
        let editor = self.editor_state().editor.clone();
        editor.update(cx, |editor, cx| step(editor, window, cx));
        self.sync_contents(cx);
        // Undo and redo do not say which columns moved, so a sort by position cannot follow.
        // Two columns can go by the same name, so the values tell whether they changed places.
        let exchanged = beside_sort.is_some_and(|(column, values, neighbors)| {
            let values_now = self.column_values(column);
            values_now != values
                && neighbors.into_iter().any(|(neighbor, neighbor_values)| {
                    values_now == neighbor_values && self.column_values(neighbor) == values
                })
        });
        if self.engine.contents.number_of_cols != columns
            || self.sorted_header() != sorted_header
            || exchanged
        {
            self.engine.applied_sorting = None;
            self.apply_sort();
        }
        cx.emit(ItemEvent::Edit);
    }

    /// `column` and its values, with those of the columns on either side of it.
    fn sorted_and_neighbor_values(&self, column: usize) -> ColumnsAround {
        let neighbors = [column.checked_sub(1), Some(column + 1)]
            .into_iter()
            .flatten()
            .map(|neighbor| (neighbor, self.column_values(neighbor)))
            .collect();
        (column, self.column_values(column), neighbors)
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

    fn sorted_header(&self) -> Option<SharedString> {
        let sorting = self.engine.applied_sorting?;
        let header = self.engine.contents.headers.get(sorting.col_idx)?;
        header.display_value().cloned()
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
