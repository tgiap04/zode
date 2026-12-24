use std::rc::Rc;

use gpui::{AppContext as _, Entity, Focusable as _, MouseButton, TestAppContext};
use language::Buffer;
use ui::ContextMenu;
use workspace::dock::{DockPosition, test::TestPanel};

use crate::block_editing_tests::{Harness, open_preview_of};
use crate::table_grid_tests::{assert_cell, cell, click, menu, open_source};
use crate::table_menu::{TableChange, table_menu};
use crate::table_model::CellPosition;

const DOCUMENT: &str =
    "Trên.\n\n| tên | giá |\n| --- | --- |\n| một | hai |\n| ba | bốn |\n\nDưới.\n";

fn buffer(harness: &mut Harness) -> Entity<Buffer> {
    harness
        .source
        .read_with(&harness.cx, |editor, cx| {
            editor.buffer().read(cx).as_singleton()
        })
        .expect("one buffer")
}

/// Another editor of the same buffer: each `(before, old, new)` replaces `old` at the place where
/// `before` is followed by it, all in one edit.
fn edit_elsewhere(harness: &mut Harness, changes: &[(&str, &str, &str)]) {
    let text = harness.text();
    let edits = changes
        .iter()
        .map(|(before, old, new)| {
            let start = text
                .find(&format!("{before}{old}"))
                .expect("the text is there")
                + before.len();
            (start..start + old.len(), new.to_string())
        })
        .collect::<Vec<_>>();
    buffer(harness).update(&mut harness.cx, |buffer, cx| buffer.edit(edits, None, cx));
    harness.cx.run_until_parked();
}

fn notice(harness: &mut Harness) -> String {
    harness
        .preview
        .read_with(&harness.cx, |preview, _| preview.image_notice.clone())
        .map(|notice| notice.to_string())
        .unwrap_or_default()
}

/// The preview on `DOCUMENT` with the cursor at the end of the cell reading `hai`.
async fn editing_hai(cx: &mut TestAppContext) -> Harness {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("hai");
    harness.press("end");
    assert_cell(&mut harness, 1, 1, "hai");
    harness
}

#[track_caller]
fn assert_cell_closed(harness: &mut Harness) {
    assert_eq!(cell(harness), None);
    assert_eq!(open_source(harness), None);
    let left = harness.text();
    harness.type_text("X");
    harness.press("enter");
    assert_eq!(harness.text(), left, "the next key lands nowhere");
}

#[gpui::test]
async fn test_a_row_added_above_elsewhere_keeps_the_cursor_in_its_row(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;

    edit_elsewhere(&mut harness, &[("--- |\n", "", "| mới | thêm |\n")]);
    assert_cell(&mut harness, 2, 1, "hai");
    harness.type_text("!");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| một | hai |", "| mới | thêm |\n| một | hai! |")
    );
}

#[gpui::test]
async fn test_a_column_added_to_the_left_elsewhere_keeps_the_cursor_in_its_cell(
    cx: &mut TestAppContext,
) {
    // In front of each row's first pipe, and behind it, which leaves that pipe before the new cell.
    let in_front: [(&str, &str, &str); 4] = [
        ("Trên.\n\n", "", "| x "),
        ("giá |\n", "", "| --- "),
        ("--- | --- |\n", "", "| y "),
        ("hai |\n", "", "| z "),
    ];
    let behind: [(&str, &str, &str); 4] = [
        ("Trên.\n\n|", "", " x |"),
        ("giá |\n|", "", " --- |"),
        ("--- | --- |\n|", "", " y |"),
        ("hai |\n|", "", " z |"),
    ];
    let expected = "Trên.\n\n| x | tên | giá |\n| --- | --- | --- |\n| y | một | hai! |\n\
                    | z | ba | bốn |\n\nDưới.\n";
    for changes in [in_front, behind] {
        let mut harness = editing_hai(cx).await;
        edit_elsewhere(&mut harness, &changes);
        assert_cell(&mut harness, 1, 2, "hai");
        harness.type_text("!");
        assert_eq!(harness.text(), expected, "{changes:?}");
    }
}

