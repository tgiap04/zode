//! The right-click menu of a cell, and what its entries do to the table.

use editor::actions::{Copy, Cut, Paste};
use gpui::{App, Context, Entity, FocusHandle, Focusable as _, WeakEntity, Window};
use i18n::t;
use ui::{ContextMenu, ContextMenuEntry};
use util::ResultExt as _;

use crate::block_editing::edit_as_one_step;
use crate::markdown_preview_view::MarkdownPreviewView;
use crate::table_anchor::CellAnchor;
use crate::table_cell_editor::CellSelection;
use crate::table_model::CellPosition;

#[derive(Clone, Copy)]
pub(crate) enum TableChange {
    RowAbove,
    RowBelow,
    DeleteRow,
    ColumnLeft,
    ColumnRight,
    DeleteColumn,
    DeleteTable,
}

/// `editor_focus` is set for the menu of the cell being edited, which also cuts and pastes.
pub(crate) fn table_menu(
    view: WeakEntity<MarkdownPreviewView>,
    cell: CellPosition,
    columns: usize,
    editor_focus: Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    use TableChange::*;
    // Taken as the menu opens: the table may have changed by the time an entry is chosen.
    let anchor = view
        .read_with(cx, |this, cx| this.anchor_of(cell, cx))
        .log_err()
        .flatten();
    let entry = |label: &'static str, change: TableChange, allowed: bool| {
        let view = view.clone();
        let anchor = anchor.clone();
        ContextMenuEntry::new(label)
            .disabled(!allowed)
            .handler(move |window, cx| {
                view.update(cx, |this, cx| {
                    this.change_table_from_menu(change, anchor.as_ref(), window, cx)
                })
                .log_err();
            })
    };
    // The header stays where it is, and a table keeps a column.
    let body = cell.row > 0;
    ContextMenu::build(window, cx, |menu, _, _| {
        let menu = match editor_focus {
            Some(focus) => menu
                .context(focus)
                .action(t("Cut"), Box::new(Cut))
                .action(t("Copy"), Box::new(Copy))
                .action(t("Paste"), Box::new(Paste))
                .separator(),
            None => menu,
        };
        menu.item(entry(t("Insert Row Above"), RowAbove, body))
            .item(entry(t("Insert Row Below"), RowBelow, true))
            .item(entry(t("Delete Row"), DeleteRow, body))
            .separator()
            .item(entry(t("Insert Column Left"), ColumnLeft, true))
            .item(entry(t("Insert Column Right"), ColumnRight, true))
            .item(entry(t("Delete Column"), DeleteColumn, columns > 1))
            .separator()
            .item(entry(t("Delete Table"), DeleteTable, true))
    })
}

impl MarkdownPreviewView {
    /// What an entry of a menu does: the change around the cell the menu was opened on.
    fn change_table_from_menu(
        &mut self,
        change: TableChange,
        anchor: Option<&CellAnchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match anchor.and_then(|anchor| self.find_cell(anchor, cx)) {
            Some(cell) => self.change_table(change, cell, window, cx),
            None => self.refuse(
                t("The row this menu was opened on is gone or has moved, so nothing was changed."),
                cx,
            ),
        }
    }

    /// Makes `change` around `cell`, as one step to undo, and stays with that cell.
    pub(crate) fn change_table(
        &mut self,
        change: TableChange,
        cell: CellPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &self.block_edit else {
            return;
        };
        let Some(grid) = &edit.grid else {
            return;
        };
        let CellPosition { row, column } = cell;
        let (table, next) = match change {
            TableChange::RowAbove => (grid.table.with_row(row), (row + 1, column)),
            TableChange::RowBelow => (grid.table.with_row(row + 1), (row, column)),
            TableChange::DeleteRow => (grid.table.without_row(row), (row, column)),
            TableChange::ColumnLeft => (grid.table.with_column(column), (row, column + 1)),
            TableChange::ColumnRight => (grid.table.with_column(column + 1), (row, column)),
            TableChange::DeleteColumn => (grid.table.without_column(column), (row, column)),
            TableChange::DeleteTable => return self.delete_table(window, cx),
        };
        let Some(table) = table else {
            self.refuse(
                t("The table cannot take this change, so it was left as it is."),
                cx,
            );
            return;
        };
        self.end_cell_step();
        self.write_table(table, cx);
        let next = CellPosition {
            row: next.0,
            column: next.1,
        };
        self.focus_cell(next, CellSelection::At(usize::MAX), window, cx);
        // The menu had the focus, and the change was made from the grid.
        if let Some(edit) = &self.block_edit {
            window.focus(&edit.editor.focus_handle(cx), cx);
        }
    }

    /// What is written next is a step of its own.
    pub(crate) fn end_cell_step(&mut self) {
        if let Some(grid) = self.block_edit.as_mut().and_then(|edit| edit.grid.as_mut()) {
            grid.step = None;
        }
    }

    /// Takes the table out and leaves the lines around it as they are.
    fn delete_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, buffer)) = self.editable_source(cx) else {
            return;
        };
        let Some(edit) = &self.block_edit else {
            return;
        };
        let range = edit.source_range(cx);
        edit_as_one_step(&buffer, range, "", cx);
        self.update_markdown_from_active_editor(false, false, window, cx);
        self.close_block(window, cx);
        window.focus(&self.focus_handle, cx);
    }
}
