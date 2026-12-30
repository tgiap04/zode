//! Random edits of a table where most rows read alike. What should come of each one is worked
//! out here, from a list of rows that carry an identity and a splitter of its own, so that a
//! write into the wrong one of two identical rows shows.

use super::*;

const TYPED: [&str; 6] = ["T", "", "a,b", "l\nm", " p", "say \"x;y\""];

/// Few different rows, so that identical ones are the rule, with some that hold the same values
/// quoted otherwise.
const ROWS: [&str; 14] = [
    "x,1,2",
    "x,1,2",
    "x,1,2",
    "x,\"1\",2",
    "y,",
    "y,",
    "\"y\",",
    "y",
    "y",
    ",,",
    "\"m\nn\",1,",
    "\"m\nn\",1,",
    "\"q,\"\"r\",\"\",\"5\"",
    "x,1",
];

#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: usize,
    text: String,
}

#[derive(Clone, Debug)]
struct Sheet {
    byte_order_mark: bool,
    rows: Vec<Row>,
    ends_with_newline: bool,
}

/// The values of one row.
fn values_of(row: &str) -> Vec<String> {
    let mut values = vec![String::new()];
    let mut in_quotes = false;
    let mut characters = row.chars().peekable();
    while let Some(character) = characters.next() {
        let value = values.last_mut().expect("there is always one");
        match character {
            '"' if in_quotes && characters.next_if_eq(&'"').is_some() => value.push('"'),
            '"' if in_quotes || value.is_empty() => in_quotes = !in_quotes,
            ',' if !in_quotes => values.push(String::new()),
            _ => value.push(character),
        }
    }
    values
}

/// The rows of a text: a line ending inside quotes is not the end of one.
fn rows_of(text: &str) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut in_quotes = false;
    for character in text.trim_start_matches('\u{feff}').chars() {
        in_quotes ^= character == '"';
        if character == '\n' && !in_quotes {
            rows.push(String::new());
        } else if let Some(row) = rows.last_mut() {
            row.push(character);
        }
    }
    if rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

impl Sheet {
    fn random(random: &mut Random, next_id: &mut usize) -> Self {
        let mut rows = vec![new_row("id,b,c", next_id)];
        for _ in 0..4 + random.below(4) {
            rows.push(new_row(random_text(random), next_id));
        }
        Self {
            byte_order_mark: random.below(5) == 0,
            rows,
            ends_with_newline: random.below(2) == 0,
        }
    }

    fn text(&self) -> String {
        let rows = self.rows.iter().map(|row| row.text.as_str());
        let mut text = rows.collect::<Vec<_>>().join("\n");
        if self.byte_order_mark {
            text.insert(0, '\u{feff}');
        }
        if self.ends_with_newline {
            text.push('\n');
        }
        text
    }

    fn range(&self, index: usize) -> std::ops::Range<usize> {
        let mark = if self.byte_order_mark { 3 } else { 0 };
        let before = self.rows[..index].iter().map(|row| row.text.len() + 1);
        let start = mark + before.sum::<usize>();
        start..start + self.rows[index].text.len()
    }

    fn position(&self, id: usize) -> Option<usize> {
        self.rows.iter().position(|row| row.id == id)
    }

    fn values(&self) -> Vec<Vec<String>> {
        self.rows.iter().map(|row| values_of(&row.text)).collect()
    }

    fn width(&self) -> usize {
        self.values().iter().map(Vec::len).max().unwrap_or(0)
    }

    /// A change of the kind another writer makes, near the row `id`: what it does to the text.
    fn change(
        &mut self,
        random: &mut Random,
        id: usize,
        next_id: &mut usize,
    ) -> (std::ops::Range<usize>, String) {
        let index = match self.position(id) {
            Some(index) if random.below(4) > 0 => index,
            _ => random.below(self.rows.len()),
        };
        let range = self.range(index);
        let (start, end) = (range.start, range.end);
        let is_last = index + 1 == self.rows.len();
        let text = random_text(random);
        match random.below(8) {
            0 => {
                self.rows.insert(index, new_row(text, next_id));
                (start..start, format!("{text}\n"))
            }
            1 => {
                self.rows.insert(index + 1, new_row(text, next_id));
                (end..end, format!("\n{text}"))
            }
            2 if self.rows.len() > 2 && (!is_last || self.ends_with_newline) => {
                self.rows.remove(index);
                (start..end + 1, String::new())
            }
            3 if self.rows.len() > 2 && index > 0 => {
                self.rows.remove(index);
                (start - 1..end, String::new())
            }
            4 => {
                // The same text again cannot be told from no change at all.
                if self.rows[index].text != text {
                    self.rows[index] = new_row(text, next_id);
                }
                (range, text.to_string())
            }
            5 => {
                self.rows[index].text.push_str(",w");
                (end..end, ",w".to_string())
            }
            6 => {
                self.rows[index].text.insert_str(0, "k,");
                (start..start, "k,".to_string())
            }
            _ => {
                // Another value in a cell that is not empty, the row staying as long.
                self.rows[index].text.insert(0, 'k');
                if self.rows[index].text.starts_with("k\"") {
                    self.rows[index].text.remove(0);
                    return (start..start, String::new());
                }
                (start..start, "k".to_string())
            }
        }
    }
}

