//! Moves asked for faster than the table shows them, past hidden rows, and taken back.

use text::{Anchor, ToOffset as _};

use super::*;

#[gpui::test]
async fn a_row_move_asked_for_before_the_last_one_is_shown_is_ignored(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name\none\ntwo\nthree\n", cx).await;
    preview.click("csv-cell-0-0");

    preview.now(|view, window, cx| {
        view.move_selected(TableOperation::MoveRowDown, window, cx);
        view.move_selected(TableOperation::MoveRowDown, window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), "name\ntwo\none\nthree\n");
    preview.keys("alt-shift-down");
    assert_eq!(preview.text(), "name\ntwo\nthree\none\n", "once shown");
}

#[gpui::test]
async fn a_column_move_asked_for_before_the_last_one_is_shown_is_ignored(cx: &mut TestAppContext) {
    let mut preview = open_preview("letters.csv", "a,b,c\n1,2,3\n", cx).await;
    preview.click("csv-cell-0-0");

    preview.now(|view, window, cx| {
        view.move_selected(TableOperation::MoveColumnRight, window, cx);
        view.move_selected(TableOperation::MoveColumnRight, window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), "b,a,c\n2,1,3\n");
}

/// The row for bob is hidden by the filter, between the two that are shown.
const HIDDEN_BETWEEN: &str = "name,town\nAnn,Huế\nbob,Hanoi\nCat,HUẾ\ndan,Vinh\n";

impl Preview {
    /// A place in the text that lasts for as long as the text around it is not replaced, as
    /// somebody's cursor would.
    fn place_after(&mut self, text_before: &str) -> Anchor {
        let offset = self.text().find(text_before).expect("in the text") + text_before.len();
        self.editor.read_with(&self.cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            buffer.read(cx).text_snapshot().anchor_after(offset)
        })
    }

    /// What follows `place` on its line, unless the text it was in has been replaced.
    fn line_from(&mut self, place: Anchor) -> Option<String> {
        self.editor.read_with(&self.cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            let snapshot = buffer.read(cx).text_snapshot();
            place.is_valid(&snapshot).then(|| {
                let rest = snapshot
                    .text_for_range(place.to_offset(&snapshot)..snapshot.len())
                    .collect::<String>();
                rest.lines().next().unwrap_or_default().to_string()
            })
        })
    }
}

#[gpui::test]
async fn a_row_moved_up_past_a_hidden_one_leaves_that_one_untouched(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", HIDDEN_BETWEEN, cx).await;
    preview.filter("huế");
    preview.click("csv-cell-1-0");
    let in_hidden_row = preview.place_after("bob,Ha");

    preview.keys("alt-shift-up");

    assert_eq!(
        preview.text(),
        "name,town\nCat,HUẾ\nAnn,Huế\nbob,Hanoi\ndan,Vinh\n"
    );
    assert_eq!(preview.line_from(in_hidden_row).as_deref(), Some("noi"));
    assert_eq!(preview.copied().as_deref(), Some("Cat"), "it follows");
    preview.keys("secondary-z");
    assert_eq!(preview.text(), HIDDEN_BETWEEN, "one step");
}

#[gpui::test]
async fn a_row_moved_down_past_a_hidden_one_leaves_that_one_untouched(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", HIDDEN_BETWEEN, cx).await;
    preview.filter("huế");
    preview.click("csv-cell-0-0");
    let in_hidden_row = preview.place_after("bob,Ha");

    preview.keys("alt-shift-down");

    assert_eq!(
        preview.text(),
        "name,town\nbob,Hanoi\nCat,HUẾ\nAnn,Huế\ndan,Vinh\n"
    );
    assert_eq!(preview.line_from(in_hidden_row).as_deref(), Some("noi"));
    assert_eq!(preview.copied().as_deref(), Some("Ann"), "it follows");
    preview.keys("secondary-z");
    assert_eq!(preview.text(), HIDDEN_BETWEEN, "one step");
}

#[gpui::test]
async fn moving_the_last_row_past_a_hidden_one_adds_no_final_newline(cx: &mut TestAppContext) {
    let content = "name,town\nAnn,Huế\nbob,Hanoi\n\nCat,HUẾ";
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.filter("huế");
    preview.click("csv-cell-1-0");

    preview.keys("alt-shift-up");

    assert_eq!(preview.text(), "name,town\nCat,HUẾ\n\nAnn,Huế\nbob,Hanoi");
    preview.keys("secondary-z");
    assert_eq!(preview.text(), content);
}

/// Moves the second column, which the table is sorted by, to the left and takes that back.
async fn undo_of_a_sorted_column_move(content: &'static str, cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("values.csv", content, cx).await;
    preview.click("csv-sort-1");
    preview.click("csv-cell-0-1");
    preview.keys("alt-shift-left");
    assert_eq!(preview.sorted_column(), Some(0));

    preview.keys("secondary-z");
    assert_eq!(preview.text(), content);
    preview
}

#[gpui::test]
async fn undoing_a_move_between_columns_of_one_name_clears_the_sort(cx: &mut TestAppContext) {
    let mut preview = undo_of_a_sorted_column_move("v,v\n2,a\n1,b\n", cx).await;

    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn undoing_a_move_between_unnamed_columns_clears_the_sort(cx: &mut TestAppContext) {
    let mut preview = undo_of_a_sorted_column_move(",,x\n2,a,0\n1,b,0\n", cx).await;

    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn redoing_a_move_between_columns_of_one_name_clears_the_sort(cx: &mut TestAppContext) {
    let mut preview = undo_of_a_sorted_column_move("v,v\n2,a\n1,b\n", cx).await;
    preview.click("csv-sort-0");

    preview.keys("secondary-shift-z");

    assert_eq!(preview.text(), "v,v\na,2\nb,1\n");
    assert_eq!(preview.sorted_column(), None);
}
