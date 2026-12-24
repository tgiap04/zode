use pulldown_cmark::Alignment;

use crate::table_model::{CellPosition, Table};
use crate::table_shown::{MAPPING_STEPS, ShownCell};

fn table(text: &str) -> Table {
    Table::parse(text).unwrap_or_else(|| {
        // An assertion, so that a table refused by mistake reads as a failed test.
        assert_eq!(None, Some(text), "the table should open as a grid");
        unreachable!()
    })
}

fn at(row: usize, column: usize) -> CellPosition {
    CellPosition { row, column }
}

fn cells(table: &Table) -> Vec<Vec<String>> {
    (0..table.rows())
        .map(|row| {
            (0..table.columns())
                .map(|column| table.cell(at(row, column)))
                .collect()
        })
        .collect()
}

#[track_caller]
fn assert_edit(edited: Option<Table>, expected: &str) {
    assert_eq!(edited.map(|table| table.text()).as_deref(), Some(expected));
}

const ALIGNED: &str = "| a    | b   | c    |\n| :--- | :-: | ---: |\n| 1    | 2   | 3    |";

#[test]
fn reads_the_cells_and_gives_the_text_back() {
    let cases: [(&str, &[&[&str]]); 9] = [
        (
            "| a | b |\n|---|---|\n| 1 | 2 |",
            &[&["a", "b"], &["1", "2"]],
        ),
        ("a|b\n-|-\n1|2", &[&["a", "b"], &["1", "2"]]),
        ("   | a |\n   | - |\n   |   x   |", &[&["a"], &["x"]]),
        (
            "| a | b |\n|---|---|\n| 1 |\n| 1 | 2 | 3 |",
            &[&["a", "b"], &["1", ""], &["1", "2"]],
        ),
        ("|a|b|\n|-|-|\n|||", &[&["a", "b"], &["", ""]]),
        (
            "| a \\| b | `x\\|y` |\n|---|---|\n| c:\\dir\\ | \\\\| |",
            &[&["a | b", "`x|y`"], &["c:\\dir\\", "\\|"]],
        ),
        (
            "| **a** [l](u) |\n|---|\n| one<br>two |",
            &[&["**a** [l](u)"], &["one\ntwo"]],
        ),
        ("| `<br>` <br/> |\n|---|", &[&["`<br>` <br/>"]]),
        ("| Đầu 🎉 |\n|---|\ntext", &[&["Đầu 🎉"], &["text"]]),
    ];
    for (text, expected) in cases {
        let table = table(text);
        assert_eq!(cells(&table), expected, "{text:?}");
        assert_eq!(table.text(), text);
    }
}

#[test]
fn refuses_what_is_not_one_top_level_table() {
    for text in [
        "",
        "paragraph",
        "> | a |\n> |---|",
        "- | a |\n  |---|",
        "| a |\n|---|\n\nafter",
        "| a |\n|---|\n# heading",
        "intro\n\n| a |\n|---|",
        "| a | b |\n|---|",
        "```\n| a |\n|---|\n```",
        "| a |\r\n|---|\n| 1 |",
    ] {
        assert_eq!(Table::parse(text), None, "{text:?}");
    }
}

#[test]
fn reads_the_alignment_of_each_column() {
    let table = table(ALIGNED);
    assert_eq!(
        [0, 1, 2].map(|column| table.alignment(column)),
        [Alignment::Left, Alignment::Center, Alignment::Right]
    );
}

#[test]
fn a_cell_edit_rewrites_only_that_cell() {
    let table = table(ALIGNED);
    assert_edit(
        table.with_cell(at(1, 1), "x"),
        "| a    | b   | c    |\n| :--- | :-: | ---: |\n| 1    | x   | 3    |",
    );
    assert_edit(
        table.with_cell(at(0, 0), "longer title"),
        "| longer title | b   | c    |\n| :--- | :-: | ---: |\n| 1    | 2   | 3    |",
    );
    assert_edit(
        table.with_cell(at(1, 2), ""),
        "| a    | b   | c    |\n| :--- | :-: | ---: |\n| 1    | 2   |      |",
    );
    assert_edit(table.with_cell(at(1, 1), "2"), ALIGNED);
}

