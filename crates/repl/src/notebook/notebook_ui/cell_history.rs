//! Deleting a cell and converting one lose what it held, so both can be taken
//! back. A cell that was taken out is kept as it was, with its text's own undo
//! and everything that is saved of it.

use std::collections::VecDeque;

use language::LineEnding;

use super::*;

/// Changes that can be taken back. Each holds a cell with all its outputs.
const MAX_CHANGES: usize = 50;

/// A cell that is not in the notebook for the moment.
pub(super) struct HeldCell {
    pub(super) cell: Cell,
    pub(super) set_aside_attachments: Option<serde_json::Value>,
}

/// What brings the notebook back to how it was before one change.
pub(super) enum CellChange {
    /// Takes out a cell that was put back.
    Remove(CellId),
    /// Puts a deleted cell back after the cell that was before it.
    Insert {
        held: HeldCell,
        after: Option<CellId>,
        index: usize,
        /// The empty cell that took the place of the last one.
        stand_in: Option<CellId>,
    },
    /// Shows a cell in place of the one that has its id. `runs` is how often
    /// that one had run when this was noted.
    Replace { held: HeldCell, runs: u64 },
}

#[derive(Default)]
pub(super) struct CellHistory {
    /// The oldest first.
    undo: VecDeque<CellChange>,
    redo: Vec<CellChange>,
}

impl CellHistory {
    /// Notes a change that the user made. What was undone before it cannot be
    /// repeated after it.
    pub(super) fn record(&mut self, change: CellChange) {
        self.push_undo(change);
        self.redo.clear();
    }

    fn push_undo(&mut self, change: CellChange) {
        self.undo.push_back(change);
        if self.undo.len() > MAX_CHANGES {
            self.undo.pop_front();
        }
    }

    pub(super) fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

/// Nothing more is heard of the run of a cell that left the notebook, and no
/// kernel updates its outputs by the names that they had.
pub(super) fn stop_showing_run(cell: &Cell, cx: &mut App) {
    if let Cell::Code(code_cell) = cell {
        code_cell.update(cx, |code_cell, _| {
            if code_cell.is_executing() {
                code_cell.cancel_execution();
            }
            code_cell.forget_display_ids();
        });
    }
}

impl NotebookEditor {
    pub(super) fn undo_cell_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit(cx) {
            return;
        }
        while let Some(change) = self.cell_history.undo.pop_back() {
            if self.is_overtaken(&change, cx) {
                continue;
            }
            if let Some(opposite) = self.apply_cell_change(change, window, cx) {
                self.cell_history.redo.push(opposite);
            }
            break;
        }
    }

