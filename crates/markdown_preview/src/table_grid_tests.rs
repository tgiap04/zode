use std::{sync::Arc, time::Duration};

use gpui::{
    ClipboardItem, Image, ImageFormat, Modifiers, MouseButton, TestAppContext, VisualTestContext,
};
use language::Capability;
use project::{FakeFs, Fs as _};
use util::path;

use crate::block_editing_tests::{Harness, open_preview_of};
use crate::markdown_formatting::BlockTemplate;

const DOCUMENT: &str =
    "Above.\n\n| a | b |\n| --- | --- |\n| one | two |\n| three | four |\n\nBelow.\n";
const TABLE: &str = "| a | b |\n| --- | --- |\n| one | two |\n| three | four |";

/// The cell being edited and its text, when the open block is a grid.
pub(crate) fn cell(harness: &mut Harness) -> Option<((usize, usize), String)> {
    harness.preview.read_with(&harness.cx, |preview, cx| {
        let edit = preview.block_edit.as_ref()?;
        let position = edit.grid.as_ref()?.cell;
        Some((
            (position.row, position.column),
            edit.editor.read(cx).text(cx),
        ))
    })
}

#[track_caller]
pub(crate) fn assert_cell(harness: &mut Harness, row: usize, column: usize, text: &str) {
    assert_eq!(cell(harness), Some(((row, column), text.to_string())));
}

/// The source of the block that is open, whether as text or as a grid.
pub(crate) fn open_source(harness: &mut Harness) -> Option<String> {
    let text = harness.text();
    let range = harness.preview.read_with(&harness.cx, |preview, cx| {
        preview
            .block_edit
            .as_ref()
            .map(|edit| edit.source_range(cx))
    })?;
    text.get(range).map(str::to_string)
}

pub(crate) fn undo(harness: &mut Harness) {
    harness.press("secondary-z");
}

fn replace_cell(harness: &mut Harness, text: &str) {
    harness.press("secondary-a");
    harness.type_text(text);
}

pub(crate) fn click(harness: &mut Harness, selector: &'static str, button: MouseButton) -> bool {
    let Some(bounds) = harness.cx.debug_bounds(selector) else {
        return false;
    };
    harness
        .cx
        .simulate_mouse_down(bounds.center(), button, Modifiers::default());
    harness
        .cx
        .simulate_mouse_up(bounds.center(), button, Modifiers::default());
    harness.cx.run_until_parked();
    true
}

/// Picks `entry` from the menu of the cell drawn as `selector`.
pub(crate) fn menu(harness: &mut Harness, selector: &'static str, entry: &'static str) {
    assert!(click(harness, selector, MouseButton::Right), "{selector}");
    assert!(click(harness, entry, MouseButton::Left), "{entry}");
}