#[test]
fn a_cell_edit_keeps_compact_and_bare_tables_as_they_were() {
    assert_edit(
        table("|a|b|\n|-|-|\n|1|2|").with_cell(at(1, 0), "one"),
        "|a|b|\n|-|-|\n|one|2|",
    );
    assert_edit(
        table("a | b\n--|--\n1 | 2").with_cell(at(1, 1), "two"),
        "a | b\n--|--\n1 | two",
    );
    // An emptied cell at the edge needs its pipe, or it would not be a cell any more.
    assert_edit(
        table("a | b\n--|--\n1 | 2").with_cell(at(1, 1), ""),
        "a | b\n--|--\n1 | |",
    );
    assert_edit(
        table("|a|\n|-|\n|1|").with_cell(at(1, 0), ""),
        "|a|\n|-|\n||",
    );
}

#[test]
fn what_is_typed_comes_back() {
    let typed = [
        "a|b",
        "`a|b`",
        "a\\|b",
        "a\\\\|b",
        "c:\\dir\\",
        "\\",
        "two\nlines",
        "trailing\n",
        "a\\ \nb",
        "**bold** _it_ [link](u) ~~gone~~",
        "# not a heading",
        "- not a list",
        "> not a quote",
        "```",
        "---",
        "<div>",
        "Đầu 🎉",
        "",
    ];
    for source in [
        "| a | b |\n|---|---|\n| 1 | 2 |",
        "a|b\n-|-\n1|2",
        "a|\n-|\n1",
    ] {
        for text in typed {
            for cell in [at(0, 0), at(1, 0)] {
                let original = table(source);
                let edited = original.with_cell(cell, text);
                let read = edited
                    .as_ref()
                    .and_then(|edited| Table::parse(&edited.text()))
                    .map(|read| (read.cell(cell), read.rows(), read.columns()));
                assert_eq!(
                    read,
                    Some((text.to_string(), original.rows(), original.columns())),
                    "{text:?} in {source:?}: {:?}",
                    edited.map(|edited| edited.text())
                );
            }
        }
    }
}

#[test]
fn a_pipe_is_escaped_and_a_line_break_is_a_tag() {
    let table = table("| a |\n|---|\n| 1 |");
    assert_edit(
        table.with_cell(at(1, 0), "x|y\nz"),
        "| a |\n|---|\n| x\\|y<br>z |",
    );
    assert_edit(
        table.with_cell(at(1, 0), "x\r\ny\rz"),
        "| a |\n|---|\n| x<br>y<br>z |",
    );
}

#[test]
fn spaces_typed_at_the_ends_stay_in_the_source() {
    let table = table("| a |\n|---|\n| 1 |");
    let edited = table.with_cell(at(1, 0), "  x  ");
    assert_eq!(
        edited.as_ref().map(Table::text).as_deref(),
        Some("| a |\n|---|\n|   x   |")
    );
    // Markdown reads them as the padding of the cell.
    assert_eq!(
        edited.map(|table| table.cell(at(1, 0))).as_deref(),
        Some("x")
    );
}

#[test]
fn rows_are_inserted_and_deleted() {
    let table = table(ALIGNED);
    assert_edit(
        table.with_row(1),
        "| a    | b   | c    |\n| :--- | :-: | ---: |\n|      |     |      |\n| 1    | 2   | 3    |",
    );
    assert_edit(
        table.with_row(2),
        "| a    | b   | c    |\n| :--- | :-: | ---: |\n| 1    | 2   | 3    |\n|      |     |      |",
    );
    assert_edit(
        table.without_row(1),
        "| a    | b   | c    |\n| :--- | :-: | ---: |",
    );
    assert_eq!(table.without_row(0), None, "the header stays");
    assert_eq!(table.with_row(0), None, "nothing goes above the header");
    assert_eq!(table.with_row(3), None);
    assert_eq!(table.without_row(2), None);
}

#[test]
fn columns_are_inserted_and_deleted_with_their_alignment() {
    let table = table(ALIGNED);
    assert_edit(
        table.with_column(1),
        "| a    |     | b   | c    |\n| :--- | --- | :-: | ---: |\n| 1    |     | 2   | 3    |",
    );
    assert_edit(
        table.with_column(3),
        "| a    | b   | c    |     |\n| :--- | :-: | ---: | --- |\n| 1    | 2   | 3    |     |",
    );
    assert_edit(
        table.without_column(1),
        "| a    | c    |\n| :--- | ---: |\n| 1    | 3    |",
    );
    assert_edit(
        table.without_column(0),
        "| b   | c    |\n| :-: | ---: |\n| 2   | 3    |",
    );
    assert_eq!(table.with_column(4), None);
    assert_eq!(table.without_column(3), None);
}

