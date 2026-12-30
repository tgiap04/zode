//! What the table is about to write to, remembered so that it can be found again after the text
//! around it has changed. Targets are taken from what is on screen, before the table catches up
//! with the buffer: a screen position means another row once it has.

use std::ops::Range;

use gpui::Context;
use text::{Anchor, BufferSnapshot, ToOffset as _};

use crate::{
    CsvPreviewView,
    delimiter::Delimiter,
    editing::write_cell_edit,
    parser::{ParsedRecord, parse_csv_with_positions},
    selection::CellPosition,
    table_writes::WriteFailure,
    types::AnyColumn,
};

#[derive(Clone)]
pub(crate) struct RecordTarget {
    /// On the line ending before it, or at the start of the buffer.
    before: Anchor,
    /// On the record's first character.
    start: Anchor,
    /// On its last character.
    last: Anchor,
    /// On the line ending after it, or on its last character at the end of the buffer.
    end: Anchor,
    ends_buffer: bool,
    /// The record as it read when it was targeted.
    text: String,
    field_count: usize,
    /// The first record as it read then, and what split it into fields: what says which column
    /// is which.
    header: String,
    delimiter: Delimiter,
}

#[derive(Clone)]
pub(crate) struct CellTarget {
    pub record: RecordTarget,
    pub column: AnyColumn,
}

/// What the user pointed at last. It stays on what the record read then, and follows it only
/// through what the table itself writes.
pub(crate) struct Aim {
    /// Where it was on screen, which tells the later clicks of a double click by their place.
    at: CellPosition,
    target: CellTarget,
}

fn text_of(source: &BufferSnapshot, range: Range<usize>) -> String {
    source.text_for_range(range).collect()
}

fn record_starting_at(records: &[ParsedRecord], offset: usize) -> Option<usize> {
    records
        .binary_search_by_key(&offset, |record| record.range().start)
        .ok()
}

impl CsvPreviewView {
    fn parsed(&self) -> Option<(&BufferSnapshot, &[ParsedRecord])> {
        let contents = &self.engine.contents;
        Some((contents.source.as_ref()?, contents.records.as_slice()))
    }

    fn record_text(&self, record_index: usize) -> Option<String> {
        let (source, records) = self.parsed()?;
        Some(text_of(source, records.get(record_index)?.range()))
    }

    /// From now on the columns must mean the same, whatever is changed in the file.
    pub(crate) fn pin_delimiter(&mut self) {
        // The delimiter picked last is not the one of what is shown yet.
        if self.is_split_outdated {
            return;
        }
        self.pinned_delimiter = Some(self.engine.contents.delimiter);
    }

    /// A record that is about to be written to.
    pub(crate) fn record_target(&mut self, record_index: usize) -> Option<RecordTarget> {
        let target = self.remember_record(record_index)?;
        self.pin_delimiter();
        Some(target)
    }

    /// Enough to find the record again.
    pub(crate) fn remember_record(&self, record_index: usize) -> Option<RecordTarget> {
        let (source, records) = self.parsed()?;
        let record = records.get(record_index)?;
        let range = record.range();
        let ends_buffer = range.end >= source.len();
        let last = source.anchor_before(range.end);
        let end = if ends_buffer {
            last
        } else {
            source.anchor_after(range.end)
        };
        Some(RecordTarget {
            before: source.anchor_before(range.start),
            start: source.anchor_after(range.start),
            last,
            end,
            ends_buffer,
            text: text_of(source, range),
            field_count: record.fields.len(),
            header: self.record_text(0)?,
            delimiter: self.engine.contents.delimiter,
        })
    }

    pub(crate) fn remember_cell(
        &self,
        record_index: usize,
        column: AnyColumn,
    ) -> Option<CellTarget> {
        Some(CellTarget {
            record: self.remember_record(record_index)?,
            column,
        })
    }

    pub(crate) fn cell_target(&mut self, cell: CellPosition) -> Option<CellTarget> {
        let record_index = self.record_index(cell.row)?;
        Some(CellTarget {
            record: self.record_target(record_index)?,
            column: cell.column,
        })
    }

    /// Remembers the cell shown at `at` as what is meant by what the user does next.
    pub(crate) fn take_aim(&mut self, at: CellPosition) {
        self.aim = (at.column.0 < self.shown_column_count())
            .then(|| self.remember_cell(self.record_index(at.row)?, at.column))
            .flatten()
            .map(|target| Aim { at, target });
    }

    pub(crate) fn is_aimed_at(&self, at: CellPosition) -> bool {
        self.aim.as_ref().is_some_and(|aim| aim.at == at)
    }

    /// Where the cell aimed at is, if it is in what the table shows.
    pub(crate) fn aimed_cell(&self) -> Option<CellPosition> {
        self.recognize_cell(&self.aim.as_ref()?.target)
    }

    /// Ends the aim, with the table brought up to date. A large file is left as it is shown:
    /// what is done to the target finds it again, and what the table still has to show of its
    /// own takes it along.
    pub(crate) fn resolve_aim(&mut self, cx: &mut Context<Self>) -> Option<CellTarget> {
        self.aim.as_ref()?;
        self.pin_delimiter();
        self.catch_up(cx);
        self.aim.take().map(|aim| aim.target)
    }