#[gpui::test]
async fn test_a_row_or_column_deleted_elsewhere_closes_the_cell(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    edit_elsewhere(&mut harness, &[("", "| một | hai |\n", "")]);
    assert_cell_closed(&mut harness);
    assert_eq!(harness.text(), DOCUMENT.replace("| một | hai |\n", ""));

    let mut harness = editing_hai(cx).await;
    edit_elsewhere(
        &mut harness,
        &[
            ("| tên |", " giá |", ""),
            ("| --- |", " --- |", ""),
            ("| một |", " hai |", ""),
            ("| ba |", " bốn |", ""),
        ],
    );
    assert_cell_closed(&mut harness);
}

#[gpui::test]
async fn test_a_table_broken_elsewhere_closes_the_cell(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    edit_elsewhere(&mut harness, &[("", "| --- | --- |", "| không |")]);
    assert_cell_closed(&mut harness);
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| --- | --- |", "| không |")
    );
}

#[gpui::test]
async fn test_a_change_elsewhere_does_not_take_the_focus_from_a_panel(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    // A panel standing for the agent or anything else in a dock.
    let panel = harness
        .workspace
        .update_in(&mut harness.cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Right, 100, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.toggle_dock(DockPosition::Right, window, cx);
            panel
        });
    harness.cx.run_until_parked();
    let focus_panel = |harness: &mut Harness| {
        harness.cx.update(|window, cx| {
            window.focus(&panel.focus_handle(cx), cx);
        });
        harness.cx.run_until_parked();
    };
    let panel_has_the_focus = |harness: &mut Harness| {
        harness
            .cx
            .update(|window, cx| panel.focus_handle(cx).is_focused(window))
    };

    focus_panel(&mut harness);
    edit_elsewhere(&mut harness, &[("| --- | --- |\n", "", "| mới |\n")]);
    assert!(panel_has_the_focus(&mut harness), "a row added");
    edit_elsewhere(&mut harness, &[("", "| --- | --- |", "| không |")]);
    assert!(panel_has_the_focus(&mut harness), "the table broken");
}

/// The menu of the cell at `row` and `column`, made as a right click makes it and kept off the
/// screen, so that no change to the file dismisses it.
fn menu_of(harness: &mut Harness, row: usize, column: usize) -> Entity<ContextMenu> {
    let view = harness.preview.downgrade();
    harness.cx.update(|window, cx| {
        let cell = CellPosition { row, column };
        table_menu(view, cell, 2, None, window, cx)
    })
}

/// Picks the entry `down` places under the first one: 2 is Delete Row, 5 is Delete Column.
fn choose(harness: &mut Harness, entries: &Entity<ContextMenu>, down: usize) {
    entries.update_in(&mut harness.cx, |entries, window, cx| {
        entries.select_first(&::menu::SelectFirst, window, cx);
        for _ in 0..down {
            entries.select_next(&::menu::SelectNext, window, cx);
        }
        entries.confirm(&::menu::Confirm, window, cx);
    });
    harness.cx.run_until_parked();
}

#[gpui::test]
async fn test_a_menu_opened_before_a_change_elsewhere_keeps_to_its_row(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    let entries = menu_of(&mut harness, 2, 0);

    edit_elsewhere(&mut harness, &[("--- |\n", "", "| mới | thêm |\n")]);
    choose(&mut harness, &entries, 2);

    assert_eq!(
        harness.text(),
        "Trên.\n\n| tên | giá |\n| --- | --- |\n| mới | thêm |\n| một | hai |\n\nDưới.\n"
    );
}

#[gpui::test]
async fn test_a_menu_opened_before_a_change_elsewhere_keeps_to_its_column(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    let entries = menu_of(&mut harness, 1, 1);

    edit_elsewhere(
        &mut harness,
        &[
            ("Trên.\n\n", "", "| x "),
            ("giá |\n", "", "| --- "),
            ("--- | --- |\n", "", "| y "),
            ("hai |\n", "", "| z "),
        ],
    );
    choose(&mut harness, &entries, 5);

    assert_eq!(
        harness.text(),
        "Trên.\n\n| x | tên |\n| --- | --- |\n| y | một |\n| z | ba |\n\nDưới.\n"
    );
}

