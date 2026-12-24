//! Which cell is selected, and the keys that act on it while no cell is being edited.

use gpui::{
    ClipboardItem, Context, DefiniteLength, KeyDownEvent, Length, ScrollStrategy, Window, point, px,
};
use ui::{ColumnWidthConfig, SharedString};

use crate::{
    CsvPreviewView,
    settings::RowRenderMechanism,
    targets::CellTarget,
    types::{AnyColumn, DisplayRow},
};

/// A cell as it is on screen. `row` is `None` for the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellPosition {
    pub row: Option<DisplayRow>,
    pub column: AnyColumn,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Movement {
    Up,
    Down,
    Left,
    Right,
    RowStart,
    RowEnd,
}

impl CellPosition {
    pub(crate) fn new(row: Option<DisplayRow>, column: AnyColumn) -> Self {
        Self { row, column }
    }

    /// Moves within a table of a header and `row_count` rows, stopping at its edges.
    pub(crate) fn moved(self, movement: Movement, row_count: usize, column_count: usize) -> Self {
        // Line 0 is the header, so data row `n` is line `n + 1`.
        let mut line = self.row.map_or(0, |row| row.0 + 1);
        let mut column = self.column.0;
        let last_column = column_count.saturating_sub(1);
        match movement {
            Movement::Up => line = line.saturating_sub(1),
            Movement::Down => line += 1,
            Movement::Left => column = column.saturating_sub(1),
            Movement::Right => column += 1,
            Movement::RowStart => column = 0,
            Movement::RowEnd => column = last_column,
        }
        Self::new(
            line.min(row_count).checked_sub(1).map(DisplayRow),
            AnyColumn(column.min(last_column)),
        )
    }

    /// The nearest cell that exists, if the table has any.
    pub(crate) fn clamped(self, row_count: usize, column_count: usize) -> Option<Self> {
        let last_column = column_count.checked_sub(1)?;
        let row = self
            .row
            .zip(row_count.checked_sub(1))
            .map(|(row, last_row)| DisplayRow(row.0.min(last_row)));
        Some(Self::new(row, AnyColumn(self.column.0.min(last_column))))
    }
}

impl CsvPreviewView {
    fn visible_row_count(&self) -> usize {
        self.engine.d2d_mapping().visible_row_count()
    }

    pub(crate) fn clamp_cell(&self, cell: CellPosition) -> Option<CellPosition> {
        cell.clamped(self.visible_row_count(), self.shown_column_count())
    }

    /// The cell of a record, unless the filter hides it.
    pub(crate) fn cell_at(&self, record_index: usize, column: AnyColumn) -> Option<CellPosition> {
        let row = match record_index {
            0 => None,
            _ => Some(self.display_row_of_record(record_index)?),
        };
        Some(CellPosition::new(row, column))
    }

    /// The selected record and column.
    pub(crate) fn selected_place(&self) -> Option<(usize, AnyColumn)> {
        let cell = self.selected?;
        Some((self.record_index(cell.row)?, cell.column))
    }

    /// The selection, to be found again once somebody else has changed the text.
    pub(crate) fn selected_target(&self) -> Option<CellTarget> {
        let (record_index, column) = self.selected_place()?;
        self.remember_cell(record_index, column)
    }

    /// The record shown on screen row `row`; record 0 is the header.
    pub(crate) fn record_index(&self, row: Option<DisplayRow>) -> Option<usize> {
        match row {
            None => (!self.engine.contents.records.is_empty()).then_some(0),
            Some(row) => self
                .engine
                .d2d_mapping()
                .get_data_row(row)
                .map(|data_row| *data_row + 1),
        }
    }

    pub(crate) fn cell_value(&self, cell: CellPosition) -> SharedString {
        self.record_index(cell.row)
            .and_then(|index| self.engine.contents.records.get(index))
            .and_then(|record| record.fields.get(cell.column.0))
            .map(|field| field.value.clone())
            .unwrap_or_default()
    }

    /// Leaving an open cell writes it, and the rows can re-sort before the button comes up or
    /// the second press of a double click lands: what the first press was on is what is meant.
    pub(crate) fn press_cell(&mut self, cell: CellPosition, click_count: usize) {
        if click_count <= 1 || !self.is_aimed_at(cell) {
            self.take_aim(cell);
        }
    }

    pub(crate) fn click_cell(
        &mut self,
        cell: CellPosition,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_aimed_at(cell) {
            self.take_aim(cell);
        }
        if click_count > 1 {
            self.open_aimed_cell(window, cx);
        } else {
            self.commit_edit(window, cx);
            if let Some(cell) = self.aimed_cell() {
                self.select_cell(cell, window, cx);
            }
        }
    }

    pub(crate) fn select_cell(
        &mut self,
        cell: CellPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_edit(window, cx);
        self.selected = self.clamp_cell(cell);
        window.focus(&self.focus_handle, cx);
        self.scroll_to_selection(window, cx);
        cx.notify();
    }

    pub(crate) fn move_selection(
        &mut self,
        movement: Movement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (rows, columns) = (self.visible_row_count(), self.shown_column_count());
        self.selected = match self.selected {
            Some(cell) => Some(cell.moved(movement, rows, columns)),
            None => CellPosition::new(Some(DisplayRow(0)), AnyColumn(0)).clamped(rows, columns),
        };
        self.scroll_to_selection(window, cx);
        cx.notify();
    }