#[gpui::test]
async fn test_a_table_opens_as_a_grid_on_the_cell_that_was_asked_for(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");

    assert_cell(&mut harness, 1, 1, "two");
    assert_eq!(open_source(&mut harness).as_deref(), Some(TABLE));
    for selector in [
        "markdown-cell-0-0",
        "markdown-cell-0-1",
        "markdown-cell-1-0",
        "markdown-cell-1-1",
        "markdown-cell-2-0",
        "markdown-cell-2-1",
    ] {
        assert!(harness.cx.debug_bounds(selector).is_some(), "{selector}");
    }
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_a_click_moves_to_the_cell_it_landed_on(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");

    assert!(click(&mut harness, "markdown-cell-2-0", MouseButton::Left));
    assert_eq!(cell(&mut harness).map(|cell| cell.0), Some((2, 0)));
    harness.press("end");
    harness.type_text("!");
    assert_eq!(harness.text(), DOCUMENT.replace("three", "three!"));
}

#[gpui::test]
async fn test_typing_in_a_cell_rewrites_only_that_cell_as_one_step(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");

    replace_cell(&mut harness, "x");
    harness.cx.executor().advance_clock(Duration::from_secs(2));
    harness.type_text("y");
    let edited = DOCUMENT.replace("| two |", "| xy  |");
    assert_eq!(harness.text(), edited);
    assert_cell(&mut harness, 1, 1, "xy");

    undo(&mut harness);
    assert_eq!(harness.text(), DOCUMENT, "the cell is one step to undo");
    assert_cell(&mut harness, 1, 1, "two");
    harness.press("secondary-shift-z");
    assert_eq!(harness.text(), edited);
    assert_cell(&mut harness, 1, 1, "xy");
    undo(&mut harness);
    harness.press("escape");
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_each_cell_is_its_own_step_to_undo(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("one");

    replace_cell(&mut harness, "1");
    harness.press("tab");
    harness.type_text("2");
    let both = DOCUMENT.replace("| one | two |", "| 1   | 2   |");
    assert_eq!(harness.text(), both);
    undo(&mut harness);
    assert_eq!(harness.text(), DOCUMENT.replace("| one |", "| 1   |"));
    undo(&mut harness);
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_tab_and_shift_tab_move_through_the_cells(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("a |");

    assert_cell(&mut harness, 0, 0, "a");
    harness.press("tab");
    assert_cell(&mut harness, 0, 1, "b");
    harness.press("tab");
    assert_cell(&mut harness, 1, 0, "one");
    harness.press("shift-tab");
    assert_cell(&mut harness, 0, 1, "b");
    assert_eq!(harness.text(), DOCUMENT);
    // The whole cell is selected, to be typed over.
    harness.type_text("B");
    assert_eq!(harness.text(), DOCUMENT.replace("| b |", "| B |"));
}

#[gpui::test]
async fn test_tab_in_the_last_cell_adds_a_row(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("four");

    harness.press("tab");
    let added = DOCUMENT.replace("| four |\n", "| four |\n|   |   |\n");
    assert_eq!(harness.text(), added);
    assert_cell(&mut harness, 3, 0, "");
    harness.type_text("five");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| four |\n", "| four |\n| five |   |\n")
    );
    undo(&mut harness);
    assert_eq!(harness.text(), added);
    undo(&mut harness);
    assert_eq!(harness.text(), DOCUMENT);
    assert_eq!(cell(&mut harness).map(|cell| cell.0), Some((2, 0)));
}

#[gpui::test]
async fn test_shift_tab_in_the_first_cell_goes_to_the_block_above(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("a |");

    harness.press("shift-tab");
    assert_eq!(cell(&mut harness), None);
    assert_eq!(harness.block_text().as_deref(), Some("Above."));
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_enter_moves_down_and_leaves_below_the_last_row(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("b |");

    harness.press("enter");
    assert_cell(&mut harness, 1, 1, "two");
    harness.press("enter");
    assert_cell(&mut harness, 2, 1, "four");
    assert_eq!(harness.text(), DOCUMENT);
    harness.press("enter");
    assert_eq!(cell(&mut harness), None);
    assert_eq!(harness.block_text().as_deref(), Some(""));
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| four |\n", "| four |\n\n\n")
    );
    harness.type_text("After.");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| four |\n", "| four |\n\nAfter.\n")
    );
}

#[gpui::test]
async fn test_arrows_move_between_the_cells_and_leave_at_the_edges(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("a |");

    harness.press("left");
    assert_eq!(harness.block_text().as_deref(), Some("Above."));
    harness.press("right");
    assert_cell(&mut harness, 0, 0, "a");
    harness.press("up");
    assert_eq!(harness.block_text().as_deref(), Some("Above."));
    harness.press("down");
    assert_cell(&mut harness, 0, 0, "a");
    harness.press("right right");
    assert_cell(&mut harness, 0, 1, "b");
    harness.press("left");
    assert_cell(&mut harness, 0, 0, "a");
    harness.press("down down");
    assert_cell(&mut harness, 2, 0, "three");
    harness.press("down");
    assert_eq!(harness.block_text().as_deref(), Some("Below."));
    harness.press("up");
    assert_cell(&mut harness, 2, 0, "three");
    harness.press("up");
    assert_cell(&mut harness, 1, 0, "one");
    assert!(click(&mut harness, "markdown-cell-2-1", MouseButton::Left));
    harness.press("end right");
    assert_eq!(harness.block_text().as_deref(), Some("Below."));
    harness.press("left");
    assert_cell(&mut harness, 2, 1, "four");
    harness.type_text("!");
    assert_eq!(harness.text(), DOCUMENT.replace("four", "four!"));
}

#[gpui::test]
async fn test_keys_typed_right_after_crossing_into_a_table_land_in_it(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Above");

    harness.cx.simulate_keystrokes("down tab X");
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), DOCUMENT.replace("| b |", "| X |"));
}