#[gpui::test]
async fn test_a_menu_opened_on_a_row_that_is_gone_does_nothing(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    let entries = menu_of(&mut harness, 2, 0);

    edit_elsewhere(&mut harness, &[("", "| ba | bốn |\n", "| năm | sáu |\n")]);
    choose(&mut harness, &entries, 2);

    assert_eq!(
        harness.text(),
        DOCUMENT.replace("| ba | bốn |", "| năm | sáu |")
    );
    let said = notice(&mut harness);
    assert!(said.contains("nothing was changed"), "{said:?}");
}

#[gpui::test]
async fn test_a_change_elsewhere_dismisses_the_menu_on_screen(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    assert!(click(&mut harness, "markdown-cell-2-0", MouseButton::Right));
    assert!(harness.cx.debug_bounds("MENU_ITEM-Delete Row").is_some());

    edit_elsewhere(&mut harness, &[("--- |\n", "", "| mới | thêm |\n")]);

    assert!(!click(
        &mut harness,
        "MENU_ITEM-Delete Row",
        MouseButton::Left
    ));
}

#[gpui::test]
async fn test_a_table_grown_past_the_limit_elsewhere_closes_and_says_why(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    harness.type_text("!");
    let rows = "| 1 | 2 |\n".repeat(1_000);

    edit_elsewhere(&mut harness, &[("--- |\n", "", &rows)]);

    let grown = DOCUMENT
        .replace("| một | hai |", "| một | hai! |")
        .replace("--- |\n", &format!("--- |\n{rows}"));
    assert_eq!(harness.text(), grown);
    assert_eq!(cell(&mut harness), None);
    let said = notice(&mut harness);
    assert!(said.contains("too large"), "{said:?}");
    assert_cell_closed(&mut harness);

    // Said once: the table is closed, and what changes in it later is not news.
    harness
        .preview
        .update(&mut harness.cx, |preview, _| preview.image_notice = None);
    edit_elsewhere(&mut harness, &[("--- |\n", "", "| 3 | 4 |\n")]);
    assert_eq!(notice(&mut harness), "");
}

// A key can reach the cell before the preview has heard of the change.
#[gpui::test]
async fn test_a_write_after_its_row_is_gone_is_refused_and_said(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    let buffer = buffer(&mut harness);
    let start = DOCUMENT.find("| một | hai |\n").expect("the row");

    harness
        .preview
        .update_in(&mut harness.cx, |preview, _, cx| {
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(start..start + "| một | hai |\n".len(), "")], None, cx)
            });
            preview.write_cell(cx);
        });

    assert_eq!(harness.text(), DOCUMENT.replace("| một | hai |\n", ""));
    let said = notice(&mut harness);
    assert!(said.contains("was not written"), "{said:?}");
}

#[gpui::test]
async fn test_a_cell_the_table_cannot_take_is_said_and_kept_in_the_editor(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    // No text is known that the writer refuses, so the cell is pointed past the table.
    harness.preview.update(&mut harness.cx, |preview, _| {
        let grid = preview
            .block_edit
            .as_mut()
            .and_then(|edit| edit.grid.as_mut());
        grid.expect("a grid").cell.row = 9;
    });

    harness.type_text("!");

    assert_eq!(harness.text(), DOCUMENT);
    assert_eq!(
        harness
            .block_editor()
            .map(|editor| editor.read_with(&harness.cx, |editor, cx| editor.text(cx))),
        Some("hai!".to_string())
    );
    let said = notice(&mut harness);
    assert!(said.contains("not written"), "{said:?}");
}

#[gpui::test]
async fn test_a_table_change_that_cannot_be_made_is_said(cx: &mut TestAppContext) {
    let document = "| tên |\n|---|\n| một |\n";
    let mut harness = open_preview_of(document, cx).await;
    harness.open_at("một");

    // The menu offers no such entry: a table keeps a column.
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            let cell = CellPosition { row: 1, column: 0 };
            preview.change_table(TableChange::DeleteColumn, cell, window, cx);
        });

    assert_eq!(harness.text(), document);
    let said = notice(&mut harness);
    assert!(said.contains("left as it is"), "{said:?}");
}

