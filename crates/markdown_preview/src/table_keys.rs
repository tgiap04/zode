//! What the keys do in the open table: move between its cells, add a row, and leave it for the
//! block next door at its edges.

use editor::actions::{Backtab, Tab};
use gpui::{Context, Focusable as _, InteractiveElement, Window};

use crate::block_edges::{last_line_start, offset_at_column};
use crate::block_handoff::{EdgeKey, lone_caret};
use crate::markdown_preview_view::MarkdownPreviewView;
use crate::table_cell_editor::CellSelection;
use crate::table_menu::TableChange;
use crate::table_model::CellPosition;

/// Where the cell being edited is among the others, and how many there are.
struct Place {
    cell: CellPosition,
    index: usize,
    rows: usize,
    columns: usize,
}

impl Place {
    fn at(&self, index: usize) -> CellPosition {
        CellPosition {
            row: index / self.columns.max(1),
            column: index % self.columns.max(1),
        }
    }

    fn next(&self) -> Option<CellPosition> {
        (self.index + 1 < self.rows * self.columns).then(|| self.at(self.index + 1))
    }

    fn previous(&self) -> Option<CellPosition> {
        self.index.checked_sub(1).map(|index| self.at(index))
    }
}

impl MarkdownPreviewView {
    /// Takes Tab and Enter while the open block is a table.
    pub(crate) fn table_actions<E: InteractiveElement>(element: E, cx: &mut Context<Self>) -> E {
        element
            .capture_action(cx.listener(|this, _: &Tab, window, cx| {
                this.press_in_cell(window, cx, Self::tab_forward)
            }))
            .capture_action(cx.listener(|this, _: &Backtab, window, cx| {
                this.press_in_cell(window, cx, Self::tab_back)
            }))
            .capture_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.press_in_cell(window, cx, Self::move_cell_down)
            }))
    }

    fn place(&self) -> Option<Place> {
        let grid = self.block_edit.as_ref()?.grid.as_ref()?;
        let (rows, columns) = (grid.table.rows(), grid.table.columns());
        Some(Place {
            cell: grid.cell,
            index: grid.cell.row * columns + grid.cell.column,
            rows,
            columns,
        })
    }

    /// Runs `press` when the key was one for the cell: a menu over the grid takes its own.
    fn press_in_cell(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        press: fn(&mut Self, Place, &mut Window, &mut Context<Self>),
    ) {
        let cell_has_the_keys = self
            .block_edit
            .as_ref()
            .is_some_and(|edit| edit.editor.focus_handle(cx).is_focused(window));
        let Some(place) = self.place().filter(|_| cell_has_the_keys) else {
            return;
        };
        cx.stop_propagation();
        press(self, place, window, cx);
    }

    fn tab_forward(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        match place.next() {
            Some(cell) => self.focus_cell(cell, CellSelection::All, window, cx),
            None => {
                let new_row = CellPosition {
                    row: place.rows,
                    column: 0,
                };
                self.change_table(TableChange::RowBelow, place.cell, window, cx);
                self.focus_cell(new_row, CellSelection::All, window, cx);
            }
        }
    }

    fn tab_back(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        match place.previous() {
            Some(cell) => self.focus_cell(cell, CellSelection::All, window, cx),
            None => {
                self.leave_block(EdgeKey::Left, 0, window, cx);
            }
        }
    }

    fn move_cell_down(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if place.cell.row + 1 < place.rows {
            let below = CellPosition {
                row: place.cell.row + 1,
                ..place.cell
            };
            self.focus_cell(below, CellSelection::All, window, cx);
        } else {
            self.start_block_after_table(window, cx);
        }
    }

    /// Takes a key that reaches the edge of a cell. `None` leaves it to the cell's editor.
    pub(crate) fn press_in_table(
        &mut self,
        key: EdgeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let place = self.place()?;
        let edit = self.block_edit.as_ref()?;
        let caret = edit.editor.update(cx, lone_caret)?;
        let text = caret.block.as_str();
        let at_start = caret.offset == 0;
        let at_end = caret.offset == text.len();
        let column = text
            .get(last_line_start(text.get(..caret.offset)?)..caret.offset)?
            .chars()
            .count();
        match key {
            EdgeKey::Left if at_start => match place.previous() {
                Some(cell) => self.focus_cell(cell, CellSelection::At(usize::MAX), window, cx),
                None => return self.leave_block(key, column, window, cx),
            },
            EdgeKey::Right if at_end => match place.next() {
                Some(cell) => self.focus_cell(cell, CellSelection::At(0), window, cx),
                None => return self.leave_block(key, column, window, cx),
            },
            EdgeKey::Up | EdgeKey::Down => {
                let down = matches!(key, EdgeKey::Down);
                if (down && !caret.on_last_row) || (!down && !caret.on_first_row) {
                    return None;
                }
                let row = if down {
                    Some(place.cell.row + 1).filter(|row| *row < place.rows)
                } else {
                    place.cell.row.checked_sub(1)
                };
                let Some(row) = row else {
                    return self.leave_block(key, column, window, cx);
                };
                let cell = CellPosition { row, ..place.cell };
                let grid = edit.grid.as_ref()?;
                let target = grid.table.cell(cell);
                let line = if down { 0 } else { last_line_start(&target) };
                let offset = offset_at_column(&target, line, column);
                self.focus_cell(cell, CellSelection::At(offset), window, cx);
            }
            EdgeKey::Backspace if at_start && text.is_empty() => {
                self.backspace_in_empty_cell(place, window, cx)
            }
            _ => return None,
        }
        Some(())
    }

    /// An empty row goes with the key, and a table of nothing but an empty header goes whole.
    /// Anywhere else the cursor goes back a cell.
    fn backspace_in_empty_cell(
        &mut self,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(grid) = self.block_edit.as_ref().and_then(|edit| edit.grid.as_ref()) else {
            return;
        };
        let row = place.cell.row;
        let empty_row = grid.table.is_blank_row(row);
        if empty_row && place.rows == 1 {
            self.change_table(TableChange::DeleteTable, place.cell, window, cx);
            return;
        }
        if empty_row && row == 0 {
            return;
        }
        // The last cell of the row above, once this row is gone.
        let previous = if empty_row {
            Some(CellPosition {
                row: row - 1,
                column: place.columns.saturating_sub(1),
            })
        } else {
            place.previous()
        };
        if empty_row {
            self.change_table(TableChange::DeleteRow, place.cell, window, cx);
        }
        if let Some(cell) = previous {
            self.focus_cell(cell, CellSelection::At(usize::MAX), window, cx);
        }
    }
}
