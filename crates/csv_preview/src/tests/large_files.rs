//! Files too large to be parsed on the UI thread: what the table is asked for while it is behind
//! waits, and is then done in the order it was asked for.

use gpui::{point, px};

use super::*;
use crate::waiting::MAX_OVERTAKEN;

/// The size up to which a file is parsed on the UI thread.
const PARSED_HERE_BYTES: usize = 1024 * 1024;

/// Over a mebibyte of rows like `7,name 7,note 7`.
fn large_text() -> String {
    let mut text = "id,name,note\n".to_string();
    let mut row = 0;
    while text.len() <= PARSED_HERE_BYTES {
        text.push_str(&format!("{row},name {row},note {row}\n"));
        row += 1;
    }
    text
}

fn type_value(
    view: &mut CsvPreviewView,
    cell: CellPosition,
    value: &str,
    window: &mut Window,
    cx: &mut Context<CsvPreviewView>,
) {
    view.start_editing(cell, window, cx);
    let cell_editor = view.cell_editor.as_ref().expect("the cell opens");
    let editor = cell_editor.editor.clone();
    editor.update(cx, |editor, cx| editor.set_text(value, window, cx));
    view.commit_edit(window, cx);
}

impl Preview {
    /// The length of the longest text parsed on the UI thread since the last time this was asked.
    fn parsed_here(&mut self) -> usize {
        LONGEST_PARSED_HERE.replace(0)
    }

    /// From now on this file counts as too large, whatever its length.
    pub(super) fn treat_as_large(&mut self) {
        self.now(|view, _, _| view.parsed_here_bytes = Some(0));
        self.parsed_here();
    }

    #[track_caller]
    fn assert_not_parsed_here(&mut self) {
        let length = self.text().len();
        let parsed = self.parsed_here();
        assert!(
            parsed < length / 2,
            "{parsed} of {length} bytes were parsed on the UI thread"
        );
    }

    /// Whether the one notice there is holds a typed value. Only such a notice has an id of its
    /// own.
    fn was_handed_back_a_value(&mut self) -> bool {
        let notices = self
            .workspace
            .read_with(&self.cx, |workspace, _| workspace.notification_ids());
        matches!(notices.as_slice(), [NotificationId::Composite(..)])
    }
}

async fn open_as_large(content: &str, cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.treat_as_large();
    preview
}

const LETTERS: &str = "a,b\nx,1\ny,2\nz,3\n";

#[gpui::test]
async fn quick_writes_to_a_large_file_all_land_in_order(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "first", window, cx);
        type_value(view, at(1, 1), "second", window, cx);
        type_value(view, at(0, 1), "third", window, cx);
        type_value(view, at(0, 2), "fourth", window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    let third = content
        .replace("name 0,note 0\n", "third,note 0\n")
        .replace("\n1,name 1,", "\n1,second,");
    assert_eq!(
        preview.text(),
        third.replace("third,note 0", "third,fourth")
    );
    assert_eq!(preview.notification_count(), 0);

    preview.keys("secondary-z");
    assert_eq!(preview.text(), third);
    preview.keys("secondary-z");
    assert_eq!(preview.text(), third.replace("third,note", "first,note"));
    preview.assert_not_parsed_here();
}

#[gpui::test]
async fn an_undo_right_after_an_edit_of_a_large_file(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "typed", window, cx);
        view.undo(window, cx);
    });
    settle(&mut preview.cx);
    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), content);

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "typed", window, cx);
        type_value(view, at(1, 1), "taken back", window, cx);
        view.undo(window, cx);
    });
    settle(&mut preview.cx);
    preview.assert_not_parsed_here();
    let typed = content.replace("\n0,name 0,", "\n0,typed,");
    assert_eq!(preview.text(), typed);

    preview.now(|view, window, cx| view.redo(window, cx));
    settle(&mut preview.cx);
    assert_eq!(
        preview.text(),
        typed.replace("\n1,name 1,", "\n1,taken back,")
    );
    assert_eq!(preview.shown(1)[..2], ["typed", "taken back"]);
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn writes_to_a_large_file_that_something_else_appends_to(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();
    let mut expected = content.clone();

    for (row, line) in ["a,b,c\n", "d,e,f\n", "g,h,i\n"].into_iter().enumerate() {
        let end = preview.text().len();
        preview.type_elsewhere_unparsed(end..end, line);
        preview.now(|view, window, cx| type_value(view, at(row, 1), "typed", window, cx));
        expected.push_str(line);
        expected = expected.replace(&format!("\n{row},name {row},"), &format!("\n{row},typed,"));
    }
    preview.assert_not_parsed_here();
    settle(&mut preview.cx);

    assert_eq!(preview.text(), expected);
    assert_eq!(preview.notification_count(), 0);
    preview.assert_not_parsed_here();
}