    /// The place of the cell aimed at, as record and column, before a write of the table's own.
    pub(crate) fn aimed_place(&self) -> Option<(usize, AnyColumn)> {
        let target = &self.aim.as_ref()?.target;
        Some((self.find_cell(target).ok()?, target.column))
    }

    /// Takes the aim along with what the table itself wrote.
    pub(crate) fn move_aim(&mut self, (record_index, column): (usize, AnyColumn)) {
        let moved = self.remember_cell(record_index, column);
        if let Some((aim, target)) = self.aim.as_mut().zip(moved) {
            aim.target = target;
        }
    }

    /// Where the record is now, whatever it reads: either of its ends is enough to tell.
    pub(crate) fn locate_record(&self, target: &RecordTarget) -> Option<usize> {
        let (source, records) = self.parsed()?;
        let offset = |anchor: &Anchor| anchor.is_valid(source).then(|| anchor.to_offset(source));
        let by_start = offset(&target.start).and_then(|offset| record_starting_at(records, offset));
        let ending_at = |anchor: &Anchor| {
            let offset = offset(anchor)?;
            records
                .binary_search_by_key(&offset, |record| record.range().end)
                .ok()
        };
        // The last character still ends the record when a row is added below, and the line
        // ending still does when something is typed after that character. The line ending also
        // outlives a deletion of the row along with the one before it, and then ends the row
        // above, so neither counts once the last character is gone.
        let by_end = target
            .last
            .is_valid(source)
            .then(|| ending_at(&target.last).or_else(|| ending_at(&target.end)))
            .flatten();
        // A record rewritten from end to end has none of its own characters left, and is known
        // by what still surrounds it.
        let by_end = by_end.or_else(|| self.record_in_the_place_of(target));
        match (by_start, by_end) {
            // The row was split.
            (Some(by_start), Some(by_end)) if by_start != by_end => None,
            _ => by_start.or(by_end),
        }
    }

    /// The one record between the line endings that were around the targeted one.
    fn record_in_the_place_of(&self, target: &RecordTarget) -> Option<usize> {
        let (source, records) = self.parsed()?;
        if !target.before.is_valid(source) || !(target.ends_buffer || target.end.is_valid(source)) {
            return None;
        }
        let record_index = record_starting_at(records, target.before.to_offset(source))?;
        let ends_there = if target.ends_buffer {
            record_index + 1 == records.len()
        } else {
            records.get(record_index)?.range().end == target.end.to_offset(source)
        };
        ends_there.then_some(record_index)
    }

    /// The record if it can be told from any other: it reads the same, or it was changed where
    /// it is, with one of its ends left and as many fields as before.
    pub(crate) fn recognize_record(&self, target: &RecordTarget) -> Option<usize> {
        if let Ok(record_index) = self.find_record(target) {
            return Some(record_index);
        }
        let record_index = self.record_in_the_place_of(target)?;
        let (source, records) = self.parsed()?;
        let record = records.get(record_index)?;
        let range = record.range();
        let still_at = |anchor: &Anchor, offset: usize| {
            anchor.is_valid(source) && anchor.to_offset(source) == offset
        };
        let kept_an_end = still_at(&target.start, range.start) || still_at(&target.last, range.end);
        (kept_an_end && record.fields.len() == target.field_count).then_some(record_index)
    }

    /// Where the cell is on screen now, for what only points at it.
    pub(crate) fn recognize_cell(&self, target: &CellTarget) -> Option<CellPosition> {
        self.require_same_columns(&target.record).ok()?;
        let record_index = self.recognize_record(&target.record)?;
        self.cell_at(record_index, target.column)
    }

    /// What every write goes through: the record aimed at, found again and still reading
    /// exactly as it did. A refusal costs a retry; a write that lands elsewhere costs data.
    pub(crate) fn find_record(&self, target: &RecordTarget) -> Result<usize, WriteFailure> {
        let record_index = self.locate_record(target).ok_or(WriteFailure::RowGone)?;
        if self.record_text(record_index).as_ref() != Some(&target.text) {
            return Err(WriteFailure::RowChanged);
        }
        Ok(record_index)
    }

    /// A column is reached by its place alone, so what says which one it is has to be the same.
    pub(crate) fn require_same_columns(&self, target: &RecordTarget) -> Result<(), WriteFailure> {
        let is_same = self.engine.contents.delimiter == target.delimiter
            && self.record_text(0).as_ref() == Some(&target.header);
        is_same.then_some(()).ok_or(WriteFailure::ColumnsChanged)
    }

    pub(crate) fn find_cell(&self, target: &CellTarget) -> Result<usize, WriteFailure> {
        let record_index = self.find_record(&target.record)?;
        self.require_same_columns(&target.record)?;
        Ok(record_index)
    }

    /// Whether the targeted record already reads as writing `value` would leave it.
    pub(crate) fn already_written(&self, target: &CellTarget, value: &str) -> bool {
        let delimiter = self.engine.contents.delimiter;
        let aimed = parse_csv_with_positions(&target.record.text, delimiter.as_char());
        let Some((range, replacement)) =
            write_cell_edit(&aimed, 0, target.column.0, value, delimiter)
        else {
            return false;
        };
        let mut written = target.record.text.clone();
        written.replace_range(range, &replacement);
        self.locate_record(&target.record)
            .and_then(|record_index| self.record_text(record_index))
            == Some(written)
    }
}