#[gpui::test]
async fn test_escape_closes_the_grid(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");
    harness.press("tab");

    harness.press("escape");
    assert_eq!(open_source(&mut harness), None);
    assert_eq!(harness.text(), DOCUMENT);
    let preview = harness.preview.clone();
    let focused = harness
        .cx
        .update(|window, cx| gpui::Focusable::focus_handle(&preview, cx).is_focused(window));
    assert!(focused);
}

#[gpui::test]
async fn test_a_line_break_or_a_pipe_in_a_cell_stays_in_the_cell(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");

    replace_cell(&mut harness, "x|y");
    harness.press("shift-enter");
    harness.type_text("z");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| two |", "| x\\|y<br>z |")
    );
    assert_cell(&mut harness, 1, 1, "x|y\nz");

    harness
        .cx
        .write_to_clipboard(ClipboardItem::new_string("p\n| q |".into()));
    harness.press("secondary-a secondary-v");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| two |", "| p<br>\\| q \\| |")
    );
    harness.press("tab shift-tab");
    assert_cell(&mut harness, 1, 1, "p\n| q |");
}

#[gpui::test]
async fn test_rows_and_columns_from_the_menu_of_a_cell(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let cases = [
        (
            "MENU_ITEM-Insert Row Above",
            "| a | b |\n| --- | --- |\n|   |   |\n| one | two |\n| three | four |",
        ),
        (
            "MENU_ITEM-Insert Row Below",
            "| a | b |\n| --- | --- |\n| one | two |\n|   |   |\n| three | four |",
        ),
        (
            "MENU_ITEM-Delete Row",
            "| a | b |\n| --- | --- |\n| three | four |",
        ),
        (
            "MENU_ITEM-Insert Column Left",
            "|     | a | b |\n| --- | --- | --- |\n|     | one | two |\n|     | three | four |",
        ),
        (
            "MENU_ITEM-Insert Column Right",
            "| a |     | b |\n| --- | --- | --- |\n| one |     | two |\n| three |     | four |",
        ),
        (
            "MENU_ITEM-Delete Column",
            "| b |\n| --- |\n| two |\n| four |",
        ),
    ];
    for (entry, table) in cases {
        for cell in ["markdown-cell-1-0", "markdown-cell-2-1"] {
            harness.open_at("one");
            // The focused cell has the menu of its editor, the others have one of their own.
            if cell == "markdown-cell-1-0" {
                menu(&mut harness, cell, entry);
                assert_eq!(harness.text(), DOCUMENT.replace(TABLE, table), "{entry}");
                undo(&mut harness);
                assert_eq!(harness.text(), DOCUMENT, "{entry} is one step to undo");
                harness.press("secondary-shift-z");
                assert_eq!(
                    harness.text(),
                    DOCUMENT.replace(TABLE, table),
                    "{entry} redone"
                );
                undo(&mut harness);
                assert_eq!(harness.text(), DOCUMENT);
            } else {
                assert!(click(&mut harness, cell, MouseButton::Right));
                assert!(harness.cx.debug_bounds(entry).is_some(), "{entry}");
                harness.press("escape");
            }
            harness.press("escape");
            harness.press("escape");
        }
    }
}