#[gpui::test]
async fn test_typing_reads_again_only_the_cell_typed_in(cx: &mut TestAppContext) {
    let mut harness = editing_hai(cx).await;
    let shown = |harness: &mut Harness, row: usize, column: usize| {
        harness.preview.read_with(&harness.cx, |preview, _| {
            let edit = preview.block_edit.as_ref()?;
            let shown = Rc::clone(&edit.grid.as_ref()?.shown);
            Some(shown.rows.get(row)?.get(column)?.text.clone())
        })
    };
    let other = shown(&mut harness, 2, 0).expect("a cell");

    harness.type_text("!");
    let after = shown(&mut harness, 2, 0).expect("a cell");
    assert!(
        std::ptr::eq(other.as_ptr(), after.as_ptr()),
        "the text of another cell is the one read before"
    );
    let typed = shown(&mut harness, 1, 1).expect("a cell");
    assert_eq!(typed.as_ref(), "hai!");
}

fn table_of(rows: usize) -> String {
    let mut table = "| a | b |\n|---|---|\n".to_string();
    for _ in 1..rows {
        table.push_str("| 1 | 2 |\n");
    }
    table
}

#[gpui::test]
async fn test_a_table_past_the_size_limit_opens_as_source(cx: &mut TestAppContext) {
    let long_cell = format!("| a |\n|---|\n| {} |\n", "ả".repeat(30_000));
    // 1001 rows of two cells are one row past 2,000 cells; the other is past 64 KB.
    for document in [table_of(1001), long_cell] {
        let mut harness = open_preview_of(&document, cx).await;
        harness.open_at("a |");
        assert_eq!(cell(&mut harness), None);
        assert_eq!(harness.block_text().as_deref(), Some(document.trim_end()));
        let said = notice(&mut harness);
        assert!(said.contains("too large"), "{said:?}");
        assert_eq!(harness.text(), document);
    }
}

#[gpui::test]
async fn test_a_table_just_inside_the_size_limit_opens_as_a_grid(cx: &mut TestAppContext) {
    let document = table_of(1000);
    let mut harness = open_preview_of(&document, cx).await;
    harness.open_at("a |");
    assert_cell(&mut harness, 0, 0, "a");
    assert_eq!(notice(&mut harness), "");
}

#[gpui::test]
async fn test_the_source_switch_keeps_the_place_after_a_break_or_a_pipe(cx: &mut TestAppContext) {
    for (content, place) in [
        ("một<br>hai", "i"),
        ("một\\|hai", "i"),
        ("a<br>b\\|c<br>d", "d"),
    ] {
        let document = format!("| đầu |\n|---|\n| {content} |\n");
        let mut harness = open_preview_of(&document, cx).await;
        harness.open_at(content);
        harness.press("secondary-a right left");

        assert!(click(
            &mut harness,
            "markdown-preview-source-switch",
            MouseButton::Left
        ));
        assert_eq!(
            Some(harness.source_cursor()),
            document.rfind(place),
            "{content}"
        );
    }
}

#[gpui::test]
async fn test_delete_column_from_the_menu_keeps_text_the_grid_does_not_show(
    cx: &mut TestAppContext,
) {
    let mut harness = open_preview_of("| a | b |\n|---|---|\n| 1 | 2 | bí mật |\n", cx).await;
    harness.open_at("1");

    menu(&mut harness, "markdown-cell-0-1", "MENU_ITEM-Delete Column");
    assert_eq!(harness.text(), "| a |\n|---|\n| 1 | bí mật |\n");
    assert_eq!(harness.cx.debug_bounds("markdown-cell-0-1"), None);
}

#[gpui::test]
async fn test_backspace_keeps_a_row_that_holds_text_the_grid_does_not_show(
    cx: &mut TestAppContext,
) {
    let document = "| a | b |\n|---|---|\n|   |   | giữ lại |\n| 1 | 2 |\n";
    let mut harness = open_preview_of(document, cx).await;
    harness.open_at("a");
    harness.press("tab tab");
    assert_cell(&mut harness, 1, 0, "");

    harness.press("backspace");
    assert_eq!(harness.text(), document);
    assert_cell(&mut harness, 0, 1, "b");
}
