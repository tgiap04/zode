//! The replacements that move a column or a row. They are made of the file's own bytes, so a
//! field or a record keeps its quoting wherever it goes.

use crate::{
    delimiter::Delimiter,
    editing::{TextEdit, delete_row_edit, leading_line_ending, serialize_last_field},
    parser::ParsedRecord,
};

/// Swaps the columns `left` and `left + 1` in every record.
pub(crate) fn swap_column_edits(
    text: &str,
    records: &[ParsedRecord],
    left: usize,
    delimiter: Delimiter,
) -> Vec<TextEdit> {
    let mut edits = Vec::with_capacity(records.len() * 2);
    for record in records {
        let Some(first) = record.fields.get(left) else {
            continue;
        };
        let first_text = text.get(first.range.clone()).unwrap_or_default();
        let Some(second) = record.fields.get(left + 1) else {
            // The record ends before the right column: an empty field takes the left one.
            if !first_text.is_empty() {
                let start = first.range.start;
                edits.push((start..start, delimiter.as_char().to_string()));
            }
            continue;
        };
        let second_text = text.get(second.range.clone()).unwrap_or_default();
        let ends_record = left + 2 == record.fields.len();
        let needs_spelling_out = ends_record
            && delimiter == Delimiter::Tab
            && !first.quoted
            && first.value.trim().is_empty();
        let moved_right = if needs_spelling_out {
            serialize_last_field(&first.value, delimiter, false)
        } else {
            first_text.to_string()
        };
        edits.push((first.range.clone(), second_text.to_string()));
        edits.push((second.range.clone(), moved_right));
    }
    edits
}

/// Takes the record at `from` to where the one at `to` is. Neighbors trade places, and the line
/// endings stay where they are. Further apart, the record is taken out with its line ending and
/// put back, so that the records in between, which a filtered table does not show, are not
/// rewritten.
pub(crate) fn move_row_edits(
    text: &str,
    records: &[ParsedRecord],
    from: usize,
    to: usize,
) -> Vec<TextEdit> {
    let (Some(moved), Some(place)) = (records.get(from), records.get(to)) else {
        return Vec::new();
    };
    let (moved, place) = (moved.range(), place.range());
    let (Some(record), Some(place_record)) = (text.get(moved.clone()), text.get(place.clone()))
    else {
        return Vec::new();
    };
    if from.abs_diff(to) == 1 {
        return in_file_order(vec![
            (moved, place_record.to_string()),
            (place, record.to_string()),
        ]);
    }
    let Some((removed, _)) = delete_row_edit(text, records, from) else {
        return Vec::new();
    };
    // A record that has no line ending of its own takes all that sets it apart from the one before
    // it: a blank line left behind would end the file in a line ending it did not have.
    let (removed, ending) = if removed.start < moved.start {
        let previous_end = from
            .checked_sub(1)
            .and_then(|previous| records.get(previous))
            .map_or(removed.start, |previous| previous.range().end);
        (
            previous_end..removed.end,
            text.get(previous_end..moved.start),
        )
    } else {
        let ending = text.get(moved.end..removed.end);
        (removed, ending)
    };
    let ending = ending.unwrap_or_default();
    let insertion = if to < from {
        (place.start..place.start, format!("{record}{ending}"))
    } else {
        match text.get(place.end..).and_then(leading_line_ending) {
            Some(place_ending) => {
                let after = place.end + place_ending.len();
                (after..after, format!("{record}{ending}"))
            }
            None => (place.end..place.end, format!("{ending}{record}")),
        }
    };
    in_file_order(vec![(removed, String::new()), insertion])
}

