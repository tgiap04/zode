//! One source line of a table, cut at the pipes the parser cuts it at.

use std::ops::Range;

pub(crate) const PADDING: [char; 2] = [' ', '\t'];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub(crate) indent: String,
    pub(crate) leading_pipe: bool,
    /// What stands between the pipes, padding included.
    pub(crate) cells: Vec<String>,
    pub(crate) trailing_pipe: bool,
    pub(crate) trailing_space: String,
}

impl Line {
    pub(crate) fn split(line: &str) -> Self {
        let body = line.trim_start_matches(PADDING);
        let indent = line.strip_suffix(body).unwrap_or_default();
        let trimmed = body.trim_end_matches(PADDING);
        let trailing_space = body.strip_prefix(trimmed).unwrap_or_default();
        // The way the parser cuts a row: a pipe behind a backslash is text, wherever it is.
        let pipes = trimmed
            .match_indices('|')
            .map(|(index, _)| index)
            .filter(|index| {
                !trimmed
                    .get(..*index)
                    .is_some_and(|before| before.ends_with('\\'))
            })
            .collect::<Vec<_>>();
        let leading_pipe = pipes.first() == Some(&0);
        let trailing_pipe =
            trimmed.len() > 1 && pipes.last().is_some_and(|pipe| pipe + 1 == trimmed.len());
        let mut start = usize::from(leading_pipe);
        let end = trimmed.len() - usize::from(trailing_pipe);
        let mut cells = Vec::new();
        for pipe in pipes {
            if pipe >= start && pipe < end {
                cells.push(trimmed.get(start..pipe).unwrap_or_default().to_string());
                start = pipe + 1;
            }
        }
        cells.push(trimmed.get(start..end).unwrap_or_default().to_string());
        Self {
            indent: indent.to_string(),
            leading_pipe,
            cells,
            trailing_pipe,
            trailing_space: trailing_space.to_string(),
        }
    }

    /// How long [`Line::text`] is.
    pub(crate) fn len(&self) -> usize {
        let pipes = usize::from(self.leading_pipe) + usize::from(self.trailing_pipe);
        let cells = self.cells.iter().map(String::len).sum::<usize>();
        let between = self.cells.len().saturating_sub(1);
        self.indent.len() + pipes + cells + between + self.trailing_space.len()
    }

    pub(crate) fn text(&self) -> String {
        let pipe = |present: bool| if present { "|" } else { "" };
        [
            &self.indent,
            pipe(self.leading_pipe),
            &self.cells.join("|"),
            pipe(self.trailing_pipe),
            &self.trailing_space,
        ]
        .concat()
    }

    /// What the cell holds, in the source.
    pub(crate) fn content(&self, column: usize) -> &str {
        self.cells
            .get(column)
            .map_or("", |cell| cell.trim_matches(PADDING))
    }

    pub(crate) fn contents(&self) -> impl Iterator<Item = &str> {
        (0..self.cells.len()).map(|column| self.content(column))
    }

    /// Where the content of each cell is in the text of the line.
    pub(crate) fn content_ranges(&self) -> impl Iterator<Item = (Range<usize>, Range<usize>)> {
        let mut start = self.indent.len() + usize::from(self.leading_pipe);
        self.cells.iter().map(move |cell| {
            let segment = start..start + cell.len();
            start = segment.end + 1;
            let content = cell.trim_matches(PADDING);
            let lead = if content.is_empty() {
                cell.len().min(1)
            } else {
                cell.len() - cell.trim_start_matches(PADDING).len()
            };
            let content = segment.start + lead..segment.start + lead + content.len();
            (segment, content)
        })
    }
}
