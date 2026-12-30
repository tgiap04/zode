use std::{
    ops::Range,
    time::{Duration, Instant},
};

use editor::Editor;
use gpui::{AppContext, Context, Entity, Subscription, Task, Window};
use text::BufferSnapshot;
use ui::{SharedString, table_row::TableRow};

use crate::{
    CsvPreviewView,
    delimiter::{Delimiter, detect_delimiter},
    types::{DataRow, LineNumber, TableCell, TableLikeContent},
    waiting::WaitingAction,
};

pub(crate) const REPARSE_DEBOUNCE: Duration = Duration::from_millis(200);

/// How long a file may be to be parsed on the UI thread, which takes about 25 ms at this length.
pub(crate) const PARSED_HERE_BYTES: usize = 1024 * 1024;

pub(crate) struct EditorState {
    pub editor: Entity<Editor>,
    pub _subscription: Subscription,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedField {
    pub value: SharedString,
    /// Everything between the two delimiters, quotes included.
    pub range: Range<usize>,
    pub quoted: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedRecord {
    pub fields: Vec<ParsedField>,
    pub lines: LineNumber,
    /// The text ends inside a quote, so anything appended to this record would become part of it.
    pub unterminated: bool,
}

impl ParsedRecord {
    /// From the start of the first field to the end of the last, without the line ending.
    pub(crate) fn range(&self) -> Range<usize> {
        let start = self.fields.first().map_or(0, |field| field.range.start);
        let end = self.fields.last().map_or(start, |field| field.range.end);
        start..end
    }
}

impl CsvPreviewView {
    pub(crate) fn parse_csv_from_active_editor(
        &mut self,
        wait_for_debounce: bool,
        cx: &mut Context<Self>,
    ) {
        // What waits for the parse has one of its own, which goes on until the table is up to
        // date and must not start over at every change to the file.
        if self.waiting.is_running() {
            return;
        }
        self.parsing_task = Some(self.parse_csv_in_background(wait_for_debounce, cx));
    }

    pub(crate) fn parse_csv_in_background(
        &mut self,
        wait_for_debounce: bool,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        cx.spawn(async move |view, cx| {
            if wait_for_debounce {
                // Smart debouncing: check if cooldown period has already passed
                let now = Instant::now();
                let should_wait = view.update(cx, |view, _| {
                    if let Some(last_end) = view.last_parse_end_time {
                        let cooldown_until = last_end + REPARSE_DEBOUNCE;
                        if now < cooldown_until {
                            Some(cooldown_until - now)
                        } else {
                            None // Cooldown already passed, parse immediately
                        }
                    } else {
                        None // First parse, no debounce
                    }
                })?;

                if let Some(wait_duration) = should_wait {
                    cx.background_executor().timer(wait_duration).await;
                }
            }

            while let Some(((buffer_snapshot, pinned_delimiter, extension), is_filtered)) = view
                .update(cx, |view, cx| {
                    let is_filtered = view.engine.is_filtered();
                    view.unparsed_source(cx).map(|source| (source, is_filtered))
                })?
            {
                let instant = Instant::now();
                let parsed_csv = cx
                    .background_spawn(async move {
                        off_ui_thread(|| {
                            let contents = from_buffer(
                                &buffer_snapshot,
                                pinned_delimiter,
                                extension.as_deref(),
                            );
                            // Made here, so that a filtered table costs the UI thread a search
                            // alone.
                            if is_filtered {
                                contents.search_texts();
                            }
                            contents
                        })
                    })
                    .await;
                let parse_duration = instant.elapsed();
                let parse_end_time: Instant = Instant::now();
                log::debug!("Parsed CSV in {}ms", parse_duration.as_millis());
                view.update(cx, move |view, cx| {
                    view.performance_metrics
                        .timings
                        .insert("Parsing", (parse_duration, Instant::now()));

                    log::debug!("Parsed {} rows", parsed_csv.rows.len());
                    view.last_parse_end_time = Some(parse_end_time);
                    view.apply_contents(parsed_csv, cx);
                    let is_overtaken = view.own_write.is_none()
                        && view.history_step.is_none()
                        && view.is_behind(cx);
                    if is_overtaken && view.waiting.is_running() {
                        view.note_overtaken(cx);
                    }
                })?;
            }
            Ok(())
        })
    }

    /// Parses what the table has just changed off the UI thread, without waiting out the
    /// debounce. Until that lands the table shows the text from before: whatever acts on it
    /// meanwhile goes through a target taken from that text, and a write catches up first, or
    /// waits for the parse when the file is a large one.
    pub(crate) fn parse_own_change(&mut self, cx: &mut Context<Self>) {
        // Also covers the parse that the editor's own events are about to ask for.
        self.last_parse_end_time = None;
        self.parse_csv_from_active_editor(true, cx);
    }

    /// What a parse needs, or `None` when the table already shows the buffer as it is. What the
    /// table wrote itself comes first and alone: it says which rows and columns it moved, which
    /// nobody else's change does. Undo and redo come next, as they are compared with what was
    /// there before.
    fn unparsed_source(
        &self,
        cx: &Context<Self>,
    ) -> Option<(BufferSnapshot, Option<Delimiter>, Option<String>)> {
        let buffer = self.editor_state().editor.read(cx).buffer().read(cx);
        let buffer = buffer.as_singleton()?;
        let buffer = buffer.read(cx);

        let is_current = self.engine.contents.source.as_ref().is_some_and(|source| {
            source.remote_id() == buffer.remote_id() && *source.version() == buffer.version()
        });
        if is_current && !self.is_split_outdated {
            return None;
        }

        let source = match (&self.own_write, &self.history_step) {
            (Some(own_write), _) => own_write.source.clone(),
            (None, Some(history_step)) => history_step.source.clone(),
            (None, None) => buffer.text_snapshot(),
        };
        Some((source, self.pinned_delimiter, self.source_extension(cx)))
    }

    pub(crate) fn source_extension(&self, cx: &Context<Self>) -> Option<String> {
        let buffer = self.editor_state().editor.read(cx).buffer().read(cx);
        let file = buffer.as_singleton()?.read(cx).file()?;
        file.path().extension().map(str::to_string)
    }

    pub(crate) fn is_behind(&self, cx: &Context<Self>) -> bool {
        self.unparsed_source(cx).is_some()
    }

    /// Whether the file is small enough to be parsed on the UI thread.
    pub(crate) fn is_parsed_here(&self, cx: &Context<Self>) -> bool {
        let limit = PARSED_HERE_BYTES;
        #[cfg(test)]
        let limit = self.parsed_here_bytes.unwrap_or(limit);
        let buffer = self.editor_state().editor.read(cx).buffer().read(cx);
        buffer
            .as_singleton()
            .is_none_or(|buffer| buffer.read(cx).len() <= limit)
    }

    /// Whether byte ranges taken from the table are ranges of the buffer as it is, once a small
    /// file was parsed again to make them so. When they are not, what needs them has to wait; and
    /// so it has while anything else waits, to be done in its turn.
    pub(crate) fn catch_up(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.waiting.is_empty() {
            return false;
        }
        if self.is_parsed_here(cx) {
            self.sync_contents(cx);
        }
        !self.is_behind(cx)
    }

    /// Re-parses now if the buffer has moved on.
    fn sync_contents(&mut self, cx: &mut Context<Self>) {
        while self.show_next_change(cx) {
            self.parsing_task = None;
        }
    }

    /// Splits the file by `delimiter` from now on, or by what the file suggests when `None`.
    pub(crate) fn pick_delimiter(
        &mut self,
        delimiter: Option<Delimiter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Written while the columns still mean what they meant when the cell was opened.
        self.commit_edit(window, cx);
        if self.waiting.is_empty() {
            self.split_by(delimiter, cx);
        } else {
            self.wait_with(WaitingAction::PickDelimiter(delimiter), window, cx);
        }
    }

    pub(crate) fn split_by(&mut self, delimiter: Option<Delimiter>, cx: &mut Context<Self>) {
        self.catch_up(cx);
        self.chosen_delimiter = delimiter;
        self.pinned_delimiter = delimiter;
        // Column numbers stand for other values from here on.
        self.selected = None;
        self.aim = None;
        self.context_menu = None;
        self.engine.applied_sorting = None;
        self.engine.forget_added_rows();
        // Where the table's own changes took a column says nothing about the new ones.
        self.own_write = None;
        self.history_step = None;
        self.is_split_outdated = true;
        if !self.catch_up(cx) {
            self.parse_own_change(cx);
        }
    }

    /// Has the table show what it wrote last, and nothing that anybody else wrote since.
    pub(crate) fn show_own_write(&mut self, cx: &mut Context<Self>) {
        if self.own_write.is_some() && self.waiting.is_empty() && self.is_parsed_here(cx) {
            self.show_next_change(cx);
            self.parse_csv_from_active_editor(true, cx);
        }
    }

    fn show_next_change(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((buffer_snapshot, pinned_delimiter, extension)) = self.unparsed_source(cx) else {
            return false;
        };
        let contents = from_buffer(&buffer_snapshot, pinned_delimiter, extension.as_deref());
        self.apply_contents(contents, cx);
        true
    }

    fn apply_contents(&mut self, contents: TableLikeContent, cx: &mut Context<Self>) {
        let is_of = |source: &BufferSnapshot| {
            let parsed = contents.source.as_ref();
            parsed.is_some_and(|parsed| parsed.version() == source.version())
        };
        let own_write = self.own_write.take_if(|own_write| is_of(&own_write.source));
        let history_step = self
            .history_step
            .take_if(|history_step| is_of(&history_step.source));
        self.is_split_outdated = false;
        let sorted_before = history_step.as_ref().and_then(|_| self.sorted_columns());
        let held_places = own_write.as_ref().map(|_| self.held_places());
        // Taken while the table still shows what they were made on.
        let selected = self.selected_target();
        let (selected_place, aimed_place) = (self.selected_place(), self.aimed_place());
        let column_count = self.engine.contents.number_of_cols;
        let added_rows = self.remember_added_rows();

        let previous = std::mem::replace(&mut self.engine.contents, contents);
        // Freeing the records of a large file takes long enough to be felt.
        cx.background_spawn(async move { drop(previous) }).detach();
        if let Some((own_write, places)) = own_write.as_ref().zip(held_places) {
            self.move_held_targets(places, own_write);
        } else if history_step.as_ref().is_some_and(|step| step.is_alone) {
            self.recognize_held_targets();
        }
        self.sync_column_widths(cx);
        self.follow_added_rows(added_rows, own_write.as_ref(), cx);
        self.engine.edited_row = self
            .cell_editor
            .as_ref()
            .and_then(|cell_editor| self.locate_record(&cell_editor.target.record))
            .and_then(|record_index| record_index.checked_sub(1))
            .map(DataRow);
        self.apply_filter_sort();

        if let Some(own_write) = own_write {
            let moved = |place| own_write.moved(place);
            let inserted = own_write
                .inserted_cell()
                // An operation that had to wait does not take the user out of another cell.
                .filter(|_| self.engine.is_filtered() && self.cell_editor.is_none());
            // Scrolled to: what was moved or added is what the user looks for.
            self.reveal_selection = own_write.is_move() || inserted.is_some();
            self.selected = inserted
                .or_else(|| selected_place.and_then(moved))
                .and_then(|(record_index, column)| self.cell_at(record_index, column));
            if let Some(place) = aimed_place.and_then(moved) {
                self.move_aim(place);
            }
        } else {
            self.selected = selected
                .filter(|_| self.engine.contents.number_of_cols == column_count)
                .and_then(|target| self.recognize_cell(&target));
        }
        if let Some((history_step, sorted_before)) = history_step.zip(sorted_before) {
            self.drop_sort_of_moved_column(&history_step, sorted_before);
        }
        self.relocate_cell_editor(cx);
        cx.notify();
    }
}

/// Runs what a background task does. In a test that is the same thread as the UI's, so this is
/// what tells the two apart there.
pub(crate) fn off_ui_thread<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    let _background_work = crate::tests::BackgroundWork::begin();
    work()
}

pub(crate) fn from_buffer(
    buffer_snapshot: &BufferSnapshot,
    pinned_delimiter: Option<Delimiter>,
    extension: Option<&str>,
) -> TableLikeContent {
    let text = buffer_snapshot.text();
    let delimiter = pinned_delimiter.unwrap_or_else(|| detect_delimiter(&text, extension));
    let records = parse_csv_with_positions(&text, delimiter.as_char());

    // Calculating the longest row, as CSV might have less headers than max row width
    let number_of_cols = records
        .iter()
        .map(|record| record.fields.len())
        .max()
        .unwrap_or(0);

    let mut table_rows = records.iter().map(create_table_row);
    let headers = table_rows
        .next()
        .unwrap_or_else(|| TableRow::from_vec(Vec::new(), 0));
    let rows = table_rows.collect();

    TableLikeContent {
        headers,
        rows,
        line_numbers: records.iter().skip(1).map(|record| record.lines).collect(),
        number_of_cols,
        records,
        delimiter,
        source: Some(buffer_snapshot.clone()),
        search_texts: Default::default(),
    }
}

/// Splits the text into records and fields, keeping the byte range of every field.
///
/// A blank line is not a record. A quote opens a quoted section only at the start of a field.
pub(crate) fn parse_csv_with_positions(text: &str, delimiter: char) -> Vec<ParsedRecord> {
    #[cfg(test)]
    crate::tests::note_parse(text.len());
    let start = if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let mut parser = RecordParser::new(start);
    let mut characters = text
        .char_indices()
        .skip_while(|(offset, _)| *offset < start)
        .peekable();

    while let Some((offset, character)) = characters.next() {
        let next = characters.peek().map(|(_, next)| *next);
        if parser.in_quotes {
            match character {
                '"' if next == Some('"') => {
                    characters.next();
                    parser.value.push('"');
                }
                '"' => parser.in_quotes = false,
                // The line feed that follows stands for the pair.
                '\r' if next == Some('\n') => {}
                _ => {
                    if character == '\n' || character == '\r' {
                        parser.line += 1;
                    }
                    parser.value.push(character);
                }
            }
            continue;
        }

        match character {
            '"' if !parser.quoted && parser.value.chars().all(char::is_whitespace) => {
                parser.in_quotes = true;
                parser.quoted = true;
            }
            _ if character == delimiter => {
                parser.end_field(offset);
                parser.field_start = offset + character.len_utf8();
            }
            '\r' | '\n' => {
                parser.end_record(offset);
                let mut next_start = offset + 1;
                if character == '\r' && next == Some('\n') {
                    characters.next();
                    next_start += 1;
                }
                parser.line += 1;
                parser.record_start_line = parser.line;
                parser.field_start = next_start;
            }
            _ => parser.value.push(character),
        }
    }

    if parser.field_start < text.len() || !parser.fields.is_empty() {
        parser.end_record(text.len());
    }
    parser.records
}

struct RecordParser {
    records: Vec<ParsedRecord>,
    fields: Vec<ParsedField>,
    value: String,
    field_start: usize,
    quoted: bool,
    in_quotes: bool,
    /// 1-based line of the character being read.
    line: usize,
    record_start_line: usize,
}

impl RecordParser {
    fn new(field_start: usize) -> Self {
        Self {
            records: Vec::new(),
            fields: Vec::new(),
            value: String::new(),
            field_start,
            quoted: false,
            in_quotes: false,
            line: 1,
            record_start_line: 1,
        }
    }

