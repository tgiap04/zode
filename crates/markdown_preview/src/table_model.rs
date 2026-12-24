//! A top-level Markdown table as its source lines, cut into the stretches between its pipes, so
//! that an edit rewrites the cell it is about and leaves every other byte as the user wrote it.

use std::ops::Range;

use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{Alignment, Event, Parser, Tag, TagEnd};

use crate::table_cell_text::{decode, source_offset};
use crate::table_line::Line;

/// A cell of the grid: row 0 is the header, and the delimiter line is not a row.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CellPosition {
    pub(crate) row: usize,
    pub(crate) column: usize,
}

/// The grid lays out every cell on each frame and reads the whole table again on each key, with no
/// virtual scrolling: past either of these a table is edited as its Markdown.
const MAX_GRID_CELLS: usize = 2_000;
const MAX_GRID_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Table {
    /// The header, the delimiter and the rows of the body.
    pub(crate) lines: Vec<Line>,
    pub(crate) alignments: Vec<Alignment>,
    pub(crate) line_ending: &'static str,
    /// The line breaks after the last line.
    tail: String,
}

pub(crate) fn line_index(row: usize) -> usize {
    if row == 0 { 0 } else { row + 1 }
}

/// The alignments of the table that is the whole of `text`, and where its cells are.
fn read_table(text: &str) -> Option<(Vec<Alignment>, Vec<Vec<Range<usize>>>)> {
    let mut events = Parser::new_ext(text, PARSE_OPTIONS).into_offset_iter();
    let (Event::Start(Tag::Table(alignments)), table) = events.next()? else {
        return None;
    };
    // Anything after the table, a link definition included, would be rewritten along with it.
    if table.end < text.trim_end().len() {
        return None;
    }
    let mut rows: Vec<Vec<Range<usize>>> = Vec::new();
    for (event, range) in events.by_ref() {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => rows.push(Vec::new()),
            Event::Start(Tag::TableCell) => rows.last_mut()?.push(range),
            Event::End(TagEnd::Table) => break,
            _ => {}
        }
    }
    events.next().is_none().then_some((alignments, rows))
}

impl Table {
    /// The table that is the whole of `text`, or `None` when it could not be written back as is.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (alignments, rows) = read_table(text)?;
        let line_ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let body = text.trim_end_matches(['\r', '\n']);
        if body
            .split(line_ending)
            .any(|line| line.contains(['\r', '\n']))
        {
            return None;
        }
        let table = Self {
            lines: body.split(line_ending).map(Line::split).collect(),
            alignments,
            line_ending,
            tail: text.strip_prefix(body)?.to_string(),
        };
        // The parser and this cut must agree on every cell, or writing one would damage another.
        let agrees = table.text() == text
            && table.lines.len() == rows.len() + 1
            && rows.iter().enumerate().all(|(row, cells)| {
                let line = table.lines.get(line_index(row));
                cells.len() == table.alignments.len()
                    && cells.iter().enumerate().all(|(column, range)| {
                        let read = text.get(range.clone()).unwrap_or_default();
                        line.map(|line| line.content(column))
                            == Some(read.trim_matches([' ', '\t', '\r', '\n']))
                    })
            });
        agrees.then_some(table)
    }

    pub(crate) fn text(&self) -> String {
        let lines = self.lines.iter().map(Line::text).collect::<Vec<_>>();
        lines.join(self.line_ending) + &self.tail
    }

    pub(crate) fn columns(&self) -> usize {
        self.alignments.len()
    }

    pub(crate) fn rows(&self) -> usize {
        self.lines.len().saturating_sub(1)
    }

    pub(crate) fn alignment(&self, column: usize) -> Alignment {
        self.alignments
            .get(column)
            .copied()
            .unwrap_or(Alignment::None)
    }

    /// What a cell holds, in the source.
    pub(crate) fn content(&self, cell: CellPosition) -> &str {
        self.lines
            .get(line_index(cell.row))
            .map_or("", |line| line.content(cell.column))
    }

    /// The text of a cell as it is edited.
    pub(crate) fn cell(&self, cell: CellPosition) -> String {
        decode(self.content(cell))
    }

    /// Whether a row holds no text at all, in the cells the grid shows or past them.
    pub(crate) fn is_blank_row(&self, row: usize) -> bool {
        self.lines
            .get(line_index(row))
            .is_some_and(|line| line.contents().all(str::is_empty))
    }

    fn line_start(&self, index: usize) -> usize {
        self.lines
            .iter()
            .take(index)
            .map(|line| line.len() + self.line_ending.len())
            .sum()
    }

    pub(crate) fn fits_the_grid(&self) -> bool {
        let cells = self.rows().saturating_mul(self.columns());
        let bytes = self.lines.iter().map(Line::len).sum::<usize>();
        cells <= MAX_GRID_CELLS && bytes <= MAX_GRID_BYTES
    }

    /// Where `offset` of a cell's own text is in [`Table::text`].
    pub(crate) fn source_offset(&self, cell: CellPosition, offset: usize) -> usize {
        self.cell_start(cell) + source_offset(self.content(cell), offset)
    }

    /// Where the content of a cell starts in [`Table::text`].
    pub(crate) fn cell_start(&self, cell: CellPosition) -> usize {
        let index = line_index(cell.row);
        let Some(line) = self.lines.get(index) else {
            return 0;
        };
        let within = line
            .content_ranges()
            .nth(cell.column)
            .map_or(line.text().len(), |(_, content)| content.start);
        self.line_start(index) + within
    }

    /// The cell at `offset` of [`Table::text`], and where that is in the cell's own text.
    pub(crate) fn cell_at(&self, offset: usize) -> (CellPosition, usize) {
        let mut start = 0;
        for (index, line) in self.lines.iter().enumerate() {
            let text = line.text();
            let end = start + text.len();
            if offset <= end || index + 1 == self.lines.len() {
                // The delimiter line has no cell of its own. Its end, with no rows below, is
                // the end of the table: that of the last title.
                if index == 1 {
                    if offset < end {
                        break;
                    }
                    let cell = CellPosition {
                        row: 0,
                        column: self.columns().saturating_sub(1),
                    };
                    return (cell, self.cell(cell).len());
                }
                let within = offset.saturating_sub(start);
                let Some((column, (_, content))) = line
                    .content_ranges()
                    .take(self.columns())
                    .enumerate()
                    .find(|(column, (segment, _))| {
                        within <= segment.end || column + 1 == self.columns()
                    })
                    .or_else(|| {
                        line.content_ranges()
                            .take(self.columns())
                            .enumerate()
                            .last()
                    })
                else {
                    break;
                };
                let row = index.saturating_sub(1);
                let source = line.content(column);
                let within = within.saturating_sub(content.start).min(source.len());
                let before = source
                    .get(..source.floor_char_boundary(within))
                    .unwrap_or_default();
                let cell = decode(source);
                let offset = cell.floor_char_boundary(decode(before).len().min(cell.len()));
                return (CellPosition { row, column }, offset);
            }
            start = end + self.line_ending.len();
        }
        (CellPosition::default(), 0)
    }
}
