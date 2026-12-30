//! Turns a change to the table into replacements over the source text.

use std::ops::Range;

use crate::{
    delimiter::{Delimiter, detect_delimiter},
    parser::{ParsedRecord, parse_csv_with_positions},
};

pub(crate) type TextEdit = (Range<usize>, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Before,
    After,
}

/// A field as it goes into the file. One that was quoted stays quoted; otherwise quotes are added
/// only when the value would not read back as it is.
pub(crate) fn serialize_field(value: &str, delimiter: Delimiter, was_quoted: bool) -> String {
    let needs_quotes = was_quoted
        || value.contains([delimiter.as_char(), '"', '\r', '\n'])
        || value.trim() != value;
    if needs_quotes {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// The only field of its record must not read back as a blank line, which is no record at all,
/// nor make the file look as if it were split by another delimiter.
fn is_ambiguous_alone(value: &str) -> bool {
    value.trim().is_empty() || value.contains(Delimiter::is_candidate)
}

fn serialize_lone_field(value: &str, delimiter: Delimiter, was_quoted: bool) -> String {
    serialize_field(value, delimiter, was_quoted || is_ambiguous_alone(value))
}

/// Saving from a text editor trims the tabs at the end of a line, so in a tab-delimited file an
/// empty field that the table writes at the end of a row is spelled out.
pub(crate) fn serialize_last_field(value: &str, delimiter: Delimiter, was_quoted: bool) -> String {
    let needs_quotes = was_quoted || (delimiter == Delimiter::Tab && value.trim().is_empty());
    serialize_field(value, delimiter, needs_quotes)
}

/// A new last field, after `delimiter_count` delimiters.
fn new_row_end(delimiter_count: usize, value: &str, delimiter: Delimiter, quoted: bool) -> String {
    let mut row_end = delimiter.as_char().to_string().repeat(delimiter_count);
    row_end.push_str(&serialize_last_field(value, delimiter, quoted));
    row_end
}

/// Writes one cell, appending the delimiters a short record is missing.
pub(crate) fn write_cell_edit(
    records: &[ParsedRecord],
    record_index: usize,
    column: usize,
    value: &str,
    delimiter: Delimiter,
) -> Option<TextEdit> {
    cell_edit(records, record_index, column, value, delimiter, false)
}

/// [`write_cell_edit`] with the value in quotes whether or not it needs them, which keeps what is
/// in it from counting towards the file's delimiter.
pub(crate) fn write_quoted_cell_edit(
    records: &[ParsedRecord],
    record_index: usize,
    column: usize,
    value: &str,
    delimiter: Delimiter,
) -> Option<TextEdit> {
    cell_edit(records, record_index, column, value, delimiter, true)
}

fn cell_edit(
    records: &[ParsedRecord],
    record_index: usize,
    column: usize,
    value: &str,
    delimiter: Delimiter,
    quoted: bool,
) -> Option<TextEdit> {
    let record = records.get(record_index)?;
    if let Some(field) = record.fields.get(column) {
        let quoted = quoted || field.quoted;
        let replacement = if record.fields.len() == 1 {
            serialize_lone_field(value, delimiter, quoted)
        } else if column + 1 == record.fields.len() {
            serialize_last_field(value, delimiter, quoted)
        } else {
            serialize_field(value, delimiter, quoted)
        };
        return Some((field.range.clone(), replacement));
    }

    if record.unterminated {
        return None;
    }
    let missing_delimiters = column + 1 - record.fields.len();
    let end = record.range().end;
    let row_end = new_row_end(missing_delimiters, value, delimiter, quoted);
    Some((end..end, row_end))
}

fn line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else if text.contains('\r') && !text.contains('\n') {
        "\r"
    } else {
        "\n"
    }
}

/// A record of `column_count` empty fields, above or below the record at `record_index`.
pub(crate) fn insert_row_edit(
    text: &str,
    records: &[ParsedRecord],
    record_index: usize,
    side: Side,
    column_count: usize,
    delimiter: Delimiter,
) -> Option<TextEdit> {
    let record = records.get(record_index)?;
    let row = if column_count <= 1 {
        "\"\"".to_string()
    } else {
        new_row_end(column_count - 1, "", delimiter, false)
    };
    let ending = line_ending(text);
    let range = record.range();
    match side {
        Side::Before => Some((range.start..range.start, format!("{row}{ending}"))),
        Side::After if record.unterminated => None,
        Side::After => Some((range.end..range.end, format!("{ending}{row}"))),
    }
}

/// The line ending `text` starts with.
pub(crate) fn leading_line_ending(text: &str) -> Option<&'static str> {
    ["\r\n", "\n", "\r"]
        .into_iter()
        .find(|ending| text.starts_with(ending))
}

