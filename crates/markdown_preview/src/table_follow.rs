//! Keeps the grid to its source through changes it did not make, undo included.

use std::rc::Rc;

use editor::MultiBufferOffset;
use gpui::{Context, Window};

use crate::markdown_preview_view::MarkdownPreviewView;
use crate::table_cell_editor::CellSelection;
use crate::table_model::{CellPosition, Table};
use i18n::t;

impl MarkdownPreviewView {
    /// Brings the grid up to date with a change to its source that it did not make. The cell being
    /// edited is followed to where it went, and closed when it cannot be: the next key must never
    /// land in another one. After an undo or a redo of the user's own, it stays where it was.
    pub(crate) fn follow_table_source(
        &mut self,
        own_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((editor, buffer)) = self.editable_source(cx) else {
            return;
        };
        let Some(source) = self.block_source(cx) else {
            return;
        };
        let Some(edit) = &self.block_edit else {
            return;
        };
        let Some(grid) = &edit.grid else {
            return;
        };
        if source.is_empty() {
            return;
        }
        if source == grid.table.text() {
            // Also after a rewrite that left the table as it was with its pipes new.
            self.anchor_cell(cx);
            return;
        }
        let range = edit.source_range(cx);
        let table = Table::parse(&source);
        let too_large = table.as_ref().is_some_and(|table| !table.fits_the_grid());
        let found = table.as_ref().filter(|_| !too_large).and_then(|table| {
            let anchor = grid.anchor.as_ref()?;
            anchor.find(table, range.start, &edit.buffer_snapshot(cx))
        });
        let cell = found.or(own_history.then_some(grid.cell));
        match (table, cell) {
            (Some(table), Some(cell)) => self.adopt_table(table, cell, window, cx),
            // No grid could write this back, so it opens as the text it is now.
            (None, _) if own_history => self.open_block(&editor, buffer, range, 0..0, window, cx),
            _ => {
                if too_large {
                    self.refuse(
                        t(
                            "This table is now too large to edit as a grid (over 2,000 cells or \
                         64 KB), so it was closed. What you typed is in the file.",
                        ),
                        cx,
                    );
                }
                self.close_block(window, cx)
            }
        }
    }

    fn adopt_table(
        &mut self,
        table: Table,
        cell: CellPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        let Some(grid) = &mut edit.grid else {
            return;
        };
        grid.shown = Rc::new(grid.shown.updated(&grid.table, &table));
        grid.table = table;
        let caret = edit.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor
                .selections
                .newest::<MultiBufferOffset>(&snapshot)
                .head()
                .0
        });
        self.focus_cell(cell, CellSelection::At(caret), window, cx);
    }
}
