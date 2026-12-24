//! Every cell a table's source has, and where each one stands in its text.

use crate::table_model::{CellPosition, Table};

/// A cell as the source has it, in offsets of [`Table::text`].
#[derive(Clone, Copy)]
pub(crate) struct WrittenCell<'a> {
    pub(crate) position: CellPosition,
    pub(crate) content: &'a str,
    /// The pipe or line break before it, `None` at the very start of the table.
    pub(crate) opening: Option<usize>,
    /// The pipe or line break after it, which is the end of the text in the last row.
    pub(crate) closing: usize,
}

impl Table {
    /// Every cell the source has, those past the header's columns included.
    pub(crate) fn written_cells(&self) -> impl Iterator<Item = WrittenCell<'_>> {
        let mut next_line = 0;
        self.lines
            .iter()
            .enumerate()
            .flat_map(move |(index, line)| {
                let start = next_line;
                let end = start + line.len();
                next_line = end + self.line_ending.len();
                // The delimiter line holds no cell.
                let cells = (index != 1).then(|| line.content_ranges().enumerate());
                cells
                    .into_iter()
                    .flatten()
                    .map(move |(column, (segment, _))| WrittenCell {
                        position: CellPosition {
                            row: index.saturating_sub(1),
                            column,
                        },
                        content: line.content(column),
                        opening: (start + segment.start).checked_sub(1),
                        closing: if column + 1 == line.cells.len() && !line.trailing_pipe {
                            end
                        } else {
                            start + segment.end
                        },
                    })
            })
    }
}