#[test]
fn the_last_column_is_not_deleted() {
    assert_eq!(table("| a |\n|---|\n| 1 |").without_column(0), None);
}

#[test]
fn a_table_without_outer_pipes_survives_column_changes() {
    let table = table("a | b\n:-|-:\n1 | 2");
    for (edited, columns) in [
        (table.with_column(0), 3),
        (table.with_column(2), 3),
        (table.without_column(0), 1),
        (table.without_column(1), 1),
    ] {
        let read = edited.and_then(|edited| Table::parse(&edited.text()));
        assert_eq!(
            read.map(|read| (read.columns(), read.rows())),
            Some((columns, 2))
        );
    }
    assert_eq!(
        table.without_column(0).map(|table| table.alignment(0)),
        Some(Alignment::Right)
    );
}

#[test]
fn short_and_long_rows_lose_nothing() {
    let table = table("| a | b |\n|---|---|\n| 1 |\n| 3 | 4 | spare |");
    assert_edit(
        table.with_cell(at(1, 1), "2"),
        "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 | spare |",
    );
    assert_edit(
        table.with_column(2),
        "| a | b |   |\n|---|---|---|\n| 1 |\n| 3 | 4 |   | spare |",
    );
    assert_edit(
        table.without_column(1),
        "| a |\n|---|\n| 1 |\n| 3 | spare |",
    );
    assert_edit(
        table.without_column(0),
        "| b |\n|---|\n|   |\n| 4 | spare |",
    );
}

#[test]
fn line_endings_are_kept() {
    let table = table("| a |\r\n|---|\r\n| 1 |\r\n");
    assert_edit(
        table.with_cell(at(1, 0), "2"),
        "| a |\r\n|---|\r\n| 2 |\r\n",
    );
    assert_edit(table.with_row(2), "| a |\r\n|---|\r\n| 1 |\r\n|   |\r\n");
    assert_edit(table.without_row(1), "| a |\r\n|---|\r\n");
}

#[test]
fn a_source_offset_finds_its_cell_and_back() {
    let text = "| a | b\\|c |\n|---|---|\n| one<br>two | 2 |";
    let table = table(text);
    for row in 0..2 {
        for column in 0..2 {
            let start = table.cell_start(at(row, column));
            assert_eq!(table.cell_at(start), (at(row, column), 0), "{row} {column}");
        }
    }
    assert_eq!(table.cell_start(at(1, 0)), text.find("one").unwrap_or(0));
    // Behind `b\|` in the source is behind `b|` in the cell.
    let behind_pipe = text.find("c |").unwrap_or(0);
    assert_eq!(table.cell_at(behind_pipe), (at(0, 1), 2));
    let second_line = text.find("two").unwrap_or(0);
    assert_eq!(table.cell_at(second_line), (at(1, 0), 4));
    assert_eq!(table.cell_at(0), (at(0, 0), 0));
    assert_eq!(table.cell_at(text.len()), (at(1, 1), 1));
    assert_eq!(table.cell_at(text.find("---").unwrap_or(0)), (at(0, 0), 0));
    assert_eq!(table.cell_at(text.len() + 100), (at(1, 1), 1));

    // With no rows below, the table ends on the delimiter: the end is that of the last title.
    let titles = "| a | bc |\n|---|---|";
    let table = self::table(titles);
    assert_eq!(table.cell_at(titles.len()), (at(0, 1), 2));
    assert_eq!(
        table.cell_at(titles.find("---").unwrap_or(0)),
        (at(0, 0), 0)
    );
}

/// A small generator of its own: the same tables on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn text(&mut self) -> String {
        const PIECES: [&str; 20] = [
            "a", "b", " ", "|", "\\", "`", "*", "_", "[", "]", "(", ")", "<br>", "\n", "#", "-",
            ">", ":", "é", "<",
        ];
        (0..self.below(7))
            .map(|_| PIECES.get(self.below(PIECES.len())).copied().unwrap_or("a"))
            .collect::<String>()
            .trim_matches([' ', '\t'])
            .to_string()
    }
}