fn new_row(text: &str, next_id: &mut usize) -> Row {
    *next_id += 1;
    Row {
        id: *next_id,
        text: text.to_string(),
    }
}

fn random_text(random: &mut Random) -> &'static str {
    ROWS[random.below(ROWS.len())]
}

/// Where a cell is once `operation` was done at row `at_row` and column `at_column`.
fn cell_after(
    operation: TableOperation,
    (at_row, at_column): (usize, usize),
    (row, column): (usize, usize),
) -> Option<(usize, usize)> {
    match operation {
        TableOperation::InsertRowAbove if row >= at_row => Some((row + 1, column)),
        TableOperation::InsertRowBelow if row > at_row => Some((row + 1, column)),
        TableOperation::DeleteRow if row == at_row => None,
        TableOperation::DeleteRow if row > at_row => Some((row - 1, column)),
        TableOperation::InsertColumnLeft if column >= at_column => Some((row, column + 1)),
        TableOperation::InsertColumnRight if column > at_column => Some((row, column + 1)),
        TableOperation::DeleteColumn if column == at_column => None,
        TableOperation::DeleteColumn if column > at_column => Some((row, column - 1)),
        _ => Some((row, column)),
    }
}

/// The values once `operation` was done at row `row` and column `column`.
fn values_after(
    operation: TableOperation,
    (row, column): (usize, usize),
    mut values: Vec<Vec<String>>,
) -> Vec<Vec<String>> {
    let width = values.iter().map(Vec::len).max().unwrap_or(0);
    let blank = vec![String::new(); width];
    match operation {
        TableOperation::InsertRowAbove => values.insert(row, blank),
        TableOperation::InsertRowBelow => values.insert(row + 1, blank),
        TableOperation::DeleteRow => {
            values.remove(row);
        }
        _ => {
            for row in values.iter_mut().filter(|row| row.len() > column) {
                match operation {
                    TableOperation::InsertColumnLeft => row.insert(column, String::new()),
                    TableOperation::InsertColumnRight => row.insert(column + 1, String::new()),
                    _ => {
                        row.remove(column);
                    }
                }
                if row.is_empty() {
                    row.push(String::new());
                }
            }
        }
    }
    values
}

/// The table, the sheet it should be showing, and the sheets that undo goes back through.
struct Run {
    preview: Preview,
    sheet: Sheet,
    history: Vec<Sheet>,
    next_id: usize,
    log: String,
}

impl Run {
    fn reset(&mut self, random: &mut Random) {
        self.sheet = Sheet::random(random, &mut self.next_id);
        self.history.clear();
        self.preview.now(|view, window, cx| {
            view.cancel_edit(window, cx);
            view.selected = None;
            view.engine.applied_sorting = None;
        });
        self.preview.replace_text(&self.sheet.text());
        self.end_undo_step();
    }