#[gpui::test]
async fn saving_a_large_file_waits_for_the_writes_that_wait(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "first", window, cx);
        type_value(view, at(1, 1), "second", window, cx);
    });
    let saving = preview.save_now();
    preview.assert_not_parsed_here();
    assert!(preview.is_dirty());
    saving.await.expect("the file is saved");

    let expected = content
        .replace("\n0,name 0,", "\n0,first,")
        .replace("\n1,name 1,", "\n1,second,");
    assert_eq!(preview.saved("large.csv").await, expected);
    settle(&mut preview.cx);
    assert_eq!(preview.text(), expected);
    assert!(!preview.is_dirty());
}

#[gpui::test]
async fn a_value_for_a_row_that_is_gone_by_then_is_handed_back(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "first", window, cx);
        type_value(view, at(2, 1), "second", window, cx);
    });
    preview.assert_not_parsed_here();
    let line = "2,name 2,note 2\n";
    let start = preview.text().find(line).expect("the row is there");
    preview.type_elsewhere_unparsed(start..start + line.len(), "");
    settle(&mut preview.cx);

    let expected = content.replace("\n0,name 0,", "\n0,first,");
    assert_eq!(preview.text(), expected.replace(line, ""));
    assert!(preview.was_handed_back_a_value());
}

#[gpui::test]
async fn choosing_the_delimiter_of_a_large_file(cx: &mut TestAppContext) {
    let content = large_text().replace("name", "na;me");
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 2), "first", window, cx);
        type_value(view, at(1, 2), "second", window, cx);
        view.pick_delimiter(Some(Delimiter::Semicolon), window, cx);
    });
    preview.assert_not_parsed_here();
    settle(&mut preview.cx);

    assert_eq!(preview.column_count(), 2);
    let expected = content
        .replace("note 0\n", "first\n")
        .replace("note 1\n", "second\n");
    assert_eq!(preview.text(), expected);
    assert_eq!(preview.shown(1)[..2], ["me 0,first", "me 1,second"]);

    preview.now(|view, window, cx| view.pick_delimiter(None, window, cx));
    settle(&mut preview.cx);
    assert_eq!(preview.column_count(), 3);
    assert_eq!(preview.shown(2)[..2], ["first", "second"]);
    assert_eq!(preview.notification_count(), 0);
    preview.assert_not_parsed_here();
}