    pub(super) fn redo_cell_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit(cx) {
            return;
        }
        while let Some(change) = self.cell_history.redo.pop() {
            if self.is_overtaken(&change, cx) {
                continue;
            }
            if let Some(opposite) = self.apply_cell_change(change, window, cx) {
                self.cell_history.push_undo(opposite);
            }
            break;
        }
    }

    /// Whether the cell that a change would replace has run since. What that run
    /// gave, or is still giving, would be lost with it.
    fn is_overtaken(&self, change: &CellChange, cx: &App) -> bool {
        let CellChange::Replace { held, runs } = change else {
            return false;
        };
        self.cell_map
            .get(&held.cell.id(cx))
            .is_some_and(|cell| run_count(cell, cx) != *runs)
    }

    /// Makes the change and gives the one that takes it back.
    fn apply_cell_change(
        &mut self,
        change: CellChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<CellChange> {
        let (opposite, index) = match change {
            CellChange::Remove(cell_id) => {
                let index = self.cell_index(&cell_id)?;
                let opposite = self.take_out_cell(index, window, cx)?;
                (opposite, self.selected_cell_index)
            }
            CellChange::Insert {
                held,
                after,
                index,
                stand_in,
            } => {
                if let Some(stand_in) = stand_in {
                    self.remove_unused_cell(&stand_in, cx);
                }
                let index = match after {
                    None => 0,
                    Some(after) => self.cell_index(&after).map_or(index, |before| before + 1),
                }
                .min(self.cell_order.len());
                let cell_id = self.put_back_cell(held, index, cx);
                (CellChange::Remove(cell_id), index)
            }
            CellChange::Replace { held, .. } => {
                let cell_id = held.cell.id(cx);
                let index = self.cell_index(&cell_id)?;
                let held = self.with_current_text(held, &cell_id, window, cx);
                let replaced = HeldCell {
                    cell: self.cell_map.remove(&cell_id)?,
                    set_aside_attachments: self.set_aside_attachments.remove(&cell_id),
                };
                self.forget_requests(&cell_id);
                stop_showing_run(&replaced.cell, cx);
                self.cell_order.remove(index);
                self.cell_list.splice(index..index + 1, 0);
                let runs = run_count(&held.cell, cx);
                self.put_back_cell(held, index, cx);
                (
                    CellChange::Replace {
                        held: replaced,
                        runs,
                    },
                    index,
                )
            }
        };
        self.selected_cell_index = index.min(self.cell_order.len().saturating_sub(1));
        self.cell_list
            .scroll_to_reveal_item(self.selected_cell_index);
        self.record_change(cx);
        self.enter_command_mode(window, cx);
        Some(opposite)
    }

    /// Takes the cell at `index` out of the notebook. Gives what puts it back.
    pub(super) fn take_out_cell(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<CellChange> {
        let cell_id = self.cell_order.get(index)?.clone();
        let cell = self.cell_map.remove(&cell_id)?;
        self.cell_order.remove(index);
        let held = HeldCell {
            cell,
            set_aside_attachments: self.set_aside_attachments.remove(&cell_id),
        };
        self.forget_requests(&cell_id);
        stop_showing_run(&held.cell, cx);
        self.cell_list.splice(index..index + 1, 0);

        let after = index
            .checked_sub(1)
            .and_then(|before| self.cell_order.get(before).cloned());
        let stand_in = if self.cell_order.is_empty() {
            self.place_empty_cell(CellType::Code, 0, window, cx);
            self.cell_order.first().cloned()
        } else {
            None
        };
        self.selected_cell_index = index.min(self.cell_order.len().saturating_sub(1));
        Some(CellChange::Insert {
            held,
            after,
            index,
            stand_in,
        })
    }

    fn put_back_cell(&mut self, held: HeldCell, index: usize, cx: &mut Context<Self>) -> CellId {
        let cell_id = held.cell.id(cx);
        // The notebook may have become read-only or writable in the meantime.
        if let Some(editor) = held.cell.editor(cx).cloned() {
            let read_only = !self.can_edit(cx);
            editor.update(cx, |editor, _| editor.set_read_only(read_only));
        }
        if let Some(attachments) = held.set_aside_attachments {
            self.set_aside_attachments
                .insert(cell_id.clone(), attachments);
        }
        self.cell_order.insert(index, cell_id.clone());
        self.cell_map.insert(cell_id.clone(), held.cell);
        self.splice_cell_list(index..index, 1, cx);
        cell_id
    }

    /// Takes out a cell that stood in for another one, unless it has been used.
    fn remove_unused_cell(&mut self, cell_id: &CellId, cx: &mut Context<Self>) {
        let Some(index) = self.cell_index(cell_id) else {
            return;
        };
        let is_unused = self.cell_map.get(cell_id).is_some_and(|cell| match cell {
            Cell::Code(code_cell) => {
                let code_cell = code_cell.read(cx);
                code_cell.current_source(cx).is_empty()
                    && !code_cell.has_outputs()
                    && !code_cell.is_executing()
            }
            _ => false,
        });
        if is_unused {
            self.cell_order.remove(index);
            self.cell_map.remove(cell_id);
            self.cell_list.splice(index..index + 1, 0);
        }
    }

    /// The held cell with the text of the one it replaces, so that what was
    /// typed since the change is not lost with it.
    fn with_current_text(
        &mut self,
        mut held: HeldCell,
        cell_id: &CellId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> HeldCell {
        let Some(current) = self.cell_map.get(cell_id) else {
            return held;
        };
        let source = current.current_source(cx);
        // Editors hold text with line feeds, and a raw cell as the file has it.
        let with_line_feeds = |mut text: String| {
            LineEnding::normalize(&mut text);
            text
        };
        if with_line_feeds(held.cell.current_source(cx)) == with_line_feeds(source.clone()) {
            return held;
        }
        match held.cell.editor(cx).cloned() {
            Some(editor) => {
                editor.update(cx, |editor, cx| editor.set_text(source, window, cx));
                if let Cell::Markdown(markdown_cell) = &held.cell {
                    markdown_cell.update(cx, |cell, cx| cell.reparse_markdown(cx));
                }
            }
            // A raw cell has no editor to take the text.
            None => {
                let previous = held.cell.to_nbformat_cell(cx);
                let original = held.cell.original(cx);
                let replacement = nbformat_cell(
                    CellType::Raw,
                    cell_id.clone(),
                    previous.metadata().clone(),
                    &source,
                );
                held.cell = self.create_cell(
                    &replacement,
                    original,
                    &mut OutputLimits::from_file(),
                    window,
                    cx,
                );
            }
        }
        held
    }
}

/// How often a cell has been run. Only code runs.
pub(super) fn run_count(cell: &Cell, cx: &App) -> u64 {
    match cell {
        Cell::Code(code_cell) => code_cell.read(cx).run_count(),
        Cell::Markdown(_) | Cell::Raw(_) => 0,
    }
}
