//! Which rows a filtered table shows once rows are added or edited.

use super::*;

const TOWNS: &str = "name,town\nAnn,Huế\nbob,Hanoi\nCat,HUẾ\ndan,Vinh\n";

impl Preview {
    pub(super) fn selection(&mut self) -> Option<CellPosition> {
        self.view.read_with(&self.cx, |view, _| view.selected)
    }
}

#[gpui::test]
async fn a_row_inserted_while_filtered_is_shown_and_selected(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");

    preview.right_click("csv-cell-0-1");
    preview.keys("home down enter");

    assert_eq!(
        preview.text(),
        "name,town\nAnn,Huế\n,\nbob,Hanoi\nCat,HUẾ\ndan,Vinh\n"
    );
    assert_eq!(preview.shown(0), ["Ann", "", "Cat"]);
    assert_eq!(preview.counts(), "3 of 5 rows · 2 columns");
    assert_eq!(preview.selection(), Some(at(1, 1)));

    // It stays while it is filled in, a cell at a time, and through what others change.
    preview.keys("left enter");
    preview.input("new");
    preview.keys("enter");
    preview.type_elsewhere(0..4, "who?");
    assert_eq!(preview.shown(0), ["Ann", "new", "Cat"]);

    preview.filter("huế");
    assert_eq!(preview.shown(0), ["Ann", "Cat"], "until the filter changes");
}

#[gpui::test]
async fn rows_inserted_above_from_a_row_number_are_shown_until_undone(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");

    preview.right_click("csv-row-1");
    preview.keys("home enter");

    assert_eq!(
        preview.text(),
        "name,town\nAnn,Huế\nbob,Hanoi\n,\nCat,HUẾ\ndan,Vinh\n"
    );
    assert_eq!(preview.shown(0), ["Ann", "", "Cat"]);
    assert_eq!(preview.selection(), Some(at(1, 0)));

    preview.right_click("csv-row-0");
    preview.keys("home enter");
    assert_eq!(preview.shown(0), ["", "Ann", "", "Cat"], "both of them");

    preview.keys("secondary-z secondary-z");
    assert_eq!(preview.text(), TOWNS);
    assert_eq!(preview.shown(0), ["Ann", "Cat"]);
}

const TOWNS_WITH_A_NEW_ROW: &str = "name,town\nAnn,Huế\n,\nbob,Hanoi\nCat,HUẾ\ndan,Vinh\n";

/// Filters the towns and inserts a row below the first one.
async fn with_a_row_inserted_while_filtered(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.filter("huế");
    preview.right_click("csv-cell-0-0");
    preview.keys("home down enter");
    assert_eq!(preview.text(), TOWNS_WITH_A_NEW_ROW);
    preview
}

#[gpui::test]
async fn a_row_inserted_while_filtered_is_shown_again_when_redone(cx: &mut TestAppContext) {
    let mut preview = with_a_row_inserted_while_filtered(cx).await;

    preview.keys("secondary-z");
    assert_eq!(preview.text(), TOWNS);
    assert_eq!(preview.shown(0), ["Ann", "Cat"]);
    preview.keys("secondary-shift-z");

    assert_eq!(preview.text(), TOWNS_WITH_A_NEW_ROW);
    assert_eq!(preview.shown(0), ["Ann", "", "Cat"]);
}

#[gpui::test]
async fn a_new_row_stays_shown_when_its_first_value_is_undone(cx: &mut TestAppContext) {
    let mut preview = open_preview("names.csv", "name\nann\nbob\n", cx).await;
    preview.filter("ann");
    preview.right_click("csv-cell-0-0");
    preview.keys("home down enter");
    preview.keys("enter");
    preview.input("x");
    preview.keys("enter");
    assert_eq!(preview.text(), "name\nann\n\"x\"\nbob\n");
    assert_eq!(preview.shown(0), ["ann", "x"]);

    preview.keys("secondary-z");

    assert_eq!(preview.text(), "name\nann\n\"\"\nbob\n");
    assert_eq!(preview.shown(0), ["ann", ""]);
    preview.keys("secondary-shift-z");
    assert_eq!(preview.text(), "name\nann\n\"x\"\nbob\n");
    assert_eq!(preview.shown(0), ["ann", "x"]);
}

#[gpui::test]
async fn a_new_row_stays_shown_when_a_later_column_is_undone(cx: &mut TestAppContext) {
    let mut preview = with_a_row_inserted_while_filtered(cx).await;
    preview.right_click("csv-cell-0-0");
    preview.keys("end up up enter");
    assert_eq!(
        preview.text(),
        ",name,town\n,Ann,Huế\n,,\n,bob,Hanoi\n,Cat,HUẾ\n,dan,Vinh\n"
    );
    assert_eq!(preview.shown(1), ["Ann", "", "Cat"]);

    preview.keys("secondary-z");

    assert_eq!(preview.text(), TOWNS_WITH_A_NEW_ROW);
    assert_eq!(preview.shown(0), ["Ann", "", "Cat"]);
}

/// Opens a cell of the only row shown and has that row stop matching from outside.
async fn editing_a_row_that_stopped_matching(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", "a,b\nxx,1\nyy,2\n", cx).await;
    preview.filter("x");
    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.type_elsewhere(4..6, "zz");
    assert_eq!(preview.shown(0), ["zz"], "kept for the edit");
    preview
}

#[gpui::test]
async fn a_row_kept_for_an_edit_is_hidden_when_the_edit_is_dropped(cx: &mut TestAppContext) {
    let mut preview = editing_a_row_that_stopped_matching(cx).await;

    preview.keys("escape");

    assert!(preview.shown(0).is_empty());
    assert_eq!(preview.counts(), "0 of 2 rows · 2 columns");
    assert_eq!(preview.selection(), None);
}

#[gpui::test]
async fn a_row_kept_for_an_edit_is_hidden_when_it_ends_unchanged(cx: &mut TestAppContext) {
    let mut preview = editing_a_row_that_stopped_matching(cx).await;

    preview.keys("enter");

    assert!(preview.shown(0).is_empty());
    assert_eq!(preview.selection(), None);
}

#[gpui::test]
async fn the_filter_looks_in_each_cell_of_the_text_as_it_is_now(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;

    preview.filter("nnh");
    assert!(preview.shown(0).is_empty(), "no match across two cells");

    preview.filter("huế");
    preview.type_elsewhere(10..13, "Zoë");
    preview.type_elsewhere(15..20, "Đà Lạt");
    assert_eq!(preview.shown(0), ["Cat"]);

    preview.filter("đà lạt");
    assert_eq!(preview.shown(0), ["Zoë"]);
}
