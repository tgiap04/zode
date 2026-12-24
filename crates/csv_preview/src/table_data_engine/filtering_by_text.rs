use ui::table_row::TableRow;

use crate::types::{DataRow, TableCell};

/// Between the cells in the text of a row. It cannot be typed into the filter, so nothing is
/// found across two cells.
const CELL_SEPARATOR: &str = "\0";

/// What the filter searches for a row: its cells, in lower case.
pub(crate) fn search_text(row: &TableRow<TableCell>) -> Box<str> {
    row.as_slice()
        .iter()
        .filter_map(|cell| cell.display_value())
        .map(|value| value.as_str())
        .collect::<Vec<_>>()
        .join(CELL_SEPARATOR)
        .to_lowercase()
        .into()
}

/// The rows of `sorted_rows` with a cell that contains `query`, which is in lower case, and
/// those `is_kept` says are shown whatever they read.
pub(crate) fn filter_data_rows(
    search_texts: &[Box<str>],
    sorted_rows: &[DataRow],
    query: &str,
    is_kept: impl Fn(DataRow) -> bool,
) -> Vec<DataRow> {
    let matches = |data_row: DataRow| {
        search_texts
            .get(*data_row)
            .is_some_and(|text| text.contains(query))
    };
    sorted_rows
        .iter()
        .copied()
        .filter(|data_row| is_kept(*data_row) || matches(*data_row))
        .collect()
}
