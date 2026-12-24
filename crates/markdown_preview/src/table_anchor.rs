//! Which cell of the open table is which through changes to its text made elsewhere. A row and a
//! column number would name another cell as soon as a row or a column came or went before it.

use gpui::App;
use language::{Anchor, BufferSnapshot};

use crate::markdown_preview_view::MarkdownPreviewView;
use crate::table_model::{CellPosition, Table};

/// A cell of the open table, held by what stands on either side of it in the buffer: the pipes,
/// or the line breaks where the row has none. Typing in the cell leaves those where they are.
#[derive(Clone)]
pub(crate) struct CellAnchor {
    opening: Option<Anchor>,
    closing: Option<Anchor>,
    content: String,
    /// How many cells past the one anchored this one is, in a row too short to have it.
    past: usize,
}

/// Where in the buffer the delimiter before a cell is, for a table whose text starts at `start`.
fn delimiter_before(opening: Option<usize>, start: usize) -> Option<usize> {
    opening.map_or_else(|| start.checked_sub(1), |offset| Some(start + offset))
}

impl CellAnchor {
    /// For `cell` of `table`, whose text starts at `start` of the buffer.
    pub(crate) fn new(
        table: &Table,
        cell: CellPosition,
        start: usize,
        buffer: &BufferSnapshot,
    ) -> Option<Self> {
        let written = table
            .written_cells()
            .filter(|written| {
                written.position.row == cell.row && written.position.column <= cell.column
            })
            .last()?;
        // Nothing stands before the start of the buffer, or after its end.
        let anchor = |offset: Option<usize>| {
            offset
                .filter(|offset| *offset < buffer.len())
                .map(|offset| buffer.anchor_after(offset))
        };
        Some(Self {
            opening: anchor(delimiter_before(written.opening, start)),
            closing: anchor(Some(start + written.closing)),
            content: written.content.to_string(),
            past: cell.column - written.position.column,
        })
    }

    /// Where the cell is in `table` now, or `None` when that cannot be told: its row or column is
    /// gone, or what stood beside it now stands beside something else.
    pub(crate) fn find(
        &self,
        table: &Table,
        start: usize,
        buffer: &BufferSnapshot,
    ) -> Option<CellPosition> {
        let offset = |anchor: &Option<Anchor>| match anchor {
            Some(anchor) if !anchor.is_valid(buffer) => None,
            Some(anchor) => Some(Some(buffer.offset_for_anchor(anchor))),
            None => Some(None),
        };
        let (opening, closing) = (offset(&self.opening)?, offset(&self.closing)?);
        let (mut after_opening, mut before_closing) = (None, None);
        for written in table.written_cells() {
            let its_opening = delimiter_before(written.opening, start);
            let its_closing = Some(start + written.closing).filter(|end| *end < buffer.len());
            if its_opening == opening {
                after_opening = Some(written);
            }
            if its_closing == closing {
                before_closing = Some(written);
            }
        }
        let found = match (after_opening, before_closing) {
            (Some(one), Some(other)) if one.position == other.position => one,
            // A cell was written in beside it: only its text tells the two apart.
            (one, other) => {
                let mut same = [one, other]
                    .into_iter()
                    .flatten()
                    .filter(|written| written.content == self.content);
                let found = same.next()?;
                if same.next().is_some() {
                    return None;
                }
                found
            }
        };
        let column = found.position.column + self.past;
        (column < table.columns()).then_some(CellPosition {
            column,
            ..found.position
        })
    }
}

impl MarkdownPreviewView {
    /// Where `cell` of the open table stands, to find it again after the text has changed.
    pub(crate) fn anchor_of(&self, cell: CellPosition, cx: &App) -> Option<CellAnchor> {
        let edit = self.block_edit.as_ref()?;
        let grid = edit.grid.as_ref()?;
        let start = edit.source_range(cx).start;
        CellAnchor::new(&grid.table, cell, start, &edit.buffer_snapshot(cx))
    }

    /// Where the cell `anchor` was taken of is in the open table now.
    pub(crate) fn find_cell(&self, anchor: &CellAnchor, cx: &App) -> Option<CellPosition> {
        let edit = self.block_edit.as_ref()?;
        let grid = edit.grid.as_ref()?;
        let start = edit.source_range(cx).start;
        anchor.find(&grid.table, start, &edit.buffer_snapshot(cx))
    }

    /// Takes hold of the cell being edited again, after it or its table has been written.
    pub(crate) fn anchor_cell(&mut self, cx: &App) {
        let Some(grid) = self.block_edit.as_ref().and_then(|edit| edit.grid.as_ref()) else {
            return;
        };
        let anchor = self.anchor_of(grid.cell, cx);
        if let Some(grid) = self.block_edit.as_mut().and_then(|edit| edit.grid.as_mut()) {
            grid.anchor = anchor;
        }
    }
}