#[gpui::test]
async fn test_the_header_row_and_the_last_column_cannot_be_deleted(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("| a |\n|---|\n| 1 |\n", cx).await;
    harness.open_at("a");

    for entry in [
        "MENU_ITEM-Delete Row",
        "MENU_ITEM-Insert Row Above",
        "MENU_ITEM-Delete Column",
    ] {
        menu(&mut harness, "markdown-cell-0-0", entry);
        assert_eq!(harness.text(), "| a |\n|---|\n| 1 |\n", "{entry}");
        harness.press("escape");
        harness.open_at("a");
    }
    menu(
        &mut harness,
        "markdown-cell-0-0",
        "MENU_ITEM-Insert Row Below",
    );
    assert_eq!(harness.text(), "| a |\n|---|\n|   |\n| 1 |\n");
}

#[gpui::test]
async fn test_deleting_the_table_takes_only_the_table(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");

    menu(&mut harness, "markdown-cell-0-0", "MENU_ITEM-Delete Table");
    assert_eq!(harness.text(), DOCUMENT.replace(TABLE, ""));
    assert_eq!(open_source(&mut harness), None);
    undo(&mut harness);
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_backspace_removes_empty_rows_and_then_the_table(cx: &mut TestAppContext) {
    let document = "Above.\n\n| a | b |\n|---|---|\n| 1 |   |\n|   |   |\n";
    let mut harness = open_preview_of(document, cx).await;
    harness.open_at("1");
    assert!(click(&mut harness, "markdown-cell-2-1", MouseButton::Left));

    // Its row is empty: the row goes.
    harness.press("backspace");
    assert_eq!(
        harness.text(),
        "Above.\n\n| a | b |\n|---|---|\n| 1 |   |\n"
    );
    assert_cell(&mut harness, 1, 1, "");
    // Its row is not: the cursor goes back a cell, and the text stays.
    harness.press("backspace");
    assert_cell(&mut harness, 1, 0, "1");
    harness.press("backspace backspace");
    assert_eq!(cell(&mut harness).map(|cell| cell.0), Some((0, 1)));
    assert_eq!(harness.text(), "Above.\n\n| a | b |\n|---|---|\n");

    for key in ["backspace", "backspace", "backspace"] {
        harness.press("secondary-a");
        harness.press(key);
    }
    assert_eq!(harness.text(), "Above.\n\n|   |   |\n|---|---|\n");
    harness.press("backspace");
    assert_eq!(harness.text(), "Above.\n\n\n");
    assert_eq!(open_source(&mut harness), None);
}

#[gpui::test]
async fn test_a_slash_in_a_cell_is_only_a_slash(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");

    replace_cell(&mut harness, "/");
    assert_eq!(cell(&mut harness).map(|cell| cell.1).as_deref(), Some("/"));
    assert_eq!(harness.cx.debug_bounds("markdown-slash-menu"), None);
    harness.press("enter");
    assert_eq!(harness.text(), DOCUMENT.replace("| two |", "| /   |"));
}

#[gpui::test]
async fn test_an_image_is_refused_inside_a_table(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");
    let image = Image::from_bytes(ImageFormat::Png, b"\x89PNG\r\n\x1a\nnot pixels".to_vec());
    harness
        .cx
        .write_to_clipboard(ClipboardItem::new_image(&image));

    harness.press("secondary-v");
    assert_eq!(harness.text(), DOCUMENT);
    assert_eq!(
        harness.fs.files().len(),
        3,
        "no file is written beside the document"
    );
    let notice = harness
        .preview
        .read_with(&harness.cx, |preview, _| preview.image_notice.clone());
    assert!(notice.is_some_and(|notice| notice.contains("table")));
}

#[gpui::test]
async fn test_the_toolbar_formats_text_in_a_cell_and_nothing_more(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");
    harness.select_in_block("two");

    for button in [
        "markdown-preview-toolbar-heading-1",
        "markdown-preview-toolbar-bullet-list",
        "markdown-preview-toolbar-quote",
    ] {
        assert!(click(&mut harness, button, MouseButton::Left), "{button}");
        assert_eq!(harness.text(), DOCUMENT, "{button}");
    }
    harness.type_text("2");
    harness.select_in_block("2");
    assert!(click(
        &mut harness,
        "markdown-preview-toolbar-bold",
        MouseButton::Left
    ));
    assert_eq!(harness.text(), DOCUMENT.replace("| two |", "| **2** |"));
    undo(&mut harness);
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| two |", "| 2   |"),
        "a format is one step to undo"
    );
}