    /// Keeps what comes next from being undone together with what came before.
    fn end_undo_step(&mut self) {
        let editor = self.preview.editor.clone();
        editor.update(&mut self.preview.cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            buffer.update(cx, |buffer, _| {
                buffer.finalize_last_transaction();
            });
        });
    }

    fn change_outside(&mut self, random: &mut Random, near: usize) {
        self.history.push(self.sheet.clone());
        let (range, text) = self.sheet.change(random, near, &mut self.next_id);
        self.log.push_str(&format!(" | outside {range:?} {text:?}"));
        if range.is_empty() && text.is_empty() {
            self.history.pop();
            return;
        }
        self.preview.type_elsewhere_unparsed(range, &text);
        self.end_undo_step();
        assert_eq!(self.preview.text(), self.sheet.text(), "{}", self.log);
    }

    /// Takes over what the table wrote, once it is known to be right. `ids` are those of the
    /// rows that are there now.
    fn wrote(&mut self, ids: Vec<usize>) {
        let rows = rows_of(&self.preview.text());
        assert_eq!(rows.len(), ids.len(), "{}", self.log);
        let written = ids
            .into_iter()
            .zip(rows)
            .map(|(id, text)| Row { id, text })
            .collect();
        let before = std::mem::replace(&mut self.sheet.rows, written);
        self.history.push(Sheet {
            rows: before,
            ..self.sheet.clone()
        });
        assert_eq!(self.preview.text(), self.sheet.text(), "{}", self.log);
    }

    /// Checks that the text is the sheet with `value` in one cell, and every other row as it was.
    fn wrote_cell(&mut self, index: usize, column: usize, value: &str) {
        let rows = rows_of(&self.preview.text());
        let mut expected = self.sheet.values()[index].clone();
        expected.resize(expected.len().max(column + 1), String::new());
        expected[column] = value.to_string();
        assert_eq!(rows.len(), self.sheet.rows.len(), "{}", self.log);
        for (position, (row, before)) in rows.iter().zip(&self.sheet.rows).enumerate() {
            if position == index {
                assert_eq!(values_of(row), expected, "{}", self.log);
            } else {
                assert_eq!(row, &before.text, "row {position}: {}", self.log);
            }
        }
        self.wrote(self.sheet.rows.iter().map(|row| row.id).collect());
    }

    /// Does `operation`, aimed at where the sheet has row `id` or refused, and checks it.
    fn check_operation(&mut self, operation: TableOperation, id: usize, column: usize) {
        let index = self
            .sheet
            .position(id)
            .unwrap_or_else(|| panic!("the row is gone: {}", self.log));
        let rows = rows_of(&self.preview.text());
        let found = rows.iter().map(|row| values_of(row)).collect::<Vec<_>>();
        let expected = values_after(operation, (index, column), self.sheet.values());
        assert_eq!(found, expected, "{}", self.log);

        let mut ids = self.sheet.rows.iter().map(|row| row.id).collect::<Vec<_>>();
        self.next_id += 1;
        match operation {
            TableOperation::InsertRowAbove => ids.insert(index, self.next_id),
            TableOperation::InsertRowBelow => ids.insert(index + 1, self.next_id),
            TableOperation::DeleteRow => {
                ids.remove(index);
            }
            _ => {}
        }
        self.wrote(ids);
    }

    fn undo(&mut self) {
        self.preview.now(|view, window, cx| view.undo(window, cx));
        if let Some(before) = self.history.pop() {
            self.sheet = before;
        }
        assert_eq!(self.preview.text(), self.sheet.text(), "undo: {}", self.log);
    }

    fn header(&self) -> String {
        self.sheet.rows[0].text.clone()
    }
}

fn random_operation(random: &mut Random, index: usize, width: usize) -> TableOperation {
    match random.below(6) {
        0 => TableOperation::InsertRowAbove,
        1 => TableOperation::InsertRowBelow,
        2 if index > 0 => TableOperation::DeleteRow,
        3 if width > 1 => TableOperation::DeleteColumn,
        4 => TableOperation::InsertColumnRight,
        _ => TableOperation::InsertColumnLeft,
    }
}

#[derive(Default, Debug)]
struct Tally {
    typed: usize,
    not_opened: usize,
    cleared: usize,
    nothing_cleared: usize,
    operated: usize,
    refused: usize,
    undone: usize,
}

