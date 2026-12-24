//! What the cells of a table read as on the page, formatting characters left out.

use std::ops::Range;
use std::rc::Rc;

use gpui::SharedString;
use pulldown_cmark::Alignment;

use crate::markup::{Mark, inline_constructs};
use crate::table_model::{CellPosition, Table};

#[cfg(test)]
thread_local! {
    pub(crate) static MAPPING_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The narrowest and widest a column counts as, in characters, when the width is shared out.
const COLUMN_WEIGHTS: (usize, usize) = (3, 40);

/// The text of a cell with its formatting characters left out.
pub(crate) struct ShownCell {
    pub(crate) text: SharedString,
    pub(crate) marks: Vec<(Range<usize>, Mark)>,
    /// What was left out, in offsets of the cell's own text, in order and apart.
    pub(crate) hidden: Vec<Range<usize>>,
    /// The characters of its longest line, which the width of its column goes by.
    longest: usize,
}

pub(crate) struct ShownTable {
    pub(crate) alignments: Vec<Alignment>,
    /// The share of the width each column gets.
    pub(crate) widths: Vec<f32>,
    pub(crate) rows: Vec<Vec<Rc<ShownCell>>>,
}

impl ShownCell {
    pub(crate) fn new(source: &str) -> Self {
        let constructs = inline_constructs(source);
        let mut markers = constructs
            .iter()
            .flat_map(|construct| construct.markers.iter().cloned())
            .filter(|marker| !marker.is_empty())
            .collect::<Vec<_>>();
        markers.sort_unstable_by_key(|marker| marker.start);
        let mut hidden: Vec<Range<usize>> = Vec::with_capacity(markers.len());
        for marker in markers {
            match hidden.last_mut() {
                Some(last) if marker.start < last.end => last.end = last.end.max(marker.end),
                _ => hidden.push(marker),
            }
        }

        let mut text = String::with_capacity(source.len());
        // How much was left out before each of them, so that an offset is mapped by a search.
        let mut left_out = Vec::with_capacity(hidden.len());
        let mut start = 0;
        let mut total = 0;
        for marker in &hidden {
            text.push_str(source.get(start..marker.start).unwrap_or_default());
            start = marker.end;
            left_out.push(total);
            total += marker.len();
        }
        text.push_str(source.get(start..).unwrap_or_default());

        let shown = |offset: usize| {
            let count = hidden.partition_point(|marker| {
                #[cfg(test)]
                MAPPING_STEPS.set(MAPPING_STEPS.get() + 1);
                marker.start < offset
            });
            let last = count.checked_sub(1);
            match last.and_then(|last| Some((hidden.get(last)?, left_out.get(last)?))) {
                Some((marker, before)) => offset - before - (marker.end.min(offset) - marker.start),
                None => offset,
            }
        };
        let marks = constructs
            .iter()
            .map(|construct| {
                let content = &construct.content;
                (shown(content.start)..shown(content.end), construct.mark)
            })
            .filter(|(range, _)| !range.is_empty())
            .collect();
        let longest = text
            .lines()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or_default();
        Self {
            text: text.into(),
            marks,
            hidden,
            longest,
        }
    }

    /// Where `offset` of the shown text is in the cell's own text.
    pub(crate) fn source_offset(hidden: &[Range<usize>], offset: usize) -> usize {
        hidden.iter().fold(offset, |offset, marker| {
            if marker.start <= offset {
                offset + marker.len()
            } else {
                offset
            }
        })
    }
}

impl ShownTable {
    pub(crate) fn new(table: &Table) -> Self {
        Self::read(table, |_| None)
    }

    /// This reading of `old` brought to `new`: a cell written the same way in both is not read
    /// again, so that typing in one costs the reading of that one.
    pub(crate) fn updated(&self, old: &Table, new: &Table) -> Self {
        Self::read(new, |position| {
            let cell = self.rows.get(position.row)?.get(position.column)?;
            (old.content(position) == new.content(position)).then(|| cell.clone())
        })
    }

    fn read(table: &Table, known: impl Fn(CellPosition) -> Option<Rc<ShownCell>>) -> Self {
        let columns = 0..table.columns();
        let rows = (0..table.rows())
            .map(|row| {
                columns
                    .clone()
                    .map(|column| {
                        let position = CellPosition { row, column };
                        known(position)
                            .unwrap_or_else(|| Rc::new(ShownCell::new(&table.cell(position))))
                    })
                    .collect()
            })
            .collect::<Vec<Vec<_>>>();
        let weights = columns
            .clone()
            .map(|column| {
                rows.iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| cell.longest)
                    .max()
                    .unwrap_or_default()
                    .clamp(COLUMN_WEIGHTS.0, COLUMN_WEIGHTS.1)
            })
            .collect::<Vec<_>>();
        let total = weights.iter().sum::<usize>().max(1);
        Self {
            alignments: columns.map(|column| table.alignment(column)).collect(),
            widths: weights
                .into_iter()
                .map(|weight| weight as f32 / total as f32)
                .collect(),
            rows,
        }
    }
}