/// A cell that reads as typed: `<br>` typed out is the line break it stands for.
fn as_read(text: &str) -> String {
    let edited = Table::parse("| a |\n|---|").and_then(|table| table.with_cell(at(0, 0), text));
    edited.map_or_else(|| "refused".to_string(), |table| table.cell(at(0, 0)))
}

#[test]
fn random_edits_change_only_what_they_say() {
    let sources = [
        ALIGNED,
        "a|b|c\n-|:-:|-\n1|2|3\n4|5\n6|7|8|9",
        "| h |\n|---|\n| 1 |\n| 2 |",
        "  a | b\n  --|--\n  1 | 2",
    ];
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    for _ in 0..300 {
        let mut table = table(
            sources
                .get(random.below(sources.len()))
                .copied()
                .unwrap_or(ALIGNED),
        );
        for _ in 0..8 {
            let mut expected = cells(&table);
            let row = random.below(table.rows());
            let column = random.below(table.columns());
            let (step, edited) = match random.below(5) {
                0 => {
                    let text = random.text();
                    if let Some(cell) = expected.get_mut(row).and_then(|row| row.get_mut(column)) {
                        // What `<br>` and backslashes make of the text is checked above; here the
                        // other cells are what matters.
                        *cell = as_read(&text);
                    }
                    (
                        format!("set {row},{column} {text:?}"),
                        table.with_cell(at(row, column), &text),
                    )
                }
                1 => {
                    let new = 1 + random.below(table.rows());
                    expected.insert(new, vec![String::new(); table.columns()]);
                    (format!("row at {new}"), table.with_row(new))
                }
                2 if row > 0 => {
                    expected.remove(row);
                    (format!("delete row {row}"), table.without_row(row))
                }
                3 if table.columns() < 6 => {
                    for cells in &mut expected {
                        cells.insert(column, String::new());
                    }
                    (format!("column at {column}"), table.with_column(column))
                }
                4 if table.columns() > 1 => {
                    for cells in &mut expected {
                        cells.remove(column);
                    }
                    (
                        format!("delete column {column}"),
                        table.without_column(column),
                    )
                }
                _ => continue,
            };
            let before = table.text();
            let Some(edited) = edited else {
                assert_eq!(None::<()>, Some(()), "{step} refused on {before:?}");
                return;
            };
            assert_eq!(cells(&edited), expected, "{step} on {before:?}");
            assert_eq!(
                Table::parse(&edited.text()).map(|read| cells(&read)),
                Some(expected),
                "{step} on {before:?} wrote {:?}",
                edited.text()
            );
            table = edited;
        }
    }
}

#[test]
fn a_column_deleted_leaves_hidden_cells_hidden() {
    let long = table("| a | b |\n|---|---|\n| một | hai | bí mật |");
    assert_edit(long.without_column(0), "| b |\n|---|\n| hai | bí mật |");
    assert_edit(long.without_column(1), "| a |\n|---|\n| một | bí mật |");
}

#[test]
fn outer_pipes_are_added_only_around_the_row_that_needs_them() {
    assert_edit(
        table("đầu | hai\n--|--\n1 | 2\n3 | 4").with_cell(at(1, 0), "# x"),
        "đầu | hai\n--|--\n|# x | 2|\n3 | 4",
    );
}

#[test]
fn the_shown_text_of_a_heavily_formatted_cell_maps_in_one_pass() {
    const REPEATS: usize = 50_000;
    let source = "*a* ".repeat(REPEATS);
    MAPPING_STEPS.set(0);
    let cell = ShownCell::new(source.trim_end());
    let steps = MAPPING_STEPS.get();

    assert_eq!(cell.text.as_ref(), "a ".repeat(REPEATS).trim_end());
    assert_eq!(cell.marks.len(), REPEATS);
    let last = cell.marks.last().map(|(range, _)| range.clone());
    assert_eq!(last, Some(2 * REPEATS - 2..2 * REPEATS - 1));
    assert_eq!(
        ShownCell::source_offset(&cell.hidden, 2 * REPEATS - 2),
        4 * REPEATS - 3
    );
    // A search for each end of each construct, not a walk over the markers before it. None counted
    // at all means the offsets are mapped by something that is not counted.
    assert!((REPEATS..=64 * REPEATS).contains(&steps), "{steps} steps");
}