/// Opens the cell, which another writer may have changed since the table last showed it, types
/// into it, and leaves it, which another writer may have changed again by then.
fn type_into_a_cell(
    run: &mut Run,
    random: &mut Random,
    (index, column): (usize, usize),
    tally: &mut Tally,
) {
    let seen = run.sheet.rows[index].clone();
    let header = run.header();
    let row = run
        .preview
        .now(|view, _, _| view.display_row_of_record(index));
    let mut changed = false;
    if random.below(3) == 0 {
        run.change_outside(random, seen.id);
        changed = true;
    }

    let value = TYPED[random.below(TYPED.len())];
    run.log
        .push_str(&format!(" | type {value:?} in {index}, {column}"));
    let opened = run.preview.now(|view, window, cx| {
        view.start_editing(CellPosition::new(row, AnyColumn(column)), window, cx);
        let editor = view.cell_editor.as_ref()?.editor.clone();
        editor.update(cx, |editor, cx| editor.set_text(value, window, cx));
        let open = view.cell_editor.as_ref()?;
        Some(open.changed_value(cx).is_some())
    });
    settle(&mut run.preview.cx);
    let Some(is_new_value) = opened else {
        assert!(changed, "not opened: {}", run.log);
        assert!(run.preview.told(), "not a word: {}", run.log);
        assert_eq!(run.preview.text(), run.sheet.text(), "{}", run.log);
        tally.not_opened += 1;
        return;
    };

    if random.below(3) == 0 {
        run.change_outside(random, seen.id);
        changed = true;
        if random.below(2) == 0 {
            settle(&mut run.preview.cx);
        }
    }
    run.preview.now(|view, window, cx| {
        view.commit_edit(window, cx);
    });
    settle(&mut run.preview.cx);
    let told = run.preview.told();
    if run.preview.text() == run.sheet.text() {
        assert!(told || !is_new_value, "dropped quietly: {}", run.log);
        assert!(changed || !told, "refused for no reason: {}", run.log);
        tally.refused += 1;
        return;
    }

    let position = run.sheet.position(seen.id);
    let position = position.unwrap_or_else(|| panic!("the row is gone: {}", run.log));
    assert_eq!(run.sheet.rows[position], seen, "{}", run.log);
    assert_eq!(run.header(), header, "{}", run.log);
    run.wrote_cell(position, column, value);
    tally.typed += 1;
}

/// Selects the cell, lets something happen to the table that it is shown or not, and presses
/// Backspace.
fn clear_a_cell_selected_before(
    run: &mut Run,
    random: &mut Random,
    (index, column): (usize, usize),
    tally: &mut Tally,
) {
    let seen = run.sheet.rows[index].clone();
    let mut column = column;
    let mut place = Some(seen.id);
    let mut header = run.header();
    let mut may_refuse = false;
    run.log.push_str(&format!(" | select {index}, {column}"));
    run.preview.now(|view, window, cx| {
        let row = view.display_row_of_record(index);
        view.select_cell(CellPosition::new(row, AnyColumn(column)), window, cx);
    });

    let mut is_shown = true;
    match random.below(4) {
        0 => {
            run.change_outside(random, seen.id);
            may_refuse = true;
            is_shown = random.below(2) == 0;
        }
        1 if !run.history.is_empty() => {
            run.log.push_str(" | undo");
            run.undo();
            tally.undone += 1;
            may_refuse = true;
        }
        2 => {
            let at_row = random.below(run.sheet.rows.len());
            let at_column = random.below(run.sheet.width());
            let operation = random_operation(random, at_row, run.sheet.width());
            run.log
                .push_str(&format!(" | {operation:?} at {at_row}, {at_column}"));
            run.preview.now(|view, window, cx| {
                let target = view.record_target(at_row).expect("the row is there");
                view.perform(operation, &target, Some(AnyColumn(at_column)), window, cx);
            });
            if run.preview.text() != run.sheet.text() {
                let id = run.sheet.rows[at_row].id;
                run.check_operation(operation, id, at_column);
                let moved = cell_after(operation, (at_row, at_column), (index, column));
                place = moved.map(|_| seen.id);
                column = moved.map_or(column, |(_, column)| column);
                header = run.header();
            }
            assert!(!run.preview.told(), "refused for no reason: {}", run.log);
            is_shown = random.below(2) == 0;
        }
        _ => {}
    }
    if is_shown {
        settle(&mut run.preview.cx);
    }

    run.log.push_str(" | backspace");
    run.preview
        .now(|view, window, cx| view.clear_selected_cell(window, cx));
    settle(&mut run.preview.cx);
    let told = run.preview.told();
    let position = place.and_then(|id| run.sheet.position(id));
    if run.preview.text() == run.sheet.text() {
        assert!(may_refuse || !told, "refused for no reason: {}", run.log);
        let value = position.and_then(|row| run.sheet.values()[row].get(column).cloned());
        assert!(
            may_refuse || value.unwrap_or_default().is_empty(),
            "nothing cleared: {}",
            run.log
        );
        tally.nothing_cleared += 1;
        return;
    }

    let position =
        position.unwrap_or_else(|| panic!("a cell never selected was cleared: {}", run.log));
    assert_eq!(run.header(), header, "{}", run.log);
    if !is_shown && may_refuse {
        assert_eq!(run.sheet.rows[position], seen, "{}", run.log);
    }
    run.wrote_cell(position, column, "");
    tally.cleared += 1;
}

