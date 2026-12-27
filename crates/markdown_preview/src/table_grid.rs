//! The open block when it is a table: every change is written into the buffer as it is made, so
//! that the buffer stays the only document.

use std::ops::Range;
use std::rc::Rc;

use gpui::{Context, Subscription};
use i18n::t;
use language::{BufferSnapshot, TransactionId};

use crate::markdown_preview_view::MarkdownPreviewView;
use crate::table_anchor::CellAnchor;
use crate::table_model::{CellPosition, Table};
use crate::table_shown::ShownTable;

pub(crate) struct TableGrid {
    /// The table as the buffer holds it.
    pub(crate) table: Table,
    pub(crate) cell: CellPosition,
    /// The same cell in the buffer, for changes made elsewhere.
    pub(crate) anchor: Option<CellAnchor>,
    pub(crate) shown: Rc<ShownTable>,
    /// The table as it was when this cell was entered, which each change in it is written over.
    pub(crate) base: Table,
    /// The undo step of the changes made in this cell, and the text right after the last one.
    pub(crate) step: Option<(TransactionId, BufferSnapshot)>,
    pub(crate) _subscription: Subscription,
}

/// The one stretch of `old` to replace for it to read as `new`, and what goes there.
fn changed_span<'a>(old: &str, new: &'a str) -> Option<(Range<usize>, &'a str)> {
    if old == new {
        return None;
    }
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, old), new)| old != new)
        .map_or(old.len().min(new.len()), |((index, _), _)| index);
    let suffix = old
        .get(prefix..)?
        .chars()
        .rev()
        .zip(new.get(prefix..)?.chars().rev())
        .take_while(|(old, new)| old == new)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    Some((
        prefix..old.len() - suffix,
        new.get(prefix..new.len() - suffix)?,
    ))
}

impl MarkdownPreviewView {
    /// What the buffer holds where the open block is.
    pub(crate) fn block_source(&self, cx: &mut Context<Self>) -> Option<String> {
        let (_, buffer) = self.editable_source(cx)?;
        let range = self.block_edit.as_ref()?.source_range(cx);
        Some(buffer.read(cx).text_for_range(range).collect())
    }

    /// Writes the text of the cell's editor into the table.
    pub(crate) fn write_cell(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.block_source(cx) else {
            return;
        };
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        let text = edit.editor.read(cx).text(cx);
        let start = edit.source_range(cx).start;
        let snapshot = edit.buffer_snapshot(cx);
        let Some(grid) = &mut edit.grid else {
            return;
        };
        // Changed from elsewhere since the cell was entered: that change is written over, not
        // taken back, and only into the cell this one has become.
        if source != grid.table.text() {
            let found = Table::parse(&source).and_then(|table| {
                let cell = grid.anchor.as_ref()?.find(&table, start, &snapshot)?;
                Some((table, cell))
            });
            let Some((table, cell)) = found else {
                self.refuse(
                    t("The table changed elsewhere, so what was typed was not written."),
                    cx,
                );
                return;
            };
            grid.base = table;
            grid.cell = cell;
            grid.step = None;
        }
        match grid.base.with_cell(grid.cell, &text) {
            Some(table) => self.write_table(table, cx),
            None => {
                // Without the text: the log is no place for what a document holds.
                log::error!("a cell could not be written into its table");
                self.refuse(
                    t("The table cannot hold this text, so it was not written to the file."),
                    cx,
                );
            }
        }
    }

    /// Puts `table` where the block is, as part of the current undo step if there is one.
    pub(crate) fn write_table(&mut self, table: Table, cx: &mut Context<Self>) {
        let Some((_, buffer)) = self.editable_source(cx) else {
            return;
        };
        let Some(source) = self.block_source(cx) else {
            return;
        };
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        let start = edit.source_range(cx).start;
        let Some(grid) = &mut edit.grid else {
            return;
        };
        let written = table.text();
        grid.shown = Rc::new(grid.shown.updated(&grid.table, &table));
        grid.table = table;
        cx.notify();
        let Some((replaced, inserted)) = changed_span(&source, &written) else {
            return;
        };
        let step = grid
            .step
            .take()
            .filter(|(_, after)| buffer.read(cx).version() == *after.version())
            .map(|(transaction, _)| transaction);
        let step = buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            buffer.start_transaction();
            let replaced = start + replaced.start..start + replaced.end;
            buffer.edit([(replaced, inserted)], None, cx);
            let made = buffer.end_transaction(cx);
            if let Some(step) = step {
                buffer.group_until_transaction(step);
            }
            buffer.finalize_last_transaction();
            step.or(made)
        });
        grid.step = step.map(|step| (step, buffer.read(cx).snapshot()));
        self.anchor_cell(cx);
    }
}
