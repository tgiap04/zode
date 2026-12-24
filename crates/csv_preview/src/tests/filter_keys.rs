//! Keys pressed while the filter field has the focus: its query stays one line, and none of them
//! reaches the table.

use editor::actions::{DuplicateLineDown, DuplicateLineUp, DuplicateSelection, Newline};
use gpui::ClipboardItem;

use super::*;

const TOWNS: &str = "name,town\nAnn,Huế\nbob,Hanoi\nCat,HUẾ\ndan,Vinh\n";

impl Preview {
    fn query(&mut self) -> String {
        self.view
            .read_with(&self.cx, |view, cx| view.filter_editor.read(cx).text(cx))
    }
}

/// A table with a selected cell, and the focus in a filter that shows three of its rows.
async fn typing_a_filter(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", TOWNS, cx).await;
    preview.click("csv-cell-0-0");
    preview.filter("an");
    preview
}

fn assert_nothing_changed(preview: &mut Preview, after: &str) {
    assert_eq!(preview.query(), "an", "{after}");
    assert_eq!(preview.shown(0), ["Ann", "bob", "dan"], "{after}");
    assert_eq!(preview.text(), TOWNS, "{after}");
    assert_eq!(preview.selection(), Some(at(0, 0)), "{after}");
}

#[gpui::test]
async fn the_move_keys_in_the_filter_change_nothing(cx: &mut TestAppContext) {
    let mut preview = typing_a_filter(cx).await;

    for keystroke in [
        "alt-shift-up",
        "alt-shift-down",
        "alt-shift-left",
        "alt-shift-right",
    ] {
        preview.keys(keystroke);
        assert_nothing_changed(&mut preview, keystroke);
    }
}

/// Which keys these are differs between the keymaps.
#[gpui::test]
async fn duplicating_in_the_filter_does_nothing(cx: &mut TestAppContext) {
    let mut preview = typing_a_filter(cx).await;

    preview.cx.dispatch_action(DuplicateLineUp);
    preview.cx.dispatch_action(DuplicateLineDown);
    preview.cx.dispatch_action(DuplicateSelection);
    settle(&mut preview.cx);

    assert_nothing_changed(&mut preview, "duplicating");
}

#[gpui::test]
async fn no_line_break_gets_into_the_query(cx: &mut TestAppContext) {
    let mut preview = typing_a_filter(cx).await;

    preview.cx.dispatch_action(Newline);
    settle(&mut preview.cx);
    assert_nothing_changed(&mut preview, "a new line");

    preview
        .cx
        .write_to_clipboard(ClipboardItem::new_string("Ha\r\nnoi\n".to_string()));
    preview.keys("secondary-a secondary-v");

    assert_eq!(preview.query(), "Hanoi");
    assert_eq!(preview.shown(0), ["bob"]);

    preview.keys("secondary-z");
    assert_eq!(preview.query(), "an", "one step takes the paste back");
}