/// The file is split by a delimiter that it would not be opened with, so telling whether a write
/// keeps its fields takes parsing all of it.
#[gpui::test]
async fn a_write_with_a_picked_delimiter_is_checked_off_the_ui_thread(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.now(|view, window, cx| view.pick_delimiter(Some(Delimiter::Pipe), window, cx));
    settle(&mut preview.cx);
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 0), "a|b", window, cx);
        type_value(view, at(1, 0), "c", window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    let expected = content
        .replace("\n0,name 0,note 0\n", "\n\"a|b\"\n")
        .replace("\n1,name 1,note 1\n", "\nc\n");
    assert_eq!(preview.text(), expected);
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn pointing_at_a_large_file_that_has_moved_on(cx: &mut TestAppContext) {
    let content = large_text();
    let mut preview = open_preview("large.csv", &content, cx).await;
    preview.parsed_here();
    let first_row = "id,name,note\n".len();

    preview.type_elsewhere_unparsed(first_row..first_row, "new,row,above\n");
    preview.now(|view, window, cx| type_value(view, at(0, 1), "typed", window, cx));
    preview.assert_not_parsed_here();
    settle(&mut preview.cx);
    let expected = content
        .replacen("\n", "\nnew,row,above\n", 1)
        .replace("\n0,name 0,", "\n0,typed,");
    assert_eq!(preview.text(), expected);

    preview.type_elsewhere_unparsed(first_row..first_row, "another,row,above\n");
    preview.now(|view, window, cx| {
        let row = Some(DisplayRow(1));
        view.deploy_context_menu(point(px(9.), px(9.)), row, None, window, cx);
    });
    preview.assert_not_parsed_here();
    settle(&mut preview.cx);
    // The menu of a row number ends in "Delete Row".
    preview.keys("end enter");
    let expected = expected
        .replacen("\n", "\nanother,row,above\n", 1)
        .replace("\n0,typed,note 0\n", "\n");
    assert_eq!(preview.text(), expected);
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_file_is_parsed_on_the_ui_thread_up_to_a_size(cx: &mut TestAppContext) {
    let padded = |length: usize| {
        let mut text = "a,b\nx,1\n".to_string();
        text.push_str(&"y,2\n".repeat((length - text.len()) / 4));
        text.push_str(&"y".repeat(length - text.len()));
        text
    };
    let mut preview = open_preview("people.csv", &padded(PARSED_HERE_BYTES), cx).await;
    preview.parsed_here();
    preview.type_elsewhere_unparsed(6..7, "7");
    preview.now(|view, window, cx| view.start_editing(at(1, 1), window, cx));
    assert_eq!(preview.parsed_here(), PARSED_HERE_BYTES);
    preview.keys("escape");

    preview.type_elsewhere(0..PARSED_HERE_BYTES, &padded(PARSED_HERE_BYTES + 1));
    preview.parsed_here();
    preview.type_elsewhere_unparsed(6..7, "7");
    preview.now(|view, window, cx| view.start_editing(at(1, 1), window, cx));
    preview.assert_not_parsed_here();
}

#[gpui::test]
async fn a_small_file_is_still_written_at_once(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", LETTERS, cx).await;
    preview.parsed_here();

    preview.now(|view, window, cx| {
        type_value(view, at(0, 0), "X", window, cx);
        type_value(view, at(0, 1), "7", window, cx);
    });

    assert_eq!(preview.text(), "a,b\nX,7\ny,2\nz,3\n");
    assert_eq!(preview.parsed_here(), LETTERS.len());
}

#[gpui::test]
async fn a_cell_is_cleared_and_typed_in_again_before_it_is_shown(cx: &mut TestAppContext) {
    let mut preview = open_as_large("a,b\nx,\ny,2\n", cx).await;

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "9", window, cx);
        view.select_cell(at(0, 1), window, cx);
        view.clear_selected_cell(window, cx);
        view.clear_selected_cell(window, cx);
        type_value(view, at(0, 0), "X", window, cx);
    });
    settle(&mut preview.cx);
    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,b\nX,\ny,2\n");

    // What was there before is typed over what the table is still to show.
    let reopened = preview.now(|view, window, cx| {
        type_value(view, at(1, 0), "Y", window, cx);
        view.start_editing(at(1, 0), window, cx);
        let editor = view.cell_editor.as_ref().expect("open").editor.clone();
        let reopened = editor.read(cx).text(cx);
        editor.update(cx, |editor, cx| editor.set_text("y", window, cx));
        view.commit_edit(window, cx);
        reopened
    });
    settle(&mut preview.cx);
    assert_eq!(reopened, "Y");
    assert_eq!(preview.text(), "a,b\nX,\ny,2\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_value_typed_over_one_that_an_undo_leaves_in_doubt_is_written(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;

    preview.now(|view, window, cx| {
        type_value(view, at(2, 1), "0", window, cx);
        type_value(view, at(0, 0), "X", window, cx);
        type_value(view, at(1, 0), "Y", window, cx);
        view.undo(window, cx);
        type_value(view, at(0, 0), "x", window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,b\nx,1\ny,2\nz,0\n");
    preview.keys("secondary-z");
    assert_eq!(preview.text(), "a,b\nX,1\ny,2\nz,0\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn an_undo_of_a_refused_write_takes_nothing_else_back(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "7", window, cx);
        type_value(view, at(2, 1), "refused", window, cx);
        view.undo(window, cx);
        view.redo(window, cx);
        view.undo(window, cx);
    });
    let start = preview.text().find("z,3").expect("the row is there");
    preview.type_elsewhere_unparsed(start..start + 1, "Z");
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,b\nx,7\ny,2\nZ,3\n");
    assert!(preview.was_handed_back_a_value());
}

#[gpui::test]
async fn what_waits_follows_the_tables_own_rows_and_columns(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;

    preview.now(|view, window, cx| {
        let operations = [
            (TableOperation::InsertRowAbove, 2),
            (TableOperation::InsertColumnLeft, 1),
            (TableOperation::MoveRowDown, 2),
            (TableOperation::DeleteRow, 1),
        ];
        let targets = operations.map(|(_, record)| view.record_target(record).expect("a row"));
        for ((operation, _), target) in operations.into_iter().zip(&targets) {
            view.perform(operation, target, Some(AnyColumn(1)), window, cx);
        }
        type_value(view, at(1, 1), "7", window, cx);
        view.start_editing(at(2, 1), window, cx);
        let editor = view.cell_editor.as_ref().expect("open").editor.clone();
        editor.update(cx, |editor, cx| editor.set_text("8", window, cx));
    });
    settle(&mut preview.cx);
    preview.now(|view, window, cx| {
        view.commit_edit(window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,,b\n,,\nz,,8\ny,,7\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_menu_opened_on_a_row_just_typed_in_acts_on_it(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;

    preview.now(|view, window, cx| {
        type_value(view, at(1, 1), "7", window, cx);
        let row = Some(DisplayRow(1));
        view.deploy_context_menu(point(px(9.), px(9.)), row, None, window, cx);
    });
    settle(&mut preview.cx);
    preview.keys("end enter");

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,b\nx,1\nz,3\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_move_asked_for_right_after_a_value_is_typed_is_made(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;

    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "7", window, cx);
        view.move_selected(TableOperation::MoveRowDown, window, cx);
        // A held key repeats faster than the table shows what it did.
        view.move_selected(TableOperation::MoveRowDown, window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,b\ny,2\nx,7\nz,3\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn an_undo_of_a_column_move_in_a_large_file_clears_the_sort(cx: &mut TestAppContext) {
    let mut preview = open_as_large("a,a,b\n1,9,5\n2,8,6\n", cx).await;
    preview.click("csv-sort-0");

    // The sort goes with its column, and stays while cells alone are taken back.
    preview.now(|view, window, cx| {
        let target = view.record_target(0).expect("the header");
        let column = Some(AnyColumn(0));
        view.perform(TableOperation::MoveColumnRight, &target, column, window, cx);
        type_value(view, at(0, 2), "7", window, cx);
        view.undo(window, cx);
    });
    settle(&mut preview.cx);
    assert_eq!(preview.text(), "a,a,b\n9,1,5\n8,2,6\n");
    assert_eq!(preview.sorted_column(), Some(1));

    preview.now(|view, window, cx| view.undo(window, cx));
    settle(&mut preview.cx);
    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), "a,a,b\n1,9,5\n2,8,6\n");
    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn several_undos_shown_at_once_clear_the_sort_of_a_moved_column(cx: &mut TestAppContext) {
    let content = "a,a,a\n1,9,5\n2,8,6\n";
    let mut preview = open_as_large(content, cx).await;
    for column in [0, 1] {
        preview.now(|view, window, cx| {
            let target = view.record_target(0).expect("the header");
            let column = Some(AnyColumn(column));
            view.perform(TableOperation::MoveColumnRight, &target, column, window, cx);
        });
        settle(&mut preview.cx);
    }
    preview.click("csv-sort-2");

    preview.now(|view, window, cx| {
        view.undo(window, cx);
        view.undo(window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), content);
    assert_eq!(preview.sorted_column(), None);
}

/// Has one write waiting for the table to show another.
fn leave_a_write_waiting(preview: &mut Preview) {
    preview.now(|view, window, cx| {
        type_value(view, at(0, 1), "7", window, cx);
        type_value(view, at(1, 1), "waiting", window, cx);
    });
}

#[gpui::test]
async fn a_save_fails_when_a_write_that_waited_is_refused(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;
    leave_a_write_waiting(&mut preview);
    let saving = preview.save_now();
    let start = preview.text().find("y,2").expect("the row is there");
    preview.type_elsewhere_unparsed(start..start + 1, "Y");

    assert!(saving.await.is_err());
    assert_eq!(preview.saved("people.csv").await, LETTERS);
    assert!(preview.was_handed_back_a_value());

    preview.save_now().await.expect("the file is saved");
    assert_eq!(preview.saved("people.csv").await, "a,b\nx,7\nY,2\nz,3\n");
    preview.assert_not_parsed_here();
}

#[gpui::test]
async fn an_autosave_waits_for_what_waits(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;
    leave_a_write_waiting(&mut preview);
    let project = preview
        .workspace
        .read_with(&preview.cx, |workspace, _| workspace.project().clone());
    let options = SaveOptions {
        autosave: true,
        ..SaveOptions::default()
    };
    let saving = preview.now(move |view, window, cx| {
        // Still being typed, so not part of what is saved.
        view.start_editing(at(2, 1), window, cx);
        view.save(options, project, window, cx)
    });
    saving.await.expect("the file is saved");

    preview.assert_not_parsed_here();
    assert_eq!(
        preview.saved("people.csv").await,
        "a,b\nx,7\ny,waiting\nz,3\n"
    );
}

#[gpui::test]
async fn a_write_that_waits_is_handed_back_when_the_table_is_closed(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;
    leave_a_write_waiting(&mut preview);
    preview.assert_not_parsed_here();
    let Preview {
        workspace,
        view,
        editor,
        mut cx,
        ..
    } = preview;
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.active_pane().update(cx, |pane, cx| {
            pane.remove_item(view.entity_id(), false, false, window, cx);
        });
        drop(view);
    });
    settle(&mut cx);

    let text = editor.read_with(&cx, |editor, cx| editor.text(cx));
    assert_eq!(text, "a,b\nx,7\ny,2\nz,3\n");
    let notices = workspace.read_with(&cx, |workspace, _| workspace.notification_ids());
    assert!(
        matches!(notices.as_slice(), [NotificationId::Composite(..)]),
        "{notices:?}"
    );
}

#[gpui::test]
async fn a_write_that_waits_is_handed_back_when_the_file_is_reloaded(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;
    leave_a_write_waiting(&mut preview);
    let project = preview
        .workspace
        .read_with(&preview.cx, |workspace, _| workspace.project().clone());
    let reloading = preview.now(|view, window, cx| view.reload(project, window, cx));
    reloading.await.expect("the file is read again");
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), LETTERS);
    assert!(preview.was_handed_back_a_value());
    assert_eq!(preview.shown(1), ["1", "2", "3"], "and the table goes on");
    assert!(!preview.is_dirty());
}

#[gpui::test]
async fn a_write_that_waits_is_refused_once_the_file_is_read_only(cx: &mut TestAppContext) {
    let mut preview = open_as_large(LETTERS, cx).await;
    leave_a_write_waiting(&mut preview);
    preview.assert_not_parsed_here();
    preview.set_capability(Capability::Read);

    assert_eq!(preview.text(), "a,b\nx,7\ny,2\nz,3\n");
    assert!(preview.was_handed_back_a_value());
}

/// What a write waits for off the UI thread.
#[derive(Clone, Copy, PartialEq)]
enum Work {
    Parse,
    Check,
}

/// Has a write wait, and a save after it, while something is appended each time `overtaken` is
/// done and the table is still to hear of it, so that it never comes in time.
async fn write_to_a_file_that_keeps_changing(
    overtaken: Work,
    delimiter: Option<Delimiter>,
    cx: &mut TestAppContext,
) {
    /// More than the table puts up with.
    const MOST_CHANGES: usize = 20;

    let mut preview = open_as_large("a\nx\ny\nz\n", cx).await;
    preview.now(|view, window, cx| view.pick_delimiter(delimiter, window, cx));
    settle(&mut preview.cx);
    // Only a debounce would need the clock, and advancing that runs all there is to run at once.
    preview.now(|view, _, _| view.last_parse_end_time = None);
    preview.type_elsewhere_unparsed(8..8, "n\n");
    preview.now(|view, window, cx| type_value(view, at(1, 0), "waiting", window, cx));
    let saving = preview.save_now();

    let mut changes = 0;
    let mut parsed = PARSED_IN_BACKGROUND.get();
    // One task at a time: what the background has done is told to the table by another.
    while changes < MOST_CHANGES
        && preview.now(|view, _, _| view.waiting.is_running())
        && preview.cx.executor().tick()
    {
        if parsed == PARSED_IN_BACKGROUND.get() {
            continue;
        }
        parsed = PARSED_IN_BACKGROUND.get();
        // A check is made on a table that is up to date.
        let is_check = !preview.now(|view, _, cx| view.is_behind(cx));
        if is_check == (overtaken == Work::Check) {
            let end = preview.text().len();
            preview.type_elsewhere_unparsed(end..end, "n\n");
            changes += 1;
        }
    }

    assert!(
        preview.was_handed_back_a_value(),
        "after {changes} changes: {:?}",
        preview.text()
    );
    assert_eq!(changes, MAX_OVERTAKEN);
    assert!(saving.await.is_err());
    settle(&mut preview.cx);
    preview.assert_not_parsed_here();
    let unwritten = format!("a\nx\ny\nz\nn\n{}", "n\n".repeat(changes));
    assert_eq!(preview.text(), unwritten);
    assert_eq!(preview.shown(0).len(), 4 + changes, "the table goes on");

    preview.now(|view, window, cx| type_value(view, at(1, 0), "again", window, cx));
    settle(&mut preview.cx);
    assert_eq!(preview.text(), unwritten.replace("\ny\n", "\nagain\n"));
}

#[gpui::test]
async fn a_write_does_not_wait_forever_for_a_file_that_keeps_changing(cx: &mut TestAppContext) {
    write_to_a_file_that_keeps_changing(Work::Parse, None, cx).await;
}

/// The comma it is opened with is not the delimiter in use, so the write is checked as well.
#[gpui::test]
async fn a_write_that_is_checked_does_not_wait_forever_either(cx: &mut TestAppContext) {
    write_to_a_file_that_keeps_changing(Work::Check, Some(Delimiter::Pipe), cx).await;
}

#[gpui::test]
async fn a_cell_opened_after_picking_a_delimiter_is_not_written_by_the_old_one(
    cx: &mut TestAppContext,
) {
    let content = "a,b;c\nx,1;2\n";
    let mut preview = open_as_large(content, cx).await;

    preview.now(|view, window, cx| {
        view.pick_delimiter(Some(Delimiter::Semicolon), window, cx);
        type_value(view, at(0, 1), "typed", window, cx);
    });
    settle(&mut preview.cx);

    preview.assert_not_parsed_here();
    assert_eq!(preview.text(), content);
    assert!(preview.was_handed_back_a_value());
    assert_eq!(preview.shown(1), ["2"], "the picked delimiter is in use");
}

/// Something the user does, with the row and the column told by their names.
#[derive(Clone, Debug)]
enum Act {
    Type(String, &'static str, &'static str),
    Clear(String, &'static str),
    Row(TableOperation, String),
    Column(TableOperation, &'static str),
    Undo,
    Redo,
}

impl Act {
    fn random(random: &mut Random) -> Self {
        let mut pick = |choices: &[&'static str]| choices[random.below(choices.len())];
        let row = pick(&["r0", "r1", "r2", "r3", "r4"]).to_string();
        let column = pick(&["b", "c", "d"]);
        let value = pick(&["", "p;q;r", "v", "w,\"x", "two\nlines"]);
        let mut choose = |choices: &[TableOperation]| choices[random.below(choices.len())];
        let row_operation = choose(&[
            TableOperation::InsertRowAbove,
            TableOperation::InsertRowBelow,
            TableOperation::DeleteRow,
            TableOperation::MoveRowUp,
            TableOperation::MoveRowDown,
        ]);
        let column_operation = choose(&[
            TableOperation::InsertColumnLeft,
            TableOperation::InsertColumnRight,
            TableOperation::DeleteColumn,
            TableOperation::MoveColumnLeft,
            TableOperation::MoveColumnRight,
        ]);
        match random.below(12) {
            0..=4 => Act::Type(row, column, value),
            5 => Act::Clear(row, column),
            6 | 7 => Act::Row(row_operation, row),
            8 => Act::Column(column_operation, column),
            9 | 10 => Act::Undo,
            _ => Act::Redo,
        }
    }

    /// False when the row or the column is not shown.
    fn perform(
        &self,
        view: &mut CsvPreviewView,
        window: &mut Window,
        cx: &mut Context<CsvPreviewView>,
    ) -> bool {
        let records = &view.engine.contents.records;
        let column_named = |name: &str| {
            let header = records.first()?;
            header.fields.iter().position(|field| field.value == name)
        };
        let row_named = |name: &str| {
            let column = column_named("id")?;
            records
                .iter()
                .position(|record| record.fields.get(column).is_some_and(|id| id.value == name))
        };
        let cell = |view: &CsvPreviewView, row: Option<usize>, column: Option<usize>| {
            view.cell_at(row?, AnyColumn(column?))
        };
        match self {
            Act::Type(row, column, value) => {
                let (row, column) = (row_named(row), column_named(column));
                let Some(cell) = cell(view, row, column) else {
                    return false;
                };
                type_value(view, cell, value, window, cx);
            }
            Act::Clear(row, column) => {
                let (row, column) = (row_named(row), column_named(column));
                let Some(cell) = cell(view, row, column) else {
                    return false;
                };
                view.select_cell(cell, window, cx);
                view.clear_selected_cell(window, cx);
            }
            Act::Row(operation, row) => {
                let Some(target) = row_named(row).and_then(|row| view.record_target(row)) else {
                    return false;
                };
                view.perform(*operation, &target, None, window, cx);
            }
            Act::Column(operation, column) => {
                let Some(column) = column_named(column) else {
                    return false;
                };
                let target = view.record_target(0).expect("the header");
                view.perform(*operation, &target, Some(AnyColumn(column)), window, cx);
            }
            Act::Undo => view.undo(window, cx),
            Act::Redo => view.redo(window, cx),
        }
        true
    }
}

/// Whatever is asked for before the table has caught up leaves the file as it would be had each
/// thing been waited for.
#[gpui::test]
async fn acting_faster_than_the_table_catches_up_changes_nothing_in_the_file(
    cx: &mut TestAppContext,
) {
    const SEEDS: u64 = 40;
    let content = "id,b,c,d\nr0,1,2,3\nr1,\"4\",5\nr2,6,\"7,8\",9\nr3,,,\nr4,10,11,12\n";
    let mut preview = open_preview("random.csv", content, cx).await;
    let mut compared = 0;

    for seed in 1..=SEEDS {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let is_sorted = random.below(3) == 0;
        let has_history = seed % 2 == 0;
        let start_over = |preview: &mut Preview, parsed_here_bytes| {
            settle(&mut preview.cx);
            preview.now(|view, _, _| {
                view.parsed_here_bytes = parsed_here_bytes;
                view.engine.applied_sorting = None;
            });
            preview.replace_text(content);
            preview.now(|view, _, _| {
                view.engine.applied_sorting = is_sorted.then_some(AppliedSorting {
                    col_idx: AnyColumn(1),
                    direction: SortDirection::Desc,
                });
                view.apply_sort();
            });
            preview.told();
        };

        start_over(&mut preview, None);
        let mut acts = Vec::new();
        let (mut done, mut undone) = (0, 0);
        for _ in 0..14 {
            let act = Act::random(&mut random);
            let is_possible = match act {
                Act::Undo => has_history && done > 0,
                Act::Redo => has_history && undone > 0,
                _ => true,
            };
            let before = preview.text();
            if !is_possible || !preview.now(|view, window, cx| act.perform(view, window, cx)) {
                continue;
            }
            settle(&mut preview.cx);
            if preview.told() {
                assert_eq!(preview.text(), before);
                continue;
            }
            match act {
                Act::Undo => (done, undone) = (done - 1, undone + 1),
                Act::Redo => (done, undone) = (done + 1, undone - 1),
                _ if preview.text() != before => (done, undone) = (done + 1, 0),
                _ => {}
            }
            acts.push(act);
        }
        let expected = preview.text();

        start_over(&mut preview, Some(0));
        preview.parsed_here();
        for act in &acts {
            match random.below(4) {
                0 => settle(&mut preview.cx),
                1 => {}
                _ => {
                    for _ in 0..random.below(8) {
                        preview.cx.executor().tick();
                    }
                }
            }
            if !preview.now(|view, window, cx| act.perform(view, window, cx)) {
                settle(&mut preview.cx);
                assert!(
                    preview.now(|view, window, cx| act.perform(view, window, cx)),
                    "seed {seed}: {act:?} is not possible in {acts:?}"
                );
            }
        }
        settle(&mut preview.cx);
        assert!(
            preview.parsed_here() < content.len() / 2,
            "seed {seed}: parsed on the UI thread"
        );
        // An undo says nothing of the rows and columns it moves, so what was pointed at before the
        // table showed it can be refused, and is told.
        if preview.notification_count() > 0 {
            assert!(has_history, "seed {seed}: refused for no reason: {acts:?}");
            continue;
        }
        assert_eq!(preview.text(), expected, "seed {seed}: {acts:?}");
        compared += 1;
    }
    assert!(compared > SEEDS * 2 / 3, "only {compared} were compared");
}
