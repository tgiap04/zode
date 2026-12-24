//! Moving rows and columns, the filter, the delimiter picker and the counts.

use super::*;

impl Preview {
    /// The values of one column, top to bottom, as the rows are shown.
    pub(super) fn shown(&mut self, column: usize) -> Vec<String> {
        self.view.read_with(&self.cx, |view, _| {
            (0..view.engine.d2d_mapping().visible_row_count())
                .map(|row| view.cell_value(at(row, column)).to_string())
                .collect()
        })
    }

    pub(super) fn filter(&mut self, text: &str) {
        self.click("csv-filter");
        self.keys("secondary-a backspace");
        if !text.is_empty() {
            self.input(text);
        }
    }

    fn pick_delimiter(&mut self, delimiter: Option<Delimiter>) {
        self.now(|view, window, cx| view.pick_delimiter(delimiter, window, cx));
        settle(&mut self.cx);
    }

    pub(super) fn counts(&mut self) -> String {
        self.view.read_with(&self.cx, |view, _| view.count_label())
    }
}

#[gpui::test]
async fn copy_takes_the_selected_cell_or_the_text_of_the_open_one(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    assert_eq!(preview.copied().as_deref(), Some("ann"));

    preview.keys("enter");
    preview.input("typed");
    preview.keys("secondary-a");
    assert_eq!(preview.copied().as_deref(), Some("typed"));
    assert!(preview.on_screen("csv-cell-editor"), "still editing");
}

const QUOTED: &str = "name,note,age\n\"Lee, A\",\"say \"\"hi\"\"\",30\nbob\n\"cat\nb\",x,\"4\"\n";

#[gpui::test]
async fn moving_a_column_rewrites_every_record_and_one_undo_puts_it_back(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", QUOTED, cx).await;
    preview.click("csv-cell-0-0");

    preview.keys("alt-shift-right");

    assert_eq!(
        preview.text(),
        "note,name,age\n\"say \"\"hi\"\"\",\"Lee, A\",30\n,bob\nx,\"cat\nb\",\"4\"\n"
    );
    assert_eq!(preview.copied().as_deref(), Some("Lee, A"), "it follows");

    preview.keys("secondary-z");
    assert_eq!(preview.text(), QUOTED);
}

#[gpui::test]
async fn moving_a_column_left_is_the_same_swap_the_other_way(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b,c\n1,2,3\n", cx).await;
    preview.click("csv-cell-0-2");

    preview.keys("alt-shift-left");
    preview.keys("alt-shift-left");

    assert_eq!(preview.text(), "c,a,b\n3,1,2\n");
    assert_eq!(preview.copied().as_deref(), Some("3"));
}

#[gpui::test]
async fn a_column_does_not_move_past_the_edges(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("alt-shift-left");
    preview.click("csv-cell-0-1");
    preview.keys("alt-shift-right");

    assert_eq!(preview.text(), PEOPLE);
    assert!(!preview.is_dirty());
    assert_eq!(preview.notification_count(), 0);

    preview.keys("alt-shift-left");
    assert_eq!(
        preview.text(),
        "age,name\n30,ann\n41,bob\n",
        "inwards it moves"
    );
}

#[gpui::test]
async fn a_tab_file_keeps_the_empty_field_a_move_leaves_at_the_end(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.tsv", "a\tb\n\ty\n", cx).await;
    preview.click("csv-cell-0-0");

    preview.keys("alt-shift-right");

    assert_eq!(preview.text(), "b\ta\ny\t\"\"\n");
}

#[gpui::test]
async fn moving_a_row_swaps_it_with_its_neighbour_and_one_undo_puts_it_back(
    cx: &mut TestAppContext,
) {
    let content = "name,note\nann,\"a\nb\"\nbob,\"x, y\"\ncat,z";
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.click("csv-cell-2-0");

    preview.keys("alt-shift-up");

    assert_eq!(
        preview.text(),
        "name,note\nann,\"a\nb\"\ncat,z\nbob,\"x, y\""
    );
    assert_eq!(preview.copied().as_deref(), Some("cat"), "it follows");
    preview.keys("secondary-z");
    assert_eq!(preview.text(), content);

    preview.click("csv-cell-0-1");
    preview.keys("alt-shift-down");
    assert_eq!(
        preview.text(),
        "name,note\nbob,\"x, y\"\nann,\"a\nb\"\ncat,z"
    );
}