/// A buffer takes the replacements of one edit from the start of the file to its end.
fn in_file_order(mut edits: Vec<TextEdit>) -> Vec<TextEdit> {
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_csv_with_positions;

    fn apply(text: &str, edits: Vec<TextEdit>) -> String {
        assert!(
            edits.is_sorted_by_key(|(range, _)| (range.start, range.end)),
            "{edits:?}"
        );
        let mut result = text.to_string();
        for (range, replacement) in edits.into_iter().rev() {
            result.replace_range(range, &replacement);
        }
        result
    }

    fn swapped(text: &str, left: usize, delimiter: Delimiter) -> String {
        let records = parse_csv_with_positions(text, delimiter.as_char());
        apply(text, swap_column_edits(text, &records, left, delimiter))
    }

    fn moved(text: &str, from: usize, to: usize) -> String {
        let records = parse_csv_with_positions(text, ',');
        apply(text, move_row_edits(text, &records, from, to))
    }

    #[test]
    fn the_last_row_takes_the_blank_line_before_it() {
        assert_eq!(moved("h\na\nb\n\nc", 3, 1), "h\nc\n\na\nb");
        assert_eq!(moved("h\r\na\r\nb\r\n\r\nc", 3, 1), "h\r\nc\r\n\r\na\r\nb");
    }

    #[test]
    fn swapping_columns_keeps_each_field_as_it_was_written() {
        let text = "\u{feff}a, \"b,c\" ,d\r\n\"e\"\"f\",,g\r\n";
        assert_eq!(
            swapped(text, 0, Delimiter::Comma),
            "\u{feff} \"b,c\" ,a,d\r\n,\"e\"\"f\",g\r\n"
        );
    }

    #[test]
    fn a_short_record_is_padded_only_when_there_is_something_to_move() {
        assert_eq!(
            swapped("a,b,c\nd\ne,\nf,g\n", 1, Delimiter::Comma),
            "a,c,b\nd\ne,\nf,,g\n"
        );
    }

    #[test]
    fn a_tab_file_gets_no_empty_last_field_from_a_swap() {
        assert_eq!(swapped("a\tb\n\ty\n", 0, Delimiter::Tab), "b\ta\ny\t\"\"\n");
        assert_eq!(swapped("  \ty\n", 0, Delimiter::Tab), "y\t\"  \"\n");
        // Before the end of the row an empty field needs no quotes.
        assert_eq!(swapped("\ty\tz\n", 0, Delimiter::Tab), "y\t\tz\n");
    }

    #[test]
    fn a_row_goes_past_others_without_rewriting_them() {
        let text = "h\none\n\n\"t\nwo\"\nthree\r\nfour";
        assert_eq!(moved(text, 3, 1), "h\nthree\r\none\n\n\"t\nwo\"\nfour");
        assert_eq!(moved(text, 1, 3), "h\n\n\"t\nwo\"\nthree\r\none\nfour");
        // Past the last row, which has no line ending, the file still has none at its end.
        assert_eq!(moved(text, 4, 1), "h\nfour\r\none\n\n\"t\nwo\"\nthree");
        assert_eq!(moved(text, 1, 4), "h\n\n\"t\nwo\"\nthree\r\nfour\none");

        let records = parse_csv_with_positions(text, ',');
        let between = records[2].range();
        for edits in [
            move_row_edits(text, &records, 3, 1),
            move_row_edits(text, &records, 1, 3),
        ] {
            assert!(
                edits
                    .iter()
                    .all(|(range, _)| range.end <= between.start || range.start >= between.end),
                "{edits:?}"
            );
        }
    }

    #[test]
    fn neighbors_trade_places_and_the_line_endings_stay() {
        let text = "h\none\n\n\"t\nwo\"\nthree\r\nfour";
        assert_eq!(moved(text, 4, 3), "h\none\n\n\"t\nwo\"\nfour\r\nthree");
        assert_eq!(moved(text, 1, 2), "h\n\"t\nwo\"\n\none\nthree\r\nfour");
    }

    #[test]
    fn a_row_that_is_not_there_is_not_moved() {
        assert_eq!(moved("h\none\n", 1, 2), "h\none\n");
    }
}
