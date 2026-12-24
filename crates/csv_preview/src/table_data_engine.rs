//! This module defines core operations and config of tabular data view (CSV table)
//! It operates in 2 coordinate systems:
//! - `DataRow` - rows as they are in the source
//! - `DisplayRow` - rows after transformations like sorting/filtering, as rendered on the screen
//!
//! It's designed to contain core logic of operations without relying on `CsvPreviewView`, context or window handles.

use std::{collections::HashSet, sync::Arc};

use ui::table_row::TableRow;

use crate::{
    kept_rows::AddedRowsHistory,
    table_data_engine::{
        filtering_by_text::filter_data_rows,
        sorting_by_column::{AppliedSorting, sort_data_rows},
    },
    types::{DataRow, DisplayRow, TableCell, TableLikeContent},
};

pub mod comparing_values;
pub mod filtering_by_text;
pub mod sorting_by_column;

#[derive(Default)]
pub(crate) struct TableDataEngine {
    pub applied_sorting: Option<AppliedSorting>,
    d2d_mapping: DisplayToDataMapping,
    pub contents: TableLikeContent,
    /// Lower case; only rows with a cell that contains it are shown.
    filter: String,
    /// Shown whatever the filter says: an editor over a row that is not drawn takes no input.
    pub edited_row: Option<DataRow>,
    /// Shown whatever the filter says until its text changes: rows added from the table.
    pub added_rows: HashSet<DataRow>,
    pub added_rows_history: AddedRowsHistory,
}

impl TableDataEngine {
    pub(crate) fn d2d_mapping(&self) -> &DisplayToDataMapping {
        &self.d2d_mapping
    }

    /// Applies sorting and filtering to the data and produces display to data mapping
    pub(crate) fn calculate_d2d_mapping(&mut self) {
        self.d2d_mapping
            .apply_sorting(self.applied_sorting, &self.contents.rows);
        self.apply_filter();
    }

    pub(crate) fn is_filtered(&self) -> bool {
        !self.filter.is_empty()
    }

    pub(crate) fn set_filter(&mut self, text: &str) {
        self.filter = text.to_lowercase();
        self.forget_added_rows();
        self.apply_filter();
    }

    /// From now on they are shown only if the filter lets them through, undone and redone or not.
    pub(crate) fn forget_added_rows(&mut self) {
        self.added_rows.clear();
        self.added_rows_history = AddedRowsHistory::default();
    }

    /// Stops keeping the edited row shown. True when that took it out of view.
    pub(crate) fn release_edited_row(&mut self) -> bool {
        if self.edited_row.take().is_none() || !self.is_filtered() {
            return false;
        }
        let shown_count = self.d2d_mapping.visible_row_count();
        self.apply_filter();
        self.d2d_mapping.visible_row_count() != shown_count
    }

    fn apply_filter(&mut self) {
        let sorted_rows = &self.d2d_mapping.sorted_rows;
        let visible_rows = if self.filter.is_empty() {
            sorted_rows.clone()
        } else {
            filter_data_rows(
                self.contents.search_texts(),
                sorted_rows,
                &self.filter,
                |data_row| self.edited_row == Some(data_row) || self.added_rows.contains(&data_row),
            )
        };
        self.d2d_mapping.visible_rows = Arc::new(visible_rows);
    }
}

/// Relation of Display (rendered) rows to Data (src) rows with applied transformations
/// Transformations applied:
/// - sorting by column
/// - filtering by text
#[derive(Debug, Default)]
pub struct DisplayToDataMapping {
    /// All rows sorted, regardless of applied filtering. Applied every time sorting changes
    pub sorted_rows: Vec<DataRow>,
    /// The rows that are shown, in the order they are shown in.
    pub visible_rows: Arc<Vec<DataRow>>,
}

impl DisplayToDataMapping {
    /// Get the data row for a given display row
    pub fn get_data_row(&self, display_row: DisplayRow) -> Option<DataRow> {
        self.visible_rows.get(*display_row).copied()
    }

    /// Where `data_row` is shown, if it is.
    pub fn display_row_of(&self, data_row: DataRow) -> Option<DisplayRow> {
        self.visible_rows
            .iter()
            .position(|visible| *visible == data_row)
            .map(DisplayRow)
    }

    /// Get the number of filtered rows
    pub fn visible_row_count(&self) -> usize {
        self.visible_rows.len()
    }

    /// Computes sorting
    fn apply_sorting(&mut self, sorting: Option<AppliedSorting>, rows: &[TableRow<TableCell>]) {
        let data_rows: Vec<DataRow> = (0..rows.len()).map(DataRow).collect();

        let sorted_rows = if let Some(sorting) = sorting {
            sort_data_rows(rows, data_rows, sorting)
        } else {
            data_rows
        };

        self.sorted_rows = sorted_rows;
    }
}