#[gpui::test]
async fn a_row_does_not_move_past_the_edges_or_into_the_header(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("alt-shift-up");
    preview.click("csv-cell-1-0");
    preview.keys("alt-shift-down");
    preview.click("csv-header-0");
    preview.keys("alt-shift-down");

    assert_eq!(preview.text(), PEOPLE);
    assert!(!preview.is_dirty());
    assert_eq!(preview.notification_count(), 0);

    preview.click("csv-cell-1-0");
    preview.keys("alt-shift-up");
    assert_eq!(preview.text(), "name,age\nbob,41\nann,30\n");
}

#[gpui::test]
async fn rows_do_not_move_while_the_table_is_sorted(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-sort-0");
    preview.click("csv-cell-0-0");

    preview.keys("alt-shift-down");

    assert_eq!(preview.text(), PEOPLE);
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn the_sort_stays_on_a_moved_column_and_is_dropped_when_undo_moves_it_back(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-sort-1");
    preview.click("csv-cell-0-1");

    preview.keys("alt-shift-left");
    assert_eq!(preview.sorted_column(), Some(0));

    preview.keys("secondary-z");
    assert_eq!(preview.text(), PEOPLE);
    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn the_menu_moves_rows_and_columns(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    // Insert above, insert below, move down, delete.
    preview.right_click("csv-cell-0-0");
    preview.keys("home down down enter");
    assert_eq!(preview.text(), "name,age\nbob,41\nann,30\n");

    // Two row entries, then move right, insert left, insert right, delete.
    preview.right_click("csv-header-0");
    preview.keys("end up up up enter");
    assert_eq!(preview.text(), "age,name\n41,bob\n30,ann\n");
}

#[gpui::test]
async fn a_column_after_an_unclosed_quote_is_not_moved(cx: &mut TestAppContext) {
    let content = "a,b\n1,\"oops\n";
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.click("csv-header-0");
    preview.keys("alt-shift-right");

    assert_eq!(preview.text(), content);
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn sorting_reads_numbers_as_numbers(cx: &mut TestAppContext) {
    // The two long numbers differ only past what a floating point number holds.
    let content = "n\n10\nb\n2\n\n-3\n\"\"\nitem10\nitem2\n1.5\n\
        1234567890123456790\n1234567890123456789\nnan\ninf\n-0\n";
    let mut preview = open_preview("numbers.csv", content, cx).await;
    let mut expected = [
        "",
        "-3",
        "-0",
        "1.5",
        "2",
        "10",
        "1234567890123456789",
        "1234567890123456790",
        "b",
        "inf",
        "item2",
        "item10",
        "nan",
    ];

    preview.click("csv-sort-0");
    assert_eq!(preview.shown(0), expected);

    preview.click("csv-sort-0");
    expected.reverse();
    assert_eq!(preview.shown(0), expected, "descending");
}

const TOWNS: &str = "name,town\nAnn,Huế\nbob,Hanoi\nCat,HUẾ\ndan,Vinh\n";

#[gpui::test]
async fn the_filter_keeps_rows_with_a_cell_that_contains_the_text(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;

    preview.filter("huế");
    assert_eq!(preview.shown(0), ["Ann", "Cat"]);
    assert_eq!(preview.counts(), "2 of 4 rows · 2 columns");

    preview.filter("AN");
    assert_eq!(preview.shown(0), ["Ann", "bob", "dan"]);

    preview.filter("nothing like it");
    assert!(preview.shown(0).is_empty());

    preview.filter("");
    assert_eq!(preview.shown(0).len(), 4);
    assert_eq!(preview.text(), TOWNS, "typing in the field writes nothing");
}

#[gpui::test]
async fn edits_and_row_actions_reach_the_right_record_while_filtered(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");

    preview.click("csv-cell-1-0");
    preview.keys("enter");
    preview.input("Cara");
    preview.keys("enter");
    assert_eq!(
        preview.text(),
        "name,town\nAnn,Huế\nbob,Hanoi\nCara,HUẾ\ndan,Vinh\n"
    );

    preview.click("csv-cell-1-0");
    preview.keys("delete");
    assert_eq!(
        preview.text(),
        "name,town\nAnn,Huế\nbob,Hanoi\n,HUẾ\ndan,Vinh\n"
    );

    preview.right_click("csv-cell-1-0");
    preview.keys("home down enter");
    assert_eq!(
        preview.text(),
        "name,town\nAnn,Huế\nbob,Hanoi\n,HUẾ\n,\ndan,Vinh\n"
    );
}

#[gpui::test]
async fn deleting_a_row_while_filtered_deletes_that_row(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");

    preview.right_click("csv-row-1");
    preview.keys("end enter");

    assert_eq!(preview.text(), "name,town\nAnn,Huế\nbob,Hanoi\ndan,Vinh\n");
}

#[gpui::test]
async fn a_row_moved_while_filtered_passes_the_row_shown_above_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");
    preview.click("csv-cell-1-0");

    preview.keys("alt-shift-up");

    assert_eq!(
        preview.text(),
        "name,town\nCat,HUẾ\nAnn,Huế\nbob,Hanoi\ndan,Vinh\n"
    );
    assert_eq!(preview.copied().as_deref(), Some("Cat"));
}

#[gpui::test]
async fn a_selection_the_filter_hides_is_dropped_not_moved_to_the_header(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.click("csv-cell-1-0");

    preview.filter("huế");
    preview.now(|view, window, cx| view.clear_selected_cell(window, cx));
    settle(&mut preview.cx);

    assert_eq!(preview.text(), TOWNS);
}

#[gpui::test]
async fn the_row_being_edited_stays_shown_when_it_stops_matching(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nxx,1\nyy,2\n", cx).await;
    preview.filter("x");
    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("9");

    preview.type_elsewhere(4..6, "zz");

    assert!(preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.shown(0), ["zz"]);
}

#[gpui::test]
async fn escape_in_the_filter_clears_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");
    assert_eq!(preview.shown(0).len(), 2);

    preview.keys("escape");

    assert_eq!(preview.shown(0).len(), 4);
}

#[gpui::test]
async fn the_filter_has_the_keys_until_it_is_left(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.click("csv-cell-0-0");
    preview.filter("an");

    preview.keys("alt-shift-right alt-shift-down delete");
    assert_eq!(preview.text(), TOWNS, "none of these reach the table");

    preview.keys("enter down");
    assert_eq!(
        preview.copied().as_deref(),
        Some("bob"),
        "back in the table"
    );

    preview.filter("");
    preview.keys("escape down");
    assert_eq!(preview.copied().as_deref(), Some("Cat"), "and by Escape");
}

#[gpui::test]
async fn a_picked_delimiter_splits_the_file_and_is_what_edits_are_written_with(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", "a|b,c\n1|2,3\n", cx).await;
    assert_eq!(preview.column_count(), 2);

    preview.pick_delimiter(Some(Delimiter::Pipe));
    assert_eq!(preview.column_count(), 2);
    preview.click("csv-cell-0-1");
    assert_eq!(preview.copied().as_deref(), Some("2,3"));
    preview.keys("enter");
    preview.input("4|5");
    preview.keys("enter");
    assert_eq!(preview.text(), "a|b,c\n1|\"4|5\"\n");

    preview.pick_delimiter(Some(Delimiter::Semicolon));
    assert_eq!(preview.column_count(), 1);

    preview.pick_delimiter(None);
    preview.click("csv-cell-0-0");
    assert_eq!(preview.copied().as_deref(), Some("1|\"4|5\""));
}

#[gpui::test]
async fn the_delimiter_is_picked_from_the_footer(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b;c\n", cx).await;
    assert_eq!(preview.column_count(), 2);

    preview.click("csv-delimiter");
    preview.click("MENU_ITEM-Semicolon");

    preview.click("csv-header-0");
    assert_eq!(preview.copied().as_deref(), Some("a,b"));
}

#[gpui::test]
async fn the_footer_counts_rows_and_columns(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    assert!(preview.on_screen("csv-footer"));
    assert_eq!(preview.counts(), "2 rows · 2 columns");

    preview.type_elsewhere(0..PEOPLE.len(), "only\none\n");

    assert_eq!(preview.counts(), "1 row · 1 column");
}
