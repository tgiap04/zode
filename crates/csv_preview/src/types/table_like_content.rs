use std::cell::OnceCell;

use text::BufferSnapshot;
use ui::table_row::TableRow;

use crate::{
    delimiter::Delimiter,
    parser::ParsedRecord,
    table_data_engine::filtering_by_text::search_text,
    types::{DataRow, LineNumber, TableCell},
};

/// Generic container struct of table-like data (CSV, TSV, etc)
#[derive(Clone)]
pub struct TableLikeContent {
    /// Number of data columns.
    /// Defines table width used to validate `TableRow` on creation
    pub number_of_cols: usize,
    pub headers: TableRow<TableCell>,
    pub rows: Vec<TableRow<TableCell>>,
    /// Follows the same indices as `rows`
    pub line_numbers: Vec<LineNumber>,
    /// Where everything sits in `source`. The header is record 0 and data row `n` is record `n + 1`.
    pub(crate) records: Vec<ParsedRecord>,
    pub(crate) delimiter: Delimiter,
    /// The buffer as it was parsed; `None` before the first parse.
    pub(crate) source: Option<BufferSnapshot>,
    /// What the filter searches, follows the same indices as `rows`.
    pub(crate) search_texts: OnceCell<Vec<Box<str>>>,
}

impl Default for TableLikeContent {
    fn default() -> Self {
        Self {
            number_of_cols: 0,
            headers: TableRow::<TableCell>::from_vec(vec![], 0),
            rows: vec![],
            line_numbers: vec![],
            records: vec![],
            delimiter: Delimiter::default(),
            source: None,
            search_texts: OnceCell::new(),
        }
    }
}

impl TableLikeContent {
    /// Made once per parse, and only for a table that is filtered.
    pub(crate) fn search_texts(&self) -> &[Box<str>] {
        self.search_texts
            .get_or_init(|| self.rows.iter().map(search_text).collect())
    }

    pub(crate) fn get_row(&self, data_row: DataRow) -> Option<&TableRow<TableCell>> {
        self.rows.get(*data_row)
    }
}