    /// The header, row `None`, is always in view.
    pub(crate) fn scroll_to_row(&mut self, row: Option<DisplayRow>, cx: &mut Context<Self>) {
        let Some(row) = row else {
            return;
        };
        match self.settings.rendering_with {
            RowRenderMechanism::UniformList => self
                .table_interaction_state
                .read(cx)
                .scroll_handle
                .scroll_to_item(row.0, ScrollStrategy::Nearest),
            RowRenderMechanism::VariableList => self.list_state.scroll_to_reveal_item(row.0),
        }
    }

    pub(crate) fn scroll_to_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.selected else {
            return;
        };
        self.scroll_to_row(cell.row, cx);

        let rem_size = window.rem_size();
        let Some(widths) =
            ColumnWidthConfig::Resizable(self.column_widths.widths.clone()).widths_to_render(cx)
        else {
            return;
        };
        let widths = widths
            .as_slice()
            .iter()
            .map(|width| match width {
                Length::Definite(DefiniteLength::Absolute(width)) => width.to_pixels(rem_size),
                _ => px(0.),
            })
            .collect::<Vec<_>>();
        // Column 0 of the table is the row number.
        let table_column = cell.column.0 + 1;
        let Some(width) = widths.get(table_column).copied() else {
            return;
        };
        let left = widths
            .iter()
            .take(table_column)
            .fold(px(0.), |total, width| total + *width);

        let handle = &self
            .table_interaction_state
            .read(cx)
            .horizontal_scroll_handle;
        let viewport_width = handle.bounds().size.width;
        if viewport_width <= px(0.) {
            return;
        }
        let offset = handle.offset();
        let scrolled = -offset.x;
        if left < scrolled {
            handle.set_offset(point(-left, offset.y));
        } else if left + width > scrolled + viewport_width {
            handle.set_offset(point(-(left + width - viewport_width).min(left), offset.y));
        }
    }

    pub(crate) fn copy_selection(&self, cx: &mut Context<Self>) {
        if let Some(cell) = self.selected {
            let value = self.cell_value(cell).to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(value));
        }
    }

    /// Whether there was a selection to clear.
    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let had_selection = self.selected.take().is_some();
        if had_selection {
            cx.notify();
        }
        had_selection
    }

    pub(crate) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Keys of the cell editor, the context menu and the filter bubble through here as well.
        if self.cell_editor.is_some()
            || self.context_menu.is_some()
            || self.is_filter_focused(window, cx)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;

        if modifiers.secondary() && !modifiers.alt {
            match (key, modifiers.shift) {
                ("c", false) => self.copy_selection(cx),
                ("z", false) => self.undo(window, cx),
                ("z", true) => self.redo(window, cx),
                ("y", false) if cfg!(not(target_os = "macos")) => self.redo(window, cx),
                _ => return,
            }
        } else if !(modifiers.control || modifiers.alt || modifiers.platform) {
            match (key, modifiers.shift) {
                ("up", false) => self.move_selection(Movement::Up, window, cx),
                ("down", false) => self.move_selection(Movement::Down, window, cx),
                ("left", false) | ("tab", true) => self.move_selection(Movement::Left, window, cx),
                ("right", false) | ("tab", false) => {
                    self.move_selection(Movement::Right, window, cx)
                }
                ("home", false) => self.move_selection(Movement::RowStart, window, cx),
                ("end", false) => self.move_selection(Movement::RowEnd, window, cx),
                ("enter" | "f2", false) => match self.selected {
                    Some(cell) => self.start_editing(cell, window, cx),
                    None => return,
                },
                ("delete" | "backspace", false) => self.clear_selected_cell(window, cx),
                ("escape", false) => {
                    if !self.clear_selection(cx) {
                        return;
                    }
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
    }

    /// Escape drops the selection; with none to drop, the key is left to whatever is above.
    pub(crate) fn handle_cancel(
        &mut self,
        _: &menu::Cancel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.clear_selection(cx) {
            cx.propagate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(row: Option<usize>, column: usize) -> CellPosition {
        CellPosition::new(row.map(DisplayRow), AnyColumn(column))
    }

    #[test]
    fn movement_stops_at_the_edges_and_passes_through_the_header() {
        let moved = |from: CellPosition, movement| from.moved(movement, 2, 3);

        assert_eq!(moved(cell(Some(0), 0), Movement::Up), cell(None, 0));
        assert_eq!(moved(cell(None, 0), Movement::Up), cell(None, 0));
        assert_eq!(moved(cell(None, 1), Movement::Down), cell(Some(0), 1));
        assert_eq!(moved(cell(Some(1), 1), Movement::Down), cell(Some(1), 1));
        assert_eq!(moved(cell(Some(0), 0), Movement::Left), cell(Some(0), 0));
        assert_eq!(moved(cell(Some(0), 2), Movement::Right), cell(Some(0), 2));
        assert_eq!(
            moved(cell(Some(0), 1), Movement::RowStart),
            cell(Some(0), 0)
        );
        assert_eq!(moved(cell(Some(0), 1), Movement::RowEnd), cell(Some(0), 2));
    }

    #[test]
    fn a_selection_is_pulled_back_into_a_smaller_table() {
        assert_eq!(cell(Some(5), 5).clamped(2, 3), Some(cell(Some(1), 2)));
        assert_eq!(cell(Some(5), 0).clamped(0, 3), Some(cell(None, 0)));
        assert_eq!(cell(None, 1).clamped(2, 3), Some(cell(None, 1)));
        assert_eq!(cell(Some(0), 0).clamped(0, 0), None);
    }
}