#[gpui::test]
async fn test_an_edit_from_elsewhere_reaches_the_grid_and_is_kept(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("two");
    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton()
    });
    let buffer = buffer.expect("one buffer");
    let replace = |harness: &mut Harness, old: &str, new: &str| {
        let start = harness.text().find(old).expect("the text is there");
        buffer.update(&mut harness.cx, |buffer, cx| {
            buffer.edit([(start..start + old.len(), new)], None, cx)
        });
        harness.cx.run_until_parked();
    };

    replace(&mut harness, "one", "ONE");
    harness.press("shift-tab");
    assert_cell(&mut harness, 1, 0, "ONE");
    replace(&mut harness, "ONE", "uno");
    assert_cell(&mut harness, 1, 0, "uno");
    harness.press("end");
    harness.type_text("!");
    assert_eq!(harness.text(), DOCUMENT.replace("one", "uno!"));

    // Turned into something that is no table any more, its cell is closed.
    replace(&mut harness, "| --- | --- |", "| nothing |");
    assert_eq!(cell(&mut harness), None);
    assert_eq!(open_source(&mut harness), None);
}

#[gpui::test]
async fn test_a_table_inside_a_list_or_a_quote_opens_as_source(cx: &mut TestAppContext) {
    for block in [
        "- | cell |\n  |---|\n  | 1 |",
        "> | cell |\n> |---|\n> | 1 |",
    ] {
        let document = format!("{block}\n");
        let mut harness = open_preview_of(&document, cx).await;
        harness.open_at("cell");
        assert_eq!(cell(&mut harness), None);
        assert_eq!(harness.block_text().as_deref(), Some(block));
        assert_eq!(harness.cx.debug_bounds("markdown-cell-0-0"), None);
    }
}

#[gpui::test]
async fn test_a_read_only_table_offers_no_grid(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("| a |\n|---|\n| 1 |\n", cx).await;
    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton()
    });
    buffer
        .expect("one buffer")
        .update(&mut harness.cx, |buffer, cx| {
            buffer.set_capability(Capability::ReadOnly, cx)
        });
    harness.cx.run_until_parked();

    let first_line = harness.first_line();
    harness.double_click(first_line);
    harness.open_at("1");
    assert_eq!(open_source(&mut harness), None);
    assert_eq!(harness.cx.debug_bounds("markdown-cell-0-0"), None);
}

#[gpui::test]
async fn test_a_new_table_opens_with_its_first_title_selected(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("", cx).await;
    harness.insert(BlockTemplate::Table);

    assert_cell(&mut harness, 0, 0, "Column 1");
    harness.type_text("Name");
    assert!(
        harness.text().starts_with("| Name     | Column 2 |\n"),
        "{}",
        harness.text()
    );
}

async fn saved(fs: &Arc<FakeFs>, cx: &mut VisualTestContext) -> String {
    cx.run_until_parked();
    fs.load(path!("/dir/README.md").as_ref())
        .await
        .unwrap_or_default()
}

#[gpui::test]
async fn test_a_file_with_windows_line_endings_keeps_them(cx: &mut TestAppContext) {
    let file = "Above.\r\n\r\n| a |\r\n|---|\r\n| 1 |\r\n\r\nBelow.\r\n";
    let mut harness = open_preview_of(file, cx).await;
    harness.move_preview_to_the_side();
    harness.open_at("1");
    harness.press("tab");
    harness.type_text("2");
    harness.press("secondary-s");

    let fs = harness.fs.clone();
    assert_eq!(
        saved(&fs, &mut harness.cx).await,
        file.replace("| 1 |\r\n", "| 1 |\r\n| 2 |\r\n")
    );
}

#[gpui::test]
async fn test_the_source_switch_goes_to_the_cell(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("four");
    harness.press("end");

    assert!(click(
        &mut harness,
        "markdown-preview-source-switch",
        MouseButton::Left
    ));
    assert_eq!(
        Some(harness.source_cursor()),
        DOCUMENT.find("four").map(|start| start + 4)
    );
}