/// Removes a record with one line ending: its own, or for the last record the one before it, so
/// that a file which did not end in a line ending still does not.
pub(crate) fn delete_row_edit(
    text: &str,
    records: &[ParsedRecord],
    record_index: usize,
) -> Option<TextEdit> {
    const ENDINGS: [&str; 3] = ["\r\n", "\n", "\r"];
    let record = records.get(record_index)?;
    // A quote that is never closed takes the rest of the file into its record.
    if record.unterminated {
        return None;
    }
    let range = record.range();
    let after = text.get(range.end..)?;
    if let Some(ending) = leading_line_ending(after) {
        return Some((range.start..range.end + ending.len(), String::new()));
    }
    let before = text.get(..range.start)?;
    let ending_length = ENDINGS
        .iter()
        .find(|ending| before.ends_with(**ending))
        .map_or(0, |ending| ending.len());
    Some((range.start - ending_length..range.end, String::new()))
}

/// An empty field beside `column` in every record that has that column.
pub(crate) fn insert_column_edits(
    records: &[ParsedRecord],
    column: usize,
    side: Side,
    delimiter: Delimiter,
) -> Vec<TextEdit> {
    records
        .iter()
        .filter_map(|record| {
            let field = record.fields.get(column)?;
            let is_last = column + 1 == record.fields.len();
            let (offset, inserted) = match side {
                Side::Before => (field.range.start, delimiter.as_char().to_string()),
                Side::After if !is_last => (field.range.end, delimiter.as_char().to_string()),
                Side::After if record.unterminated => return None,
                Side::After => (field.range.end, new_row_end(1, "", delimiter, false)),
            };
            Some((offset..offset, inserted))
        })
        .collect()
}

/// Removes `column`, with one of its delimiters, from every record that has it.
pub(crate) fn delete_column_edits(
    records: &[ParsedRecord],
    column: usize,
    delimiter: Delimiter,
    is_tsv: bool,
) -> Vec<TextEdit> {
    records
        .iter()
        .filter_map(|record| {
            let field = record.fields.get(column)?;
            match record.fields.as_slice() {
                [only] => return Some((only.range.clone(), "\"\"".to_string())),
                [first, second] => {
                    let kept = if column == 0 { second } else { first };
                    // Other delimiters only mislead detection, which a `.tsv` never goes through.
                    let needs_quotes = if is_tsv {
                        kept.value.trim().is_empty()
                    } else {
                        is_ambiguous_alone(&kept.value)
                    };
                    if !kept.quoted && needs_quotes {
                        let replacement = serialize_lone_field(&kept.value, delimiter, false);
                        return Some((record.range(), replacement));
                    }
                }
                _ => {}
            }

            if let Some(next) = record.fields.get(column + 1) {
                return Some((field.range.start..next.range.start, String::new()));
            }
            // The field before the deleted one becomes the end of the row.
            let previous = record.fields.get(column.checked_sub(1)?)?;
            // It keeps its bytes, except where a trailing tab would be all that stands for it.
            if delimiter == Delimiter::Tab && !previous.quoted && previous.value.trim().is_empty() {
                let replacement = serialize_last_field(&previous.value, delimiter, false);
                return Some((previous.range.start..field.range.end, replacement));
            }
            Some((previous.range.end..field.range.end, String::new()))
        })
        .collect()
}

/// `text` with `edits`, which do not overlap, made to it. In one pass over the text, as there can
/// be an edit for every record.
fn apply(text: &str, edits: &[TextEdit]) -> String {
    let mut edits = edits.iter().collect::<Vec<_>>();
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let inserted = edits.iter().map(|(_, replacement)| replacement.len());
    let mut result = String::with_capacity(text.len() + inserted.sum::<usize>());
    let mut append = |piece: &str| {
        #[cfg(test)]
        tests::count_moved_bytes(piece.len());
        result.push_str(piece);
    };
    let mut copied_to = 0;
    for (range, replacement) in edits {
        append(text.get(copied_to..range.start).unwrap_or_default());
        append(replacement);
        copied_to = range.end;
    }
    append(text.get(copied_to..).unwrap_or_default());
    result
}