    fn end_field(&mut self, end: usize) {
        self.fields.push(ParsedField {
            value: std::mem::take(&mut self.value).into(),
            range: self.field_start..end,
            quoted: self.quoted,
        });
        self.quoted = false;
    }

    fn end_record(&mut self, end: usize) {
        self.end_field(end);
        let fields = std::mem::take(&mut self.fields);
        let is_blank_line = matches!(
            fields.as_slice(),
            [field] if !field.quoted && field.value.trim().is_empty()
        );
        if is_blank_line {
            return;
        }

        let lines = if self.record_start_line == self.line {
            LineNumber::Line(self.record_start_line)
        } else {
            LineNumber::LineRange(self.record_start_line, self.line)
        };
        self.records.push(ParsedRecord {
            fields,
            lines,
            unterminated: self.in_quotes,
        });
    }
}

/// Only the cells the record has: padding each row to the widest one costs rows times columns.
fn create_table_row(record: &ParsedRecord) -> TableRow<TableCell> {
    let cells = record
        .fields
        .iter()
        .map(|field| TableCell::Real {
            cached_value: field.value.clone(),
        })
        .collect::<Vec<_>>();

    TableRow::from_vec(cells, record.fields.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_cells(text: &str) -> Vec<Vec<(SharedString, Range<usize>)>> {
        parse_csv_with_positions(text, ',')
            .into_iter()
            .map(|record| {
                record
                    .fields
                    .into_iter()
                    .map(|field| (field.value, field.range))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn test_csv_parsing_basic() {
        let csv_data = "Name,Age,City\nJohn,30,New York\nJane,25,Los Angeles";
        let parsed = TableLikeContent::from_str(csv_data.to_string());

        assert_eq!(parsed.headers.cols(), 3);
        assert_eq!(parsed.headers[0].display_value().unwrap().as_ref(), "Name");
        assert_eq!(parsed.headers[1].display_value().unwrap().as_ref(), "Age");
        assert_eq!(parsed.headers[2].display_value().unwrap().as_ref(), "City");

        assert_eq!(parsed.rows.len(), 2);
        assert_eq!(parsed.rows[0][0].display_value().unwrap().as_ref(), "John");
        assert_eq!(parsed.rows[0][1].display_value().unwrap().as_ref(), "30");
        assert_eq!(
            parsed.rows[0][2].display_value().unwrap().as_ref(),
            "New York"
        );
    }

    #[test]
    fn test_csv_parsing_with_quotes() {
        let csv_data = r#"Name,Description
"John Doe","A person with ""special"" characters"
Jane,"Simple name""#;
        let parsed = TableLikeContent::from_str(csv_data.to_string());

        assert_eq!(parsed.headers.cols(), 2);
        assert_eq!(parsed.rows.len(), 2);
        assert_eq!(
            parsed.rows[0][1].display_value().unwrap().as_ref(),
            r#"A person with "special" characters"#
        );
    }

    #[test]
    fn test_csv_parsing_with_newlines_in_quotes() {
        let csv_data = "Name,Description,Status\n\"John\nDoe\",\"A person with\nmultiple lines\",Active\n\"Jane Smith\",\"Simple\",\"Also\nActive\"";
        let parsed = TableLikeContent::from_str(csv_data.to_string());

        assert_eq!(parsed.headers.cols(), 3);
        assert_eq!(parsed.headers[0].display_value().unwrap().as_ref(), "Name");
        assert_eq!(
            parsed.headers[1].display_value().unwrap().as_ref(),
            "Description"
        );
        assert_eq!(
            parsed.headers[2].display_value().unwrap().as_ref(),
            "Status"
        );

        assert_eq!(parsed.rows.len(), 2);
        assert_eq!(
            parsed.rows[0][0].display_value().unwrap().as_ref(),
            "John\nDoe"
        );
        assert_eq!(
            parsed.rows[0][1].display_value().unwrap().as_ref(),
            "A person with\nmultiple lines"
        );
        assert_eq!(
            parsed.rows[0][2].display_value().unwrap().as_ref(),
            "Active"
        );

        assert_eq!(
            parsed.rows[1][0].display_value().unwrap().as_ref(),
            "Jane Smith"
        );
        assert_eq!(
            parsed.rows[1][1].display_value().unwrap().as_ref(),
            "Simple"
        );
        assert_eq!(
            parsed.rows[1][2].display_value().unwrap().as_ref(),
            "Also\nActive"
        );

        // Check line numbers
        assert_eq!(parsed.line_numbers.len(), 2);
        match &parsed.line_numbers[0] {
            LineNumber::LineRange(start, end) => {
                assert_eq!(start, &2);
                assert_eq!(end, &4);
            }
            _ => panic!("Expected LineRange for multiline row"),
        }
        match &parsed.line_numbers[1] {
            LineNumber::LineRange(start, end) => {
                assert_eq!(start, &5);
                assert_eq!(end, &6);
            }
            _ => panic!("Expected LineRange for second multiline row"),
        }
    }

    #[test]
    fn test_spans_run_from_delimiter_to_delimiter() {
        let cells = parse_cells("a,\"\",c");
        assert_eq!(cells[0][1].1, 2..4, "an empty quoted field owns its quotes");
    }

    #[test]
    fn test_span_stops_before_carriage_return() {
        let cells = parse_cells("a,b\r\nc,d\r\n");
        assert_eq!(cells[0][1].1, 2..3);
    }

    #[test]
    fn test_row_of_empty_fields_is_a_row() {
        let cells = parse_cells("a,b\n,\n\nc,d\n");
        assert_eq!(cells.len(), 3, "only the blank line is not a row");
    }

    /// Padding every row to the widest one let a single long line cost gigabytes.
    #[test]
    fn rows_hold_only_the_cells_they_have() {
        let text = format!("{}\nb,c\n{}", ",".repeat(4_999), "a\n".repeat(4_999));

        let parsed = TableLikeContent::from_str(text);

        assert_eq!(parsed.number_of_cols, 5_000);
        assert_eq!(parsed.rows.first().map(|row| row.cols()), Some(2));
        let cells = parsed.rows.iter().map(|row| row.cols()).sum::<usize>();
        assert_eq!(cells, 5_001);
    }

    #[test]
    fn test_empty_csv() {
        let parsed = TableLikeContent::from_str("".to_string());
        assert_eq!(parsed.headers.cols(), 0);
        assert!(parsed.rows.is_empty());
    }

    #[test]
    fn test_csv_parsing_quote_offset_handling() {
        let csv_data = r#"first,"se,cond",third"#;
        let parsed_cells = parse_cells(csv_data);

        assert_eq!(parsed_cells.len(), 1); // One row
        assert_eq!(parsed_cells[0].len(), 3); // Three cells

        // first: 0..5 (no quotes)
        let (content1, range1) = &parsed_cells[0][0];
        assert_eq!(content1.as_ref(), "first");
        assert_eq!(*range1, 0..5);

        // "se,cond": 6..15 (includes quotes in range, content without quotes)
        let (content2, range2) = &parsed_cells[0][1];
        assert_eq!(content2.as_ref(), "se,cond");
        assert_eq!(*range2, 6..15);

        // third: 16..21 (no quotes)
        let (content3, range3) = &parsed_cells[0][2];
        assert_eq!(content3.as_ref(), "third");
        assert_eq!(*range3, 16..21);
    }

    #[test]
    fn test_csv_parsing_complex_quotes() {
        let csv_data = r#"id,"name with spaces","description, with commas",status
1,"John Doe","A person with ""quotes"" and, commas",active
2,"Jane Smith","Simple description",inactive"#;
        let parsed_cells = parse_cells(csv_data);

        assert_eq!(parsed_cells.len(), 3); // header + 2 rows

        // Check header row
        let header_row = &parsed_cells[0];
        assert_eq!(header_row.len(), 4);

        // id: 0..2
        assert_eq!(header_row[0].0.as_ref(), "id");
        assert_eq!(header_row[0].1, 0..2);

        // "name with spaces": 3..21 (includes quotes)
        assert_eq!(header_row[1].0.as_ref(), "name with spaces");
        assert_eq!(header_row[1].1, 3..21);

        // "description, with commas": 22..48 (includes quotes)
        assert_eq!(header_row[2].0.as_ref(), "description, with commas");
        assert_eq!(header_row[2].1, 22..48);

        // status: 49..55
        assert_eq!(header_row[3].0.as_ref(), "status");
        assert_eq!(header_row[3].1, 49..55);

        // Check first data row
        let first_row = &parsed_cells[1];
        assert_eq!(first_row.len(), 4);

        // 1: 56..57
        assert_eq!(first_row[0].0.as_ref(), "1");
        assert_eq!(first_row[0].1, 56..57);

        // "John Doe": 58..68 (includes quotes)
        assert_eq!(first_row[1].0.as_ref(), "John Doe");
        assert_eq!(first_row[1].1, 58..68);

        // Content should be stripped of quotes but include escaped quotes
        assert_eq!(
            first_row[2].0.as_ref(),
            r#"A person with "quotes" and, commas"#
        );
        // The range should include the outer quotes: 69..107
        assert_eq!(first_row[2].1, 69..107);

        // active: 108..114
        assert_eq!(first_row[3].0.as_ref(), "active");
        assert_eq!(first_row[3].1, 108..114);
    }

    #[test]
    fn test_tab_and_semicolon_separated_text() {
        let values = |text, delimiter| {
            parse_csv_with_positions(text, delimiter)
                .iter()
                .map(|record| {
                    record
                        .fields
                        .iter()
                        .map(|field| field.value.to_string())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(values("a\t\"b\tc\"\td,e\n", '\t'), [["a", "b\tc", "d,e"]]);
        assert_eq!(values("1,5;\"x;y\"\n", ';'), [["1,5", "x;y"]]);
    }

    #[test]
    fn test_record_span_quoted_flags_and_unterminated_quote() {
        let records = parse_csv_with_positions("\"a\",b\r\n\"c,d\n", ',');

        assert_eq!(records[0].range(), 0..5);
        assert!(records[0].fields[0].quoted);
        assert!(!records[0].fields[1].quoted);
        assert!(!records[0].unterminated);
        assert_eq!(records[1].range(), 7..12);
        assert!(records[1].unterminated);
    }

    #[test]
    fn test_a_quote_inside_a_value_is_just_a_character() {
        assert_eq!(parse_cells("5\" pipe,x\ny,z").len(), 2);
    }

    #[test]
    fn test_byte_order_mark_and_a_final_empty_quoted_field() {
        let cells = parse_cells("\u{feff}\"a\"\n\"\"");

        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0][0], ("a".into(), 3..6));
        assert_eq!(cells[1][0], ("".into(), 7..9));
    }
}

impl TableLikeContent {
    #[cfg(test)]
    pub fn from_str(text: String) -> Self {
        use text::{Buffer, BufferId, ReplicaId};

        let buffer_id = BufferId::new(1).unwrap();
        let buffer = Buffer::new(ReplicaId::LOCAL, buffer_id, text);
        let snapshot = buffer.snapshot();
        from_buffer(snapshot, None, Some("csv"))
    }
}
