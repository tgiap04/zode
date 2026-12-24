//! The writer: what a change to the grid does to the source lines. Every result is read back
//! before it is handed out, so that a table is never written as something else.

use pulldown_cmark::Alignment;

use crate::table_cell_text::{encode, padded};
use crate::table_line::{Line, PADDING};
use crate::table_model::{CellPosition, Table, line_index};

fn is_blank(cell: Option<&String>) -> bool {
    cell.is_some_and(|cell| cell.trim_matches(PADDING).is_empty())
}

/// An empty cell at either edge of a row is only a cell with a pipe outside it.
fn close_blank_edges(line: &mut Line) {
    line.leading_pipe |= is_blank(line.cells.first());
    line.trailing_pipe |= is_blank(line.cells.last());
    keep_the_last_pipe(line);
}

fn add_outer_pipes(line: &mut Line) {
    line.leading_pipe = true;
    line.trailing_pipe = true;
    keep_the_last_pipe(line);
}

fn keep_the_last_pipe(line: &mut Line) {
    if line.trailing_pipe
        && let Some(last) = line.cells.last_mut()
        && last.ends_with('\\')
    {
        last.push(' ');
    }
}

/// After cells came or went, a row without outer pipes must not start or end with padding.
fn tidy(line: &mut Line) {
    if !line.leading_pipe
        && let Some(first) = line.cells.first_mut()
    {
        *first = first.trim_start_matches(PADDING).to_string();
    }
    if !line.trailing_pipe
        && let Some(last) = line.cells.last_mut()
    {
        *last = last.trim_end_matches(PADDING).to_string();
    }
    close_blank_edges(line);
}

impl Table {
    /// This table as the parser reads it, adding the outer pipes where it could not without them:
    /// around the `edited` line if that is enough, so that no other line changes.
    fn checked(mut self, edited: Option<usize>) -> Option<Self> {
        if let Some(table) = self.read_back() {
            return Some(table);
        }
        if let Some(line) = edited.and_then(|index| self.lines.get_mut(index)) {
            add_outer_pipes(line);
            if let Some(table) = self.read_back() {
                return Some(table);
            }
        }
        self.lines.iter_mut().for_each(add_outer_pipes);
        self.read_back()
    }

    fn read_back(&self) -> Option<Self> {
        let read = Self::parse(&self.text())?;
        let same = read.columns() == self.columns()
            && read.lines.len() == self.lines.len()
            && read
                .lines
                .iter()
                .zip(&self.lines)
                // The delimiter may be written any way that keeps the alignment.
                .enumerate()
                .all(|(index, (read, meant))| index == 1 || read.contents().eq(meant.contents()))
            && read.alignments == self.alignments;
        same.then_some(read)
    }

    pub(crate) fn with_cell(&self, cell: CellPosition, text: &str) -> Option<Self> {
        if cell.row >= self.rows() || cell.column >= self.columns() {
            return None;
        }
        // Leaves the source as it is, however it wrote this.
        if self.cell(cell) == text {
            return Some(self.clone());
        }
        let mut table = self.clone();
        let header = self.lines.first()?;
        let line = table.lines.get_mut(line_index(cell.row))?;
        while line.cells.len() <= cell.column {
            let width = header.cells.get(line.cells.len()).map_or(1, String::len);
            if width > 1
                && let Some(last) = line.cells.last_mut()
                && !last.ends_with(PADDING)
            {
                last.push(' ');
            }
            line.cells.push(" ".repeat(width));
        }
        let old = line.cells.get_mut(cell.column)?;
        *old = padded(old, &encode(text));
        close_blank_edges(line);
        table.checked(Some(line_index(cell.row)))
    }

    /// A new empty row of the body, to be row `at`.
    pub(crate) fn with_row(&self, at: usize) -> Option<Self> {
        if at == 0 || at > self.rows() {
            return None;
        }
        let header = self.lines.first()?;
        let line = Line {
            indent: header.indent.clone(),
            leading_pipe: true,
            cells: header
                .cells
                .iter()
                .map(|cell| " ".repeat(cell.chars().count().max(1)))
                .collect(),
            trailing_pipe: true,
            trailing_space: String::new(),
        };
        let mut table = self.clone();
        table.lines.insert(line_index(at), line);
        table.checked(None)
    }

    pub(crate) fn without_row(&self, row: usize) -> Option<Self> {
        if row == 0 || row >= self.rows() {
            return None;
        }
        let mut table = self.clone();
        table.lines.remove(line_index(row));
        table.checked(None)
    }

    /// A new empty column, to be column `at`.
    pub(crate) fn with_column(&self, at: usize) -> Option<Self> {
        if at > self.columns() {
            return None;
        }
        let spaced = self
            .lines
            .get(1)?
            .cells
            .iter()
            .any(|cell| cell.starts_with(PADDING));
        let mut table = self.clone();
        table.alignments.insert(at, Alignment::None);
        for (index, line) in table.lines.iter_mut().enumerate() {
            // A row that stops short of the new column already has nothing there.
            if at > line.cells.len() {
                continue;
            }
            let cell = match (index == 1, spaced) {
                (true, true) => " --- ",
                (true, false) => "---",
                (false, true) => "     ",
                (false, false) => "   ",
            };
            line.cells.insert(at, cell.to_string());
            if spaced {
                if let Some(before) = at.checked_sub(1).and_then(|at| line.cells.get_mut(at))
                    && !before.ends_with(PADDING)
                {
                    before.push(' ');
                }
                if let Some(after) = line.cells.get_mut(at + 1)
                    && !after.starts_with(PADDING)
                {
                    after.insert(0, ' ');
                }
            }
            tidy(line);
        }
        table.checked(None)
    }

    /// Without one column. A table keeps at least one.
    pub(crate) fn without_column(&self, column: usize) -> Option<Self> {
        if self.columns() <= 1 || column >= self.columns() {
            return None;
        }
        let mut table = self.clone();
        table.alignments.remove(column);
        for line in &mut table.lines {
            if column >= line.cells.len() {
                continue;
            }
            line.cells.remove(column);
            if line.cells.is_empty() {
                line.cells.push("   ".to_string());
                line.leading_pipe = true;
                line.trailing_pipe = true;
            }
            tidy(line);
        }
        table.checked(None)
    }
}