/// Whether the file, opened again, is split into the fields that `delimiter` splits it into.
fn reads_back(text: &str, delimiter: Delimiter, extension: Option<&str>) -> bool {
    let detected = detect_delimiter(text, extension);
    let fields = |delimiter: Delimiter| {
        parse_csv_with_positions(text, delimiter.as_char())
            .into_iter()
            .map(|record| {
                let fields = record.fields.into_iter().map(|field| field.range);
                fields.collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    detected == delimiter || fields(detected) == fields(delimiter)
}

/// Whether the file with `edits` made to it, opened again, is split by `delimiter`. Unlike
/// [`keeps_delimiter`] this parses nothing, and so can only tell that there is nothing to check.
pub(crate) fn is_split_alike(
    text: &str,
    edits: &[TextEdit],
    delimiter: Delimiter,
    extension: Option<&str>,
) -> bool {
    detect_delimiter(&apply(text, edits), extension) == delimiter
}

/// The first of `candidates` that [`keeps_delimiter`].
pub(crate) fn first_that_keeps_delimiter(
    text: &str,
    candidates: Vec<Vec<TextEdit>>,
    delimiter: Delimiter,
    extension: Option<&str>,
) -> Option<Vec<TextEdit>> {
    candidates
        .into_iter()
        .find(|edits| keeps_delimiter(text, edits, delimiter, extension))
}

/// Whether `edits` leave a file that is opened by the delimiter the table writes it with. A file
/// that would already be opened otherwise is not held to that.
pub(crate) fn keeps_delimiter(
    text: &str,
    edits: &[TextEdit],
    delimiter: Delimiter,
    extension: Option<&str>,
) -> bool {
    reads_back(&apply(text, edits), delimiter, extension) || !reads_back(text, delimiter, extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_csv_with_positions;

    fn apply(text: &str, edits: impl IntoIterator<Item = TextEdit>) -> String {
        super::apply(text, &edits.into_iter().collect::<Vec<_>>())
    }

    fn records(text: &str) -> Vec<ParsedRecord> {
        parse_csv_with_positions(text, ',')
    }

    fn write(text: &str, record: usize, column: usize, value: &str) -> String {
        apply(
            text,
            write_cell_edit(&records(text), record, column, value, Delimiter::Comma),
        )
    }

    fn insert_row(text: &str, record: usize, side: Side, columns: usize) -> String {
        apply(
            text,
            insert_row_edit(
                text,
                &records(text),
                record,
                side,
                columns,
                Delimiter::Comma,
            ),
        )
    }

    fn delete_row(text: &str, record: usize) -> String {
        apply(text, delete_row_edit(text, &records(text), record))
    }

    fn insert_column(text: &str, column: usize, side: Side) -> String {
        apply(
            text,
            insert_column_edits(&records(text), column, side, Delimiter::Comma),
        )
    }

    fn delete_column(text: &str, column: usize) -> String {
        apply(
            text,
            delete_column_edits(&records(text), column, Delimiter::Comma, false),
        )
    }

    #[test]
    fn a_plain_value_stays_plain_and_a_quoted_field_stays_quoted() {
        let serialize = |value, quoted| serialize_field(value, Delimiter::Comma, quoted);
        assert_eq!(serialize("ann", false), "ann");
        assert_eq!(serialize("ann", true), "\"ann\"");
        assert_eq!(serialize("", false), "");
        assert_eq!(serialize("a;b\tc", false), "a;b\tc");
    }

    #[test]
    fn a_value_that_would_not_read_back_is_quoted() {
        let serialize = |value| serialize_field(value, Delimiter::Comma, false);
        assert_eq!(serialize("a,b"), "\"a,b\"");
        assert_eq!(serialize("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(serialize("two\nlines"), "\"two\nlines\"");
        assert_eq!(serialize("two\rlines"), "\"two\rlines\"");
        assert_eq!(serialize(" lead"), "\" lead\"");
        assert_eq!(serialize("trail "), "\"trail \"");
        assert_eq!(
            serialize_field("a;b", Delimiter::Semicolon, false),
            "\"a;b\""
        );
        assert_eq!(serialize_field("a\tb", Delimiter::Tab, false), "\"a\tb\"");
    }

    #[test]
    fn writing_a_cell_changes_only_its_field() {
        let text = "a,b,c\n\"d\",,f\n";
        assert_eq!(write(text, 0, 1, "B"), "a,B,c\n\"d\",,f\n");
        assert_eq!(write(text, 1, 0, "D"), "a,b,c\n\"D\",,f\n");
        assert_eq!(write(text, 1, 1, "e"), "a,b,c\n\"d\",e,f\n");
        assert_eq!(write(text, 1, 2, "x,y"), "a,b,c\n\"d\",,\"x,y\"\n");
    }

    #[test]
    fn writing_an_empty_quoted_field_replaces_its_quotes() {
        assert_eq!(write("a,\"\",c", 0, 1, "b"), "a,\"b\",c");
        assert_eq!(write("\"\",b\n", 0, 0, "a"), "\"a\",b\n");
    }

    #[test]
    fn writing_the_last_field_keeps_a_carriage_return() {
        assert_eq!(write("a,b\r\nc,d\r\n", 0, 1, "B"), "a,B\r\nc,d\r\n");
    }

    #[test]
    fn writing_a_missing_cell_pads_its_record() {
        assert_eq!(
            write("a,b,c\nd\ne,f,g\n", 1, 2, "x"),
            "a,b,c\nd,,x\ne,f,g\n"
        );
        assert_eq!(write("a,b\nd", 1, 1, "x,y"), "a,b\nd,\"x,y\"");
    }

    #[test]
    fn clearing_the_only_field_of_a_record_keeps_the_record() {
        assert_eq!(write("name\nann\nbob\n", 1, 0, ""), "name\n\"\"\nbob\n");
        assert_eq!(write("name\nann\n", 1, 0, "a;b"), "name\n\"a;b\"\n");
    }

    #[test]
    fn a_missing_record_is_not_written() {
        assert_eq!(write("a,b\n", 7, 0, "x"), "a,b\n");
        assert_eq!(delete_row("a,b\n", 7), "a,b\n");
        assert_eq!(insert_row("a,b\n", 7, Side::After, 2), "a,b\n");
    }

    #[test]
    fn inserting_a_row_keeps_the_line_ending_and_the_final_newline() {
        assert_eq!(insert_row("a,b\nc,d\n", 0, Side::After, 2), "a,b\n,\nc,d\n");
        assert_eq!(insert_row("a,b\nc,d", 1, Side::After, 2), "a,b\nc,d\n,");
        assert_eq!(
            insert_row("a,b\nc,d\n", 1, Side::Before, 2),
            "a,b\n,\nc,d\n"
        );
        assert_eq!(
            insert_row("a,b\nc,d\n", 0, Side::Before, 2),
            ",\na,b\nc,d\n"
        );
        assert_eq!(
            insert_row("a,b\r\nc,d\r\n", 0, Side::After, 2),
            "a,b\r\n,\r\nc,d\r\n"
        );
        assert_eq!(
            insert_row("name\nann\n", 1, Side::After, 1),
            "name\nann\n\"\"\n"
        );
    }

    #[test]
    fn a_byte_order_mark_stays_first() {
        assert_eq!(
            insert_row("\u{feff}a,b\n", 0, Side::Before, 2),
            "\u{feff},\na,b\n"
        );
    }

    #[test]
    fn deleting_a_row_keeps_the_line_ending_and_the_final_newline() {
        let text = "a,b\nc,d\ne,f\n";
        assert_eq!(delete_row(text, 0), "c,d\ne,f\n");
        assert_eq!(delete_row(text, 1), "a,b\ne,f\n");
        assert_eq!(delete_row(text, 2), "a,b\nc,d\n");
        assert_eq!(delete_row("a,b\nc,d", 1), "a,b");
        assert_eq!(delete_row("a,b\r\nc,d\r\ne,f", 2), "a,b\r\nc,d");
        assert_eq!(delete_row("a,b\r\nc,d\r\ne,f", 1), "a,b\r\ne,f");
        assert_eq!(delete_row("a,\"x\ny\"\nc,d\n", 0), "c,d\n");
        assert_eq!(delete_row("a,b", 0), "");
    }

    #[test]
    fn a_row_with_a_quote_that_is_never_closed_is_not_deleted() {
        let text = "a,b\n1,2\n3,\"oops\n5,6\n7,8\n";
        assert_eq!(delete_row(text, 2), text);

        let text = "tên,ghi chú\n\"Nguyễn\nAn\",ổn\nLê,\"dở dang\nTrần,1\n";
        assert_eq!(delete_row(text, 2), text);
        assert_eq!(delete_row(text, 1), "tên,ghi chú\nLê,\"dở dang\nTrần,1\n");
    }

    #[test]
    fn inserting_a_column_touches_every_record_that_has_it() {
        let text = "a,b,c\nd\ne,\"f,g\",h\n";
        assert_eq!(
            insert_column(text, 0, Side::Before),
            ",a,b,c\n,d\n,e,\"f,g\",h\n"
        );
        assert_eq!(
            insert_column(text, 1, Side::Before),
            "a,,b,c\nd\ne,,\"f,g\",h\n"
        );
        assert_eq!(
            insert_column(text, 1, Side::After),
            "a,b,,c\nd\ne,\"f,g\",,h\n"
        );
        assert_eq!(
            insert_column(text, 2, Side::After),
            "a,b,c,\nd\ne,\"f,g\",h,\n"
        );
    }

    #[test]
    fn deleting_a_column_takes_one_delimiter_with_it() {
        let text = "a,b,c\nd\ne,\"f,g\",h\n";
        assert_eq!(delete_column(text, 0), "b,c\n\"\"\n\"f,g\",h\n");
        assert_eq!(delete_column(text, 1), "a,c\nd\ne,h\n");
        assert_eq!(delete_column(text, 2), "a,b\nd\ne,\"f,g\"\n");
        assert_eq!(delete_column("a,b\r\nc,d\r\n", 1), "a\r\nc\r\n");
    }

    #[test]
    fn deleting_the_last_column_leaves_the_bytes_of_the_columns_that_stay() {
        let results = [
            delete_column("a, b,c\n1, 2,3\n", 2),
            delete_column("1,5\" pipe,x\n", 2),
            delete_column(" a,b\n", 1),
            delete_column("tên, quê ,tuổi\n\"Nguyễn\nAn\", 5\" Đà Nẵng ,30\n", 2),
        ];
        assert_eq!(
            results,
            [
                "a, b\n1, 2\n",
                "1,5\" pipe\n",
                " a\n",
                "tên, quê \n\"Nguyễn\nAn\", 5\" Đà Nẵng \n",
            ]
        );
    }

    #[test]
    fn a_lone_field_of_a_tsv_is_quoted_only_when_blank() {
        let delete_first = |text: &str, is_tsv| {
            let records = parse_csv_with_positions(text, '\t');
            apply(
                text,
                delete_column_edits(&records, 0, Delimiter::Tab, is_tsv),
            )
        };

        assert_eq!(delete_first("ann\thello, world\n", true), "hello, world\n");
        assert_eq!(delete_first("ann\t\n", true), "\"\"\n");
        // A `.csv` split by tabs is read again by detection, which the comma would mislead.
        assert_eq!(
            delete_first("ann\thello, world\n", false),
            "\"hello, world\"\n"
        );
    }

    #[test]
    fn a_row_left_with_one_empty_or_ambiguous_field_is_quoted() {
        assert_eq!(delete_column("a,b\n,x\ny,\n", 1), "a\n\"\"\ny\n");
        assert_eq!(delete_column("a,b\nx,\n", 0), "b\n\"\"\n");
        assert_eq!(delete_column("a,b\nx;y,1\n", 1), "a\n\"x;y\"\n");
    }

    /// Saving from a text editor trims a line's trailing tabs, so an empty last field that the
    /// table writes has to be spelled out.
    #[test]
    fn a_tab_file_never_gets_an_empty_last_field_from_the_table() {
        let tabbed = |text: &str, edits: &dyn Fn(&[ParsedRecord]) -> Vec<TextEdit>| {
            apply(text, edits(&parse_csv_with_positions(text, '\t')))
        };
        let tab = Delimiter::Tab;

        let text = "a\tb\tc\n";
        let inserted = tabbed(text, &|records| {
            insert_row_edit(text, records, 0, Side::After, 3, tab)
                .into_iter()
                .collect()
        });
        assert_eq!(inserted, "a\tb\tc\n\t\t\"\"\n");

        assert_eq!(
            tabbed("a\tb\nc\n", &|records| insert_column_edits(
                records,
                1,
                Side::After,
                tab
            )),
            "a\tb\t\"\"\nc\n"
        );
        assert_eq!(
            tabbed("a\tb\n", &|records| insert_column_edits(
                records,
                1,
                Side::Before,
                tab
            )),
            "a\t\tb\n"
        );
        assert_eq!(
            tabbed("a\tb\n", &|records| write_cell_edit(records, 0, 1, "", tab)
                .into_iter()
                .collect()),
            "a\t\"\"\n"
        );
        assert_eq!(
            tabbed("a\tb\n", &|records| write_cell_edit(records, 0, 3, "", tab)
                .into_iter()
                .collect()),
            "a\tb\t\t\"\"\n"
        );
        assert_eq!(
            tabbed("a\t\tc\n", &|records| delete_column_edits(
                records, 2, tab, true
            )),
            "a\t\"\"\n"
        );
        assert_eq!(
            tabbed("a\tb\tc\n", &|records| delete_column_edits(
                records, 2, tab, true
            )),
            "a\tb\n"
        );
    }

    #[test]
    fn nothing_is_appended_inside_an_unterminated_quote() {
        let text = "a,b\n\"c\n";
        assert_eq!(insert_row(text, 1, Side::After, 2), text);
        assert_eq!(write(text, 1, 1, "x"), text);
        assert_eq!(insert_column(text, 0, Side::After), "a,,b\n\"c\n");
        assert_eq!(write(text, 1, 0, "c"), "a,b\n\"c\"");
    }

    thread_local! {
        static MOVED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Called for every byte that putting the edits into the text moves.
    pub(super) fn count_moved_bytes(count: usize) {
        MOVED_BYTES.set(MOVED_BYTES.get() + count);
    }

    /// Making the edits one after another moves the rest of the text for each of them.
    #[test]
    fn checking_a_column_operation_costs_as_much_as_the_text_is_long() {
        let mut text = "id,name,city\n".to_string();
        for row in 0..200_000 {
            text.push_str(&format!("{row},person {row},Huế\n"));
        }
        let records = records(&text);
        let operations = [
            delete_column_edits(&records, 1, Delimiter::Comma, false),
            insert_column_edits(&records, 1, Side::Before, Delimiter::Comma),
            insert_column_edits(&records, 2, Side::After, Delimiter::Comma),
        ];

        for edits in operations {
            assert_eq!(edits.len(), 200_001);
            // A few are enough to see the cost of each.
            for some in [&edits[..100], &edits[..]] {
                MOVED_BYTES.set(0);
                assert!(keeps_delimiter(&text, some, Delimiter::Comma, Some("csv")));
                let moved = MOVED_BYTES.get();
                assert!(moved >= text.len() / 4, "nothing was counted");
                assert!(
                    moved <= 2 * text.len(),
                    "{moved} bytes moved for {} edits of {} bytes",
                    some.len(),
                    text.len()
                );
            }
        }
    }

    /// What [`keeps_delimiter`] has to answer, with the edits made one after another.
    fn keeps_delimiter_edit_by_edit(text: &str, edits: &[TextEdit]) -> bool {
        let mut result = text.to_string();
        for (range, replacement) in edits.iter().rev() {
            result.replace_range(range.clone(), replacement);
        }
        assert_eq!(super::apply(text, edits), result);
        reads_back(&result, Delimiter::Comma, Some("csv"))
            || !reads_back(text, Delimiter::Comma, Some("csv"))
    }

    #[test]
    fn the_delimiter_is_checked_against_the_whole_edited_text() {
        let long = |cell_length: usize, end: &str| {
            let cell = "x".repeat(cell_length);
            format!("tên,a;b;c,d\n1,{cell},p;q;r\n2,3,4\n{end}")
        };
        // The second record ends close to where the sample that detection reads does.
        let sample = 64 * 1024;
        let mut texts = vec![
            "z,k,a;b;c\n0,1,x;y;z\n".to_string(),
            "a,x;y;z\nb,x;y;z\nc,d\n".to_string(),
            "\u{feff}\"Lê\nAn\",1;2,3\nx,y;z,\n".to_string(),
            format!("a,b,c\n{}", "1,2;3;4;5,6\n".repeat(40)),
        ];
        for length in (sample - 40..sample + 8).step_by(4) {
            texts.extend([long(length, ""), long(length, "u;v;w;x,y;z,0\n")]);
        }

        let mut answers = [0, 0];
        for text in texts {
            let records = records(&text);
            let last = records.len() - 1;
            let mut changes = vec![
                delete_row_edit(&text, &records, 1).into_iter().collect(),
                delete_row_edit(&text, &records, last).into_iter().collect(),
            ];
            for column in 0..3 {
                changes.push(delete_column_edits(
                    &records,
                    column,
                    Delimiter::Comma,
                    false,
                ));
                for side in [Side::Before, Side::After] {
                    changes.push(insert_column_edits(
                        &records,
                        column,
                        side,
                        Delimiter::Comma,
                    ));
                }
            }
            for record in [0, 1, last] {
                let value = "p;q;r;s";
                let edit = write_cell_edit(&records, record, 1, value, Delimiter::Comma);
                changes.push(edit.into_iter().collect());
            }

            for edits in changes {
                let kept = keeps_delimiter(&text, &edits, Delimiter::Comma, Some("csv"));
                assert_eq!(
                    kept,
                    keeps_delimiter_edit_by_edit(&text, &edits),
                    "{edits:?} in {:?}",
                    text.get(..40)
                );
                answers[usize::from(kept)] += 1;
            }
        }
        assert!(answers.iter().all(|count| *count > 5), "{answers:?}");
    }

    fn keeps(text: &str, edits: impl IntoIterator<Item = TextEdit>) -> bool {
        let edits = edits.into_iter().collect::<Vec<_>>();
        keeps_delimiter(text, &edits, Delimiter::Comma, Some("csv"))
    }

    #[test]
    fn a_value_that_would_move_the_delimiter_is_told_apart_and_quoting_settles_it() {
        let text = "tên,a;b;c\n\"Nguyễn\nAn\",2\n";
        let plain = write_cell_edit(&records(text), 1, 1, "p;q;r", Delimiter::Comma);
        let quoted = write_quoted_cell_edit(&records(text), 1, 1, "p;q;r", Delimiter::Comma);

        assert!(!keeps(text, plain));
        assert!(keeps(text, quoted.clone()));
        assert_eq!(apply(text, quoted), "tên,a;b;c\n\"Nguyễn\nAn\",\"p;q;r\"\n");
    }

    #[test]
    fn a_missing_cell_can_be_written_quoted() {
        let edit = write_quoted_cell_edit(&records("a,b,c\nLê\n"), 1, 2, "x", Delimiter::Comma);
        assert_eq!(apply("a,b,c\nLê\n", edit), "a,b,c\nLê,,\"x\"\n");
    }

    #[test]
    fn removing_a_column_can_move_the_delimiter() {
        let text = "tên,\"ghi\nchú\",a;b;c\nLê,1,x;y;z\n";
        let edits = delete_column_edits(&records(text), 0, Delimiter::Comma, false);
        assert!(!keeps(text, edits));

        // Removing the column that holds them leaves nothing to compete.
        let edits = delete_column_edits(&records(text), 2, Delimiter::Comma, false);
        assert!(keeps(text, edits));
    }

    #[test]
    fn a_change_that_splits_the_file_the_same_way_is_kept() {
        // One column is left, which every delimiter reads alike.
        let text = "tên;ghi chú\n\"Lê\nAn\";2\n";
        let records = parse_csv_with_positions(text, ';');
        let edits = delete_column_edits(&records, 1, Delimiter::Semicolon, false);

        assert!(keeps_delimiter(
            text,
            &edits,
            Delimiter::Semicolon,
            Some("csv")
        ));
    }

    #[test]
    fn a_tsv_and_a_file_already_read_otherwise_are_not_held_back() {
        let tsv = "a\tx;y;z\n1\t2\n";
        let records_of_tsv = parse_csv_with_positions(tsv, '\t');
        let edit = write_cell_edit(&records_of_tsv, 1, 1, "p;q;r", Delimiter::Tab);
        let edits = edit.into_iter().collect::<Vec<_>>();
        assert!(keeps_delimiter(tsv, &edits, Delimiter::Tab, Some("tsv")));

        let text = "a,x;y;z\n1,p;q;r\n";
        assert!(keeps(
            text,
            write_cell_edit(&records(text), 1, 0, "3", Delimiter::Comma)
        ));
    }
}