/// Opens the menu on the cell, lets another writer in or not, and picks an entry.
fn pick_from_the_menu(
    run: &mut Run,
    random: &mut Random,
    (index, column): (usize, usize),
    tally: &mut Tally,
) {
    let seen = run.sheet.rows[index].clone();
    let header = run.header();
    let operation = random_operation(random, index, run.sheet.width());
    run.log
        .push_str(&format!(" | menu {operation:?} on {index}, {column}"));
    let target = run
        .preview
        .now(|view, _, _| view.record_target(index))
        .expect("the row is there");
    let changed = random.below(2) == 0;
    if changed {
        run.change_outside(random, seen.id);
        if random.below(2) == 0 {
            settle(&mut run.preview.cx);
        }
    }

    run.preview.now(|view, window, cx| {
        view.perform(operation, &target, Some(AnyColumn(column)), window, cx)
    });
    settle(&mut run.preview.cx);
    let told = run.preview.told();
    if run.preview.text() == run.sheet.text() {
        assert!(told, "a choice dropped quietly: {}", run.log);
        assert!(changed, "refused for no reason: {}", run.log);
        tally.refused += 1;
        return;
    }

    let position = run.sheet.position(seen.id);
    let position = position.unwrap_or_else(|| panic!("the row is gone: {}", run.log));
    assert_eq!(run.sheet.rows[position], seen, "{}", run.log);
    let is_row_operation = matches!(
        operation,
        TableOperation::InsertRowAbove | TableOperation::InsertRowBelow | TableOperation::DeleteRow
    );
    assert!(is_row_operation || run.header() == header, "{}", run.log);
    run.check_operation(operation, seen.id, column);
    tally.operated += 1;
}

#[gpui::test]
async fn no_write_lands_on_another_of_many_identical_rows(cx: &mut TestAppContext) {
    let tally = edit_identical_rows(open_preview("random.csv", "id,b,c\n", cx).await);
    assert!(tally.not_opened >= 10, "too few of some: {tally:?}");
}

#[gpui::test]
async fn no_write_to_a_large_file_lands_on_another_of_many_identical_rows(cx: &mut TestAppContext) {
    let mut preview = open_preview("random.csv", "id,b,c\n", cx).await;
    preview.treat_as_large();
    let tally = edit_identical_rows(preview);
    assert_eq!(
        tally.not_opened, 0,
        "a cell opens on what is shown: {tally:?}"
    );
}

fn edit_identical_rows(preview: Preview) -> Tally {
    const SEEDS: u64 = 60;
    const STEPS: usize = 8;
    let mut run = Run {
        preview,
        sheet: Sheet {
            byte_order_mark: false,
            rows: Vec::new(),
            ends_with_newline: true,
        },
        history: Vec::new(),
        next_id: 0,
        log: String::new(),
    };
    let mut tally = Tally::default();

    for seed in 1..=SEEDS {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        run.reset(&mut random);
        for step in 0..STEPS {
            settle(&mut run.preview.cx);
            if run.sheet.rows.len() < 3 {
                break;
            }
            run.log = format!("seed {seed}, step {step}: {:?}", run.sheet.text());
            if random.below(4) == 0 {
                let column = random.below(run.sheet.width());
                run.log.push_str(&format!(" sorted by {column}"));
                run.preview.now(|view, _, _| {
                    view.engine.applied_sorting = Some(AppliedSorting {
                        col_idx: AnyColumn(column),
                        direction: SortDirection::Desc,
                    });
                    view.apply_sort();
                });
            }

            let cell = (
                random.below(run.sheet.rows.len()),
                random.below(run.sheet.width()),
            );
            match random.below(8) {
                0..=2 => type_into_a_cell(&mut run, &mut random, cell, &mut tally),
                3..=5 => clear_a_cell_selected_before(&mut run, &mut random, cell, &mut tally),
                6 => pick_from_the_menu(&mut run, &mut random, cell, &mut tally),
                _ if !run.history.is_empty() => {
                    run.undo();
                    tally.undone += 1;
                }
                _ => {}
            }
        }
    }

    let counts = [
        tally.typed,
        tally.cleared,
        tally.nothing_cleared,
        tally.operated,
        tally.refused,
        tally.undone,
    ];
    assert!(
        counts.iter().all(|count| *count >= 10),
        "too few of some: {tally:?}"
    );
    tally
}
