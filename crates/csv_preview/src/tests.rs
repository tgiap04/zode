//! Drives the table the way a user does, through the real default keymap, and checks what
//! reaches the buffer.

use std::{cell::Cell, sync::Arc, time::Duration};

use editor::Editor;
use gpui::{
    Bounds, Context, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    TestAppContext, UpdateGlobal as _, VisualTestContext, Window,
};
use language::Capability;
use project::{FakeFs, Fs as _, Project};
use serde_json::json;
use util::{path, rel_path::rel_path};
use workspace::{
    AppState, Item as _, MultiWorkspace, Workspace,
    item::{ItemEvent, SaveOptions},
    notifications::NotificationId,
};

use crate::{
    CsvPreviewView, OpenPreview, OpenPreviewToTheSide,
    delimiter::Delimiter,
    selection::{CellPosition, Movement},
    table_data_engine::sorting_by_column::{AppliedSorting, SortDirection},
    table_writes::TableOperation,
    types::{AnyColumn, DisplayRow},
};

mod filter_keys;
mod large_files;
mod links;
mod moves;
mod random_edits;
mod shown_rows;
mod table_gaps;

thread_local! {
    static IS_IN_BACKGROUND: Cell<bool> = const { Cell::new(false) };
    static LONGEST_PARSED_HERE: Cell<usize> = const { Cell::new(0) };
    static PARSED_IN_BACKGROUND: Cell<usize> = const { Cell::new(0) };
}

/// Lasts for as long as work is done that the application does off the UI thread.
pub(crate) struct BackgroundWork;

impl BackgroundWork {
    pub(crate) fn begin() -> Self {
        IS_IN_BACKGROUND.set(true);
        Self
    }
}

impl Drop for BackgroundWork {
    fn drop(&mut self) {
        IS_IN_BACKGROUND.set(false);
    }
}

/// Called with the length of every text that is parsed.
pub(crate) fn note_parse(length: usize) {
    if IS_IN_BACKGROUND.get() {
        PARSED_IN_BACKGROUND.set(PARSED_IN_BACKGROUND.get() + 1);
    } else {
        LONGEST_PARSED_HERE.set(LONGEST_PARSED_HERE.get().max(length));
    }
}

struct Preview {
    workspace: Entity<Workspace>,
    view: Entity<CsvPreviewView>,
    editor: Entity<Editor>,
    fs: Arc<FakeFs>,
    cx: VisualTestContext,
}

async fn open_preview(file_name: &'static str, content: &str, cx: &mut TestAppContext) -> Preview {
    cx.update(|cx| {
        AppState::test(cx);
        editor::init(cx);
        crate::init(cx);
        let bindings = settings::KeymapFile::load_asset_allow_partial_failure(
            settings::DEFAULT_KEYMAP_PATH,
            cx,
        )
        .expect("the default keymap loads");
        cx.bind_keys(bindings);
    });

    let fs = FakeFs::new(cx.executor());
    let mut tree = serde_json::Map::new();
    tree.insert(file_name.to_string(), json!(content));
    fs.insert_tree(path!("/dir"), tree.into()).await;
    let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let mut cx = cx.clone();
    let workspace = multi_workspace.read_with(&cx, |multi_workspace, _| {
        multi_workspace.workspace().clone()
    });
    let worktree_id = project.read_with(&cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .expect("one worktree")
            .read(cx)
            .id()
    });
    let editor = workspace
        .update_in(&mut cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path(file_name)), None, true, window, cx)
        })
        .await
        .expect("the file opens")
        .downcast::<Editor>()
        .expect("in an editor");
    cx.run_until_parked();
    cx.dispatch_action(OpenPreview);
    settle(&mut cx);
    let view = workspace
        .read_with(&cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<CsvPreviewView>())
        })
        .expect("the preview is the active tab");

    Preview {
        workspace,
        view,
        editor,
        fs,
        cx,
    }
}

/// Lets a debounced re-parse run as well.
fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
}

impl Preview {
    fn text(&mut self) -> String {
        self.editor
            .read_with(&self.cx, |editor, cx| editor.text(cx))
    }

    fn keys(&mut self, keystrokes: &str) {
        self.cx.simulate_keystrokes(keystrokes);
        settle(&mut self.cx);
    }

    fn input(&mut self, text: &str) {
        self.cx.simulate_input(text);
        settle(&mut self.cx);
    }

    /// A view replayed from the frame cache records no test bounds, so draw it afresh first.
    fn bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
        self.cx.debug_bounds(selector)
    }

    /// An edit made to the buffer behind the table's back.
    fn type_elsewhere(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.editor.update(&mut self.cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(range, text)], None, cx);
            });
        });
        settle(&mut self.cx);
    }

    /// Edits the buffer and leaves the table showing what it showed before.
    fn type_elsewhere_unparsed(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.editor.update(&mut self.cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(range, text)], None, cx);
            });
        });
    }

    /// Runs `update` on the table without letting anything scheduled by it run.
    fn now<T>(
        &mut self,
        update: impl FnOnce(&mut CsvPreviewView, &mut Window, &mut Context<CsvPreviewView>) -> T,
    ) -> T {
        self.view.update_in(&mut self.cx, update)
    }

    fn notification_count(&mut self) -> usize {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.notification_ids().len())
    }

    fn save_now(&mut self) -> gpui::Task<anyhow::Result<()>> {
        let project = self
            .workspace
            .read_with(&self.cx, |workspace, _| workspace.project().clone());
        self.now(move |view, window, cx| view.save(SaveOptions::default(), project, window, cx))
    }

    fn set_capability(&mut self, capability: Capability) {
        self.editor.update(&mut self.cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            buffer.update(cx, |buffer, cx| {
                buffer.set_capability(capability, cx);
            });
        });
        settle(&mut self.cx);
    }

    fn mouse(&mut self, selector: &'static str, button: MouseButton, click_count: usize) {
        let position = self
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"))
            .center();
        self.cx.simulate_event(MouseDownEvent {
            position,
            button,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        self.cx.simulate_event(MouseUpEvent {
            position,
            button,
            modifiers: Modifiers::default(),
            click_count,
        });
        settle(&mut self.cx);
    }

    fn click(&mut self, selector: &'static str) {
        self.mouse(selector, MouseButton::Left, 1);
    }

    fn double_click(&mut self, selector: &'static str) {
        self.mouse(selector, MouseButton::Left, 1);
        self.mouse(selector, MouseButton::Left, 2);
    }

    fn right_click(&mut self, selector: &'static str) {
        self.mouse(selector, MouseButton::Right, 1);
    }

    fn on_screen(&mut self, selector: &'static str) -> bool {
        self.bounds(selector).is_some()
    }

    /// What the table's own copy puts on the clipboard: the selected cell's text.
    fn copied(&mut self) -> Option<String> {
        self.cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            "nothing copied".to_string(),
        ));
        self.keys("secondary-c");
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn column_count(&mut self) -> usize {
        self.view
            .read_with(&self.cx, |view, _| view.engine.contents.number_of_cols)
    }

    fn sorted_column(&mut self) -> Option<usize> {
        self.view.read_with(&self.cx, |view, _| {
            view.engine.applied_sorting.map(|sorting| sorting.col_idx.0)
        })
    }

    async fn saved(&mut self, file_name: &str) -> String {
        self.fs
            .load(&std::path::Path::new(path!("/dir")).join(file_name))
            .await
            .expect("the file is readable")
    }

    fn is_dirty(&mut self) -> bool {
        self.view.read_with(&self.cx, |view, cx| view.is_dirty(cx))
    }
}

const PEOPLE: &str = "name,age\nann,30\nbob,41\n";

fn at(row: usize, column: usize) -> CellPosition {
    CellPosition::new(Some(DisplayRow(row)), AnyColumn(column))
}

#[gpui::test]
async fn a_tsv_file_opens_as_a_table(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.tsv", "name\tage\nann,a\t30\n", cx).await;

    assert_eq!(preview.column_count(), 2);
    preview.click("csv-cell-0-0");
    assert_eq!(preview.copied().as_deref(), Some("ann,a"));
}

#[gpui::test]
async fn committing_a_cell_changes_only_that_field(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-1");
    preview.keys("enter");
    assert!(preview.on_screen("csv-cell-editor"));
    preview.input("31");
    preview.keys("enter");

    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.text(), "name,age\nann,31\nbob,41\n");
    assert_eq!(preview.copied().as_deref(), Some("41"), "moved down");
}

#[gpui::test]
async fn an_unchanged_or_cancelled_edit_writes_nothing(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name,age\n\"ann\",30\n", cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.keys("enter");
    assert!(!preview.is_dirty());

    preview.click("csv-cell-0-0");
    preview.keys("f2");
    preview.input("zed");
    preview.keys("escape");

    assert!(!preview.on_screen("csv-cell-editor"));
    assert!(!preview.is_dirty());
    assert_eq!(preview.text(), "name,age\n\"ann\",30\n");
}

#[gpui::test]
async fn tab_commits_and_shift_enter_adds_a_line(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("a");
    preview.keys("shift-enter");
    preview.input("b");
    preview.keys("tab");
    assert_eq!(preview.text(), "name,age\n\"a\nb\",30\nbob,41\n");
    assert_eq!(preview.copied().as_deref(), Some("30"), "moved right");

    preview.keys("enter");
    preview.input("7");
    preview.keys("shift-tab");
    assert_eq!(preview.text(), "name,age\n\"a\nb\",7\nbob,41\n");
    assert_eq!(preview.copied().as_deref(), Some("a\nb"), "moved left");
}

#[gpui::test]
async fn double_click_edits_and_losing_focus_commits(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.double_click("csv-cell-1-0");
    preview.input("cara");
    preview.click("csv-cell-0-1");

    assert_eq!(preview.text(), "name,age\nann,30\ncara,41\n");
    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.copied().as_deref(), Some("30"));
}

#[gpui::test]
async fn a_header_can_be_edited(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.double_click("csv-header-1");
    preview.input("years");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,years\nann,30\nbob,41\n");
}

#[gpui::test]
async fn a_missing_cell_pads_its_record(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b,c\nd\n", cx).await;

    preview.click("csv-cell-0-2");
    preview.keys("enter");
    preview.input("x");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b,c\nd,,x\n");
}

#[gpui::test]
async fn editing_while_sorted_changes_the_row_on_screen(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name\nbob\nann\n", cx).await;
    preview.click("csv-sort-0");
    assert_eq!(preview.sorted_column(), Some(0));

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");
    preview.keys("enter");

    assert_eq!(preview.text(), "name\nbob\namy\n");
}

#[gpui::test]
async fn keys_move_the_selection_and_clear_cells(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("right");
    assert_eq!(preview.copied().as_deref(), Some("30"));
    preview.keys("down");
    assert_eq!(preview.copied().as_deref(), Some("41"));
    preview.keys("down right");
    assert_eq!(preview.copied().as_deref(), Some("41"), "clamped");
    preview.keys("home");
    assert_eq!(preview.copied().as_deref(), Some("bob"));
    preview.keys("end");
    assert_eq!(preview.copied().as_deref(), Some("41"));
    preview.keys("shift-tab up up");
    assert_eq!(preview.copied().as_deref(), Some("name"), "the header");
    preview.keys("down tab");
    assert_eq!(preview.copied().as_deref(), Some("30"));

    preview.keys("delete");
    assert_eq!(preview.text(), "name,age\nann,\nbob,41\n");
    preview.keys("left backspace");
    assert_eq!(preview.text(), "name,age\n,\nbob,41\n");

    preview.keys("escape");
    assert_eq!(preview.copied().as_deref(), Some("nothing copied"));
}

#[gpui::test]
async fn undo_redo_and_save_work_from_the_table(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("delete");
    preview.keys("down delete");
    assert_eq!(preview.text(), "name,age\n,30\n,41\n");
    assert!(preview.is_dirty());

    preview.keys("secondary-z");
    assert_eq!(preview.text(), "name,age\n,30\nbob,41\n");
    preview.keys("secondary-shift-z");
    assert_eq!(preview.text(), "name,age\n,30\n,41\n");

    preview.keys("secondary-s");
    assert!(!preview.is_dirty());
    let saved = preview
        .fs
        .load(path!("/dir/people.csv").as_ref())
        .await
        .expect("the file is readable");
    assert_eq!(saved, "name,age\n,30\n,41\n");
}

#[gpui::test]
async fn saving_commits_the_cell_still_being_edited(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");
    assert!(preview.is_dirty(), "an uncommitted change counts");
    preview.keys("secondary-s");

    let saved = preview
        .fs
        .load(path!("/dir/people.csv").as_ref())
        .await
        .expect("the file is readable");
    assert_eq!(saved, "name,age\namy,30\nbob,41\n");
}

#[gpui::test]
async fn one_undo_reverts_a_column_delete(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.right_click("csv-cell-0-1");
    preview.keys("end enter");
    assert_eq!(preview.text(), "name\nann\nbob\n");
    assert_eq!(preview.column_count(), 1);

    preview.keys("secondary-z");
    assert_eq!(preview.text(), PEOPLE);
}

#[gpui::test]
async fn the_menu_inserts_and_deletes_rows_and_columns(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.right_click("csv-cell-0-0");
    preview.keys("home down enter");
    assert_eq!(preview.text(), "name,age\nann,30\n,\nbob,41\n");

    preview.right_click("csv-row-1");
    preview.keys("end enter");
    assert_eq!(preview.text(), PEOPLE, "a row number offers only rows");

    preview.right_click("csv-header-0");
    preview.keys("end up up enter");
    assert_eq!(preview.text(), ",name,age\n,ann,30\n,bob,41\n");
}

#[gpui::test]
async fn a_read_only_buffer_is_not_written(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.set_capability(Capability::Read);

    preview.double_click("csv-cell-0-0");
    assert!(!preview.on_screen("csv-cell-editor"));
    preview.keys("delete");
    preview.keys("enter");
    preview.right_click("csv-cell-0-0");
    assert!(!preview.on_screen("csv-context-menu"));
    assert_eq!(preview.text(), PEOPLE);
}

#[gpui::test]
async fn a_commit_is_refused_once_the_buffer_turns_read_only(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.set_capability(Capability::Read);
    preview.keys("enter");

    assert_eq!(preview.text(), PEOPLE);
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn a_change_elsewhere_in_the_row_refuses_the_typed_value_until_the_cell_is_reopened(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("mine");
    preview.type_elsewhere(13..15, "99");
    assert!(preview.on_screen("csv-cell-editor"));
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nann,99\nbob,41\n");
    // A notice's text cannot be read from here. Only one that holds a typed value gets an id
    // of its own, so the id says the value was kept.
    let notices = preview
        .workspace
        .read_with(&preview.cx, |workspace, _| workspace.notification_ids());
    assert!(
        matches!(notices.as_slice(), [NotificationId::Composite(..)]),
        "{notices:?}"
    );

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("mine");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nmine,99\nbob,41\n");
    assert_eq!(preview.notification_count(), 1, "nothing more is said");
}

#[gpui::test]
async fn a_field_changed_underneath_the_editor_is_not_overwritten(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("31");
    preview.type_elsewhere(13..15, "99");
    assert!(
        preview.on_screen("csv-cell-editor"),
        "what was typed is still there"
    );
    preview.keys("enter");

    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.text(), "name,age\nann,99\nbob,41\n");
    assert_eq!(preview.notification_count(), 1, "and it is reported");
    preview.keys("up");
    assert_eq!(
        preview.copied().as_deref(),
        Some("99"),
        "the table has the keys"
    );
}

#[gpui::test]
async fn a_row_deleted_underneath_the_editor_reports_what_was_typed(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("mine");
    preview.type_elsewhere(9..16, "");

    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.text(), "name,age\nbob,41\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn saving_fails_when_the_typed_value_cannot_be_written(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("31");
    preview.type_elsewhere(13..15, "99");
    let saved = preview.save_now().await;

    assert!(saved.is_err(), "the typed value is not in the file");
}

#[gpui::test]
async fn an_edit_follows_its_row_when_rows_are_added_above(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-1-0");
    preview.keys("enter");
    preview.input("mine");
    preview.type_elsewhere(9..9, "zoe,1\n");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nzoe,1\nann,30\nmine,41\n");
}

#[gpui::test]
async fn the_selection_is_kept_in_view(cx: &mut TestAppContext) {
    let columns = 30;
    let header = vec!["h"; columns].join(",");
    let row = vec!["v"; columns].join(",");
    let content = format!("{header}\n{}", format!("{row}\n").repeat(200));
    let mut preview = open_preview("wide.csv", &content, cx).await;

    preview.click("csv-cell-0-0");
    for _ in 0..80 {
        preview.cx.simulate_keystrokes("down");
    }
    assert!(preview.on_screen("csv-cell-80-0"), "scrolled down to it");

    preview.keys("end");
    let window_width = preview.cx.update(|window, _| window.viewport_size().width);
    let cell = preview.bounds("csv-cell-80-29").expect("the last column");
    assert!(
        cell.right() <= window_width,
        "scrolled right to it: {cell:?}"
    );

    preview.keys("home");
    let cell = preview.bounds("csv-cell-80-0").expect("the first column");
    assert!(cell.left() >= gpui::px(0.), "scrolled back: {cell:?}");
}

#[gpui::test]
async fn a_change_on_disk_is_reported_and_can_be_reloaded(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("delete");

    preview
        .fs
        .save(
            path!("/dir/people.csv").as_ref(),
            &"name,age\neve,1\n".into(),
            Default::default(),
        )
        .await
        .expect("the file is writable");
    settle(&mut preview.cx);
    let has_conflict = preview
        .view
        .read_with(&preview.cx, |view, cx| view.has_conflict(cx));
    assert!(has_conflict);

    preview.keys("secondary-s");
    preview.cx.simulate_prompt_answer("Discard");
    settle(&mut preview.cx);
    assert_eq!(preview.text(), "name,age\neve,1\n");
    assert!(!preview.is_dirty());
}

impl Preview {
    fn close_tab_of(&mut self, item_id: gpui::EntityId) {
        let workspace = self.workspace.clone();
        workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.close_item_by_id(item_id, workspace::SaveIntent::Close, window, cx)
                })
            })
            .detach();
        settle(&mut self.cx);
    }
}

/// A value that is not in the buffer yet is asked about, even with the file open elsewhere.
async fn close_mid_edit(answer: &str, cx: &mut TestAppContext) -> String {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.close_tab_of(preview.view.entity_id());
    assert!(preview.cx.has_pending_prompt());
    preview.cx.simulate_prompt_answer(answer);
    settle(&mut preview.cx);
    preview.text()
}

#[gpui::test]
async fn closing_the_table_mid_edit_and_saving_keeps_the_typed_value(cx: &mut TestAppContext) {
    assert_eq!(
        close_mid_edit("Save", cx).await,
        "name,age\namy,30\nbob,41\n"
    );
}

#[gpui::test]
async fn closing_the_table_mid_edit_without_saving_drops_the_typed_value(cx: &mut TestAppContext) {
    assert_eq!(close_mid_edit("Don't Save", cx).await, PEOPLE);
}

#[gpui::test]
async fn closing_the_table_mid_edit_of_a_dirty_file_keeps_the_value_unasked(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-1-0");
    preview.keys("delete");
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.close_tab_of(preview.view.entity_id());

    assert!(
        !preview.cx.has_pending_prompt(),
        "the editor tab holds the unsaved file"
    );
    assert_eq!(preview.text(), "name,age\namy,30\n,41\n");
}

#[gpui::test]
async fn closing_the_last_holder_of_the_file_mid_edit_asks_to_save(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.close_tab_of(preview.editor.entity_id());
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.close_tab_of(preview.view.entity_id());
    assert!(
        preview.cx.has_pending_prompt(),
        "the typed value is at stake"
    );
    preview.cx.simulate_prompt_answer("Save");
    settle(&mut preview.cx);

    let saved = preview
        .fs
        .load(path!("/dir/people.csv").as_ref())
        .await
        .expect("the file is readable");
    assert_eq!(saved, "name,age\namy,30\nbob,41\n");
}

#[gpui::test]
async fn empty_cells_and_empty_headers_can_be_clicked(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", ",b\n,x\n", cx).await;

    preview.double_click("csv-cell-0-0");
    preview.input("a");
    preview.keys("enter");
    preview.double_click("csv-header-0");
    preview.input("h");
    preview.keys("enter");

    assert_eq!(preview.text(), "h,b\na,x\n");
}

#[gpui::test]
async fn a_crlf_file_is_saved_with_crlf(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\r\nc,d\r\n", cx).await;

    preview.right_click("csv-cell-0-1");
    preview.keys("home down enter");
    preview.click("csv-cell-1-1");
    preview.keys("enter");
    preview.input("e");
    preview.keys("enter");
    preview.keys("secondary-s");

    let saved = preview
        .fs
        .load(path!("/dir/people.csv").as_ref())
        .await
        .expect("the file is readable");
    assert_eq!(saved, "a,b\r\nc,d\r\n,e\r\n");
}

#[gpui::test]
async fn an_empty_file_and_a_header_alone_take_keys(cx: &mut TestAppContext) {
    let mut preview = open_preview("empty.csv", "", cx).await;
    preview.keys("down right enter delete escape");
    assert_eq!(preview.column_count(), 0);
    assert_eq!(preview.text(), "");
}

#[gpui::test]
async fn a_header_alone_can_be_given_rows(cx: &mut TestAppContext) {
    let mut preview = open_preview("header.csv", "a,b", cx).await;

    preview.click("csv-header-0");
    preview.keys("down down");
    assert_eq!(preview.copied().as_deref(), Some("a"));
    preview.right_click("csv-header-0");
    preview.keys("home down enter");

    assert_eq!(preview.text(), "a,b\n,");
}

#[gpui::test]
async fn the_delimiter_does_not_change_under_the_tables_own_edits(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a;b\n1;2\n", cx).await;

    preview.right_click("csv-cell-0-1");
    preview.keys("end enter");
    assert_eq!(preview.text(), "a\n1\n");
    // With one column left there is no "Delete Column": the last entry is "Insert Column Right".
    preview.right_click("csv-cell-0-0");
    preview.keys("end enter");

    assert_eq!(preview.text(), "a;\n1;\n");
}

#[gpui::test]
async fn the_sort_stays_on_its_column_when_columns_move(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-sort-1");

    // Insert a column to the left of the sorted one, delete it again, then delete the sorted one.
    preview.right_click("csv-header-0");
    preview.keys("end up up enter");
    assert_eq!(preview.sorted_column(), Some(2));
    preview.right_click("csv-header-0");
    preview.keys("end enter");
    assert_eq!(preview.sorted_column(), Some(1));
    preview.right_click("csv-header-1");
    preview.keys("end enter");
    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn closing_the_last_holder_of_an_unsaved_change_asks_to_save(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.close_tab_of(preview.editor.entity_id());
    preview.click("csv-cell-0-0");
    preview.keys("delete");

    preview.close_tab_of(preview.view.entity_id());

    assert!(preview.cx.has_pending_prompt(), "the change is at stake");
}

#[gpui::test]
async fn leaving_an_edit_that_was_scrolled_out_of_view_commits_it(cx: &mut TestAppContext) {
    let content = format!("h\n{}", "v\n".repeat(200));
    let mut preview = open_preview("long.csv", &content, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("typed");

    preview.view.update(&mut preview.cx, |view, cx| {
        view.table_interaction_state
            .read(cx)
            .scroll_handle
            .scroll_to_item(150, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    settle(&mut preview.cx);
    assert!(!preview.on_screen("csv-cell-editor"), "scrolled away");
    preview.click("csv-cell-150-0");

    assert!(
        preview.text().starts_with("h\ntyped\nv\n"),
        "{:?}",
        &preview.text()[..16]
    );
}

#[gpui::test]
async fn saving_a_tsv_keeps_empty_cells_and_new_rows(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.tsv", "a\tb\tc\n1\t2\t\n", cx).await;

    preview.right_click("csv-cell-0-0");
    preview.keys("home down enter");
    preview.keys("secondary-s");

    assert_eq!(
        preview.saved("people.tsv").await,
        "a\tb\tc\n1\t2\t\n\t\t\"\"\n"
    );
}

#[gpui::test]
async fn saving_a_tsv_keeps_a_new_last_column(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.tsv", "a\tb\n1\t2\n", cx).await;

    preview.right_click("csv-cell-0-1");
    preview.keys("end up enter");
    preview.keys("secondary-s");

    assert_eq!(
        preview.saved("people.tsv").await,
        "a\tb\t\"\"\n1\t2\t\"\"\n"
    );
}

#[gpui::test]
async fn saving_from_the_table_changes_nothing_but_the_edit(cx: &mut TestAppContext) {
    let mut preview = open_preview("notes.csv", "a,b\n\"x  \ny\",1", cx).await;

    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("2");
    preview.keys("enter");
    preview.keys("secondary-s");

    assert_eq!(preview.saved("notes.csv").await, "a,b\n\"x  \ny\",2");
}

#[gpui::test]
async fn delete_acts_on_the_row_on_screen_when_the_buffer_has_moved_on(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-1-1");

    preview.type_elsewhere_unparsed(9..9, "zoe,1\n");
    preview.keys("delete");

    assert_eq!(preview.text(), "name,age\nzoe,1\nann,30\nbob,\n");
}

#[gpui::test]
async fn editing_opens_on_the_row_on_screen_when_the_buffer_has_moved_on(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-1-0");

    preview.type_elsewhere_unparsed(9..9, "zoe,1\n");
    preview.keys("enter");
    preview.input("mine");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nzoe,1\nann,30\nmine,41\n");
}

#[gpui::test]
async fn the_menu_acts_on_the_row_on_screen_when_the_buffer_has_moved_on(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    let position = preview
        .bounds("csv-cell-1-0")
        .expect("bob is on screen")
        .center();

    preview.type_elsewhere_unparsed(9..9, "zoe,1\n");
    preview.cx.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Right,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    settle(&mut preview.cx);
    preview.keys("home down down down enter");

    assert_eq!(preview.text(), "name,age\nzoe,1\nann,30\n");
}

#[gpui::test]
async fn a_refused_delete_says_so(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-1");

    preview.type_elsewhere_unparsed(13..15, "99");
    preview.keys("delete");

    assert_eq!(preview.text(), "name,age\nann,99\nbob,41\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn delayed_autosave_leaves_the_cell_being_typed_in_alone(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.workspace.autosave = Some(settings::AutosaveSetting::AfterDelay {
                    milliseconds: 1000.into(),
                });
            });
        });
    });
    settle(&mut preview.cx);

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");
    preview.keys("enter");
    preview.keys("enter");
    preview.input("car");
    preview.cx.executor().advance_clock(Duration::from_secs(2));
    preview.cx.run_until_parked();

    assert!(preview.on_screen("csv-cell-editor"), "still typing");
    assert_eq!(
        preview.saved("people.csv").await,
        "name,age\namy,30\nbob,41\n",
        "what was committed is saved"
    );
    preview.input("a");
    preview.keys("enter");
    assert_eq!(preview.text(), "name,age\namy,30\ncara,41\n");
}

#[gpui::test]
async fn sorting_commits_the_cell_being_edited(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name\nbob\nann\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("zed");

    preview.click("csv-sort-0");

    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.text(), "name\nzed\nann\n");
    preview.click("csv-cell-0-0");
    assert_eq!(preview.copied().as_deref(), Some("ann"), "sorted");
}

#[gpui::test]
async fn save_as_writes_the_cell_still_being_edited(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    let project = preview
        .workspace
        .read_with(&preview.cx, |workspace, _| workspace.project().clone());
    let worktree_id = project.read_with(&preview.cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .expect("one worktree")
            .read(cx)
            .id()
    });
    let path = project::ProjectPath {
        worktree_id,
        path: rel_path("copy.csv").into(),
    };
    let saving = preview.now(|view, window, cx| view.save_as(project, path, window, cx));
    saving.await.expect("the copy is written");

    assert_eq!(
        preview.saved("copy.csv").await,
        "name,age\namy,30\nbob,41\n"
    );
}

#[gpui::test]
async fn undoing_every_operation_restores_the_original_bytes(cx: &mut TestAppContext) {
    let original = "name,age\n\"ann\",30\nbob\n";
    let mut preview = open_preview("people.csv", original, cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("delete");
    preview.right_click("csv-cell-0-0");
    preview.keys("home down enter");
    preview.right_click("csv-cell-0-0");
    preview.keys("end up up enter");
    preview.right_click("csv-cell-0-1");
    preview.keys("end enter");
    preview.right_click("csv-row-0");
    preview.keys("end enter");
    assert_ne!(preview.text(), original);

    preview.keys("secondary-z secondary-z secondary-z secondary-z secondary-z");

    assert_eq!(preview.text(), original);
    preview.keys("secondary-s");
    assert_eq!(preview.saved("people.csv").await, original);
}

#[gpui::test]
async fn a_commit_does_not_re_read_the_file_before_returning(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");

    let shown = preview.now(|view, window, cx| {
        view.clear_selected_cell(window, cx);
        view.cell_value(CellPosition::new(Some(DisplayRow(0)), AnyColumn(0)))
    });

    assert_eq!(shown.as_ref(), "ann", "parsed off the UI thread");
    settle(&mut preview.cx);
    assert_eq!(preview.text(), "name,age\n,30\nbob,41\n");
}

#[gpui::test]
async fn writes_that_outrun_the_parse_all_land(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");

    preview.now(|view, window, cx| {
        view.clear_selected_cell(window, cx);
        view.clear_selected_cell(window, cx);
        view.select_cell(
            CellPosition::new(Some(DisplayRow(0)), AnyColumn(1)),
            window,
            cx,
        );
        view.clear_selected_cell(window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), "name,age\n,\nbob,41\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_cell_just_written_can_be_edited_again_at_once(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");

    preview.now(|view, window, cx| {
        view.clear_selected_cell(window, cx);
        view.start_editing(
            CellPosition::new(Some(DisplayRow(0)), AnyColumn(0)),
            window,
            cx,
        );
    });
    settle(&mut preview.cx);
    preview.input("amy");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\namy,30\nbob,41\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn undo_and_redo_from_the_table_count_as_edits(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("delete");
    let edits = std::rc::Rc::new(std::cell::Cell::new(0));
    let view = preview.view.clone();
    preview.cx.update(|_, cx| {
        cx.subscribe(&view, {
            let edits = edits.clone();
            move |_, event: &ItemEvent, _| {
                if *event == ItemEvent::Edit {
                    edits.set(edits.get() + 1);
                }
            }
        })
        .detach();
    });

    preview.keys("secondary-z");
    assert_eq!(edits.get(), 1);
    preview.keys("secondary-shift-z");
    assert_eq!(edits.get(), 2);
}

#[gpui::test]
async fn the_delimiter_is_fixed_once_editing_starts(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a;b\n1;2\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");

    preview.type_elsewhere(8..8, "w,x,y,z\n");

    let delimiter = preview
        .view
        .read_with(&preview.cx, |view, _| view.engine.contents.delimiter);
    assert_eq!(delimiter, Delimiter::Semicolon);
}

#[gpui::test]
async fn an_empty_first_cell_follows_its_row_when_rows_are_added_above(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name,age\n,30\n", cx).await;

    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("mine");
    preview.type_elsewhere(9..9, "zoe,1\n");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nzoe,1\nmine,30\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn removing_the_column_under_the_editor_reports_what_was_typed(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("31");
    preview.type_elsewhere(4..8, "");
    preview.type_elsewhere(8..11, "");
    preview.type_elsewhere(12..15, "");

    assert_eq!(preview.text(), "name\nann\nbob\n");
    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.notification_count(), 1);
    preview.keys("down");
    assert_eq!(
        preview.copied().as_deref(),
        Some("ann"),
        "the table has the keys, and no cell of the columns that were there is selected"
    );
}

#[gpui::test]
async fn right_clicking_a_read_only_table_still_selects_the_cell(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.set_capability(Capability::Read);

    preview.right_click("csv-cell-1-0");

    assert_eq!(preview.copied().as_deref(), Some("bob"));
}

#[gpui::test]
async fn the_menu_opened_on_the_row_being_edited_acts_on_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.right_click("csv-cell-0-1");
    preview.keys("home down enter");

    assert_eq!(preview.text(), "name,age\namy,30\n,\nbob,41\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn double_clicking_across_commits_one_cell_and_opens_the_next(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.double_click("csv-cell-0-1");
    preview.input("31");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\namy,31\nbob,41\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_second_delete_in_the_sorted_column_clears_nothing_more(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name,age\nann,1\nbob,2\ncat,3\n", cx).await;
    preview.click("csv-sort-0");
    preview.click("csv-cell-2-0");

    preview.keys("delete");
    preview.keys("delete");

    assert_eq!(preview.text(), "name,age\nann,1\nbob,2\n,3\n");
}

#[gpui::test]
async fn enter_after_a_re_sort_opens_the_record_just_changed(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name,age\nann,1\nbob,2\ncat,3\n", cx).await;
    preview.click("csv-sort-0");
    preview.click("csv-cell-2-0");
    preview.keys("delete");

    preview.keys("enter");
    preview.input("cy");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nann,1\nbob,2\ncy,3\n");
}

/// Clearing the only field of a record leaves none of its characters behind.
async fn delete_twice_in_one_sorted_column(content: &str, cx: &mut TestAppContext) -> String {
    let mut preview = open_preview("names.csv", content, cx).await;
    preview.click("csv-sort-0");
    preview.click("csv-cell-2-0");
    preview.keys("delete");
    preview.keys("delete");
    preview.text()
}

#[gpui::test]
async fn a_second_delete_in_a_one_column_file_clears_nothing_more(cx: &mut TestAppContext) {
    assert_eq!(
        delete_twice_in_one_sorted_column("name\nann\nbob\ncat\n", cx).await,
        "name\nann\nbob\n\"\"\n"
    );
}

#[gpui::test]
async fn a_second_delete_on_the_unterminated_last_line_clears_nothing_more(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        delete_twice_in_one_sorted_column("name\nann\nbob\ncat", cx).await,
        "name\nann\nbob\n\"\""
    );
}

#[gpui::test]
async fn the_selection_stays_on_its_record_when_rows_are_added_above(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-1-0");

    preview.type_elsewhere(9..9, "zoe,1\n");

    assert_eq!(preview.copied().as_deref(), Some("bob"));
}

#[gpui::test]
async fn enter_on_a_record_that_moved_out_of_view_shows_the_editor(cx: &mut TestAppContext) {
    let mut preview = open_preview("long.csv", "h\nv\nw\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.type_elsewhere(2..2, &"x\n".repeat(200));

    preview.keys("enter");

    assert!(preview.on_screen("csv-cell-editor"), "scrolled to it");
    preview.input("typed");
    preview.keys("enter");
    assert!(preview.text().ends_with("x\ntyped\nw\n"));
}

/// Rows too short to have column `b`, one of them going over two lines.
const SHORT_ROWS: &str = "a,b\n\"Nguyễn\nAn\"\ny\nz,1\n";

/// Takes out the row `y` together with the line ending before it, so that the one after it now
/// ends the row above.
fn row_y_and_the_line_ending_before_it() -> std::ops::Range<usize> {
    let start = SHORT_ROWS.find("\ny\n").expect("the row is there");
    start..start + 2
}

#[gpui::test]
async fn a_value_for_a_missing_cell_of_a_deleted_row_is_not_written_above(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", SHORT_ROWS, cx).await;
    preview.click("csv-cell-1-1");
    preview.keys("enter");
    preview.input("typed");

    preview.type_elsewhere(row_y_and_the_line_ending_before_it(), "");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b\n\"Nguyễn\nAn\"\nz,1\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn the_menu_of_a_row_deleted_underneath_does_not_act_on_the_row_above(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", SHORT_ROWS, cx).await;
    let position = preview
        .bounds("csv-row-1")
        .expect("y is on screen")
        .center();

    preview.type_elsewhere_unparsed(row_y_and_the_line_ending_before_it(), "");
    preview.cx.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Right,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    settle(&mut preview.cx);
    preview.keys("end enter");

    assert_eq!(preview.text(), "a,b\n\"Nguyễn\nAn\"\nz,1\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn a_value_the_row_above_happens_to_hold_is_still_reported(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nx,amy\ny,bob\nz,1\n", cx).await;
    preview.click("csv-cell-1-1");
    preview.keys("enter");
    preview.input("amy");

    preview.type_elsewhere_unparsed(9..15, "");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b\nx,amy\nz,1\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn a_second_delete_before_the_table_shows_the_first_is_silent_in_one_column(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("names.csv", "name\nann\nbob\n", cx).await;
    preview.click("csv-cell-0-0");

    preview.now(|view, window, cx| {
        view.clear_selected_cell(window, cx);
        view.clear_selected_cell(window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), "name\n\"\"\nbob\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn the_editor_stays_over_a_one_column_row_rewritten_underneath(cx: &mut TestAppContext) {
    let mut preview = open_preview("names.csv", "name\nann\nbob\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("amy");

    preview.type_elsewhere(5..8, "eve");

    assert!(preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.notification_count(), 0);
    preview.keys("enter");
    assert_eq!(preview.text(), "name\neve\nbob\n");
    assert_eq!(preview.notification_count(), 1, "the cell was changed");
}

#[gpui::test]
async fn deleting_a_column_of_a_tsv_leaves_commas_unquoted(cx: &mut TestAppContext) {
    let content = "tên\tghi chú\nann\thello, world\n\"Lê\nAn\"\tĐà Lạt; Huế\n";
    let mut preview = open_preview("notes.tsv", content, cx).await;

    preview.right_click("csv-cell-0-0");
    preview.keys("end enter");

    assert_eq!(preview.text(), "ghi chú\nhello, world\nĐà Lạt; Huế\n");
}

impl Preview {
    fn set_autosave(&mut self, autosave: settings::AutosaveSetting) {
        self.cx.update(|_, cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.workspace.autosave = Some(autosave);
                });
            });
        });
        settle(&mut self.cx);
    }

    fn focus_another_pane(&mut self) {
        let workspace = self.workspace.clone();
        let other = workspace.update_in(&mut self.cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            workspace.split_pane(pane, workspace::SplitDirection::Right, window, cx)
        });
        settle(&mut self.cx);
        self.cx.update(|window, cx| {
            let handle = gpui::Focusable::focus_handle(other.read(cx), cx);
            window.focus(&handle, cx);
        });
        settle(&mut self.cx);
    }

    /// Types `amy` over the first name and leaves the editor open.
    fn start_renaming_ann(&mut self) {
        self.click("csv-cell-0-0");
        self.keys("enter");
        self.input("amy");
    }
}

const RENAMED: &str = "name,age\namy,30\nbob,41\n";

#[gpui::test]
async fn autosave_on_focus_change_saves_the_cell_left_for_another_pane(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.set_autosave(settings::AutosaveSetting::OnFocusChange);
    preview.start_renaming_ann();

    preview.focus_another_pane();

    assert_eq!(preview.saved("people.csv").await, RENAMED);
    assert_eq!(preview.text(), RENAMED);
}

#[gpui::test]
async fn autosave_on_focus_change_saves_the_cell_when_nothing_takes_the_focus(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.set_autosave(settings::AutosaveSetting::OnFocusChange);
    preview.start_renaming_ann();

    preview.cx.update(|window, _| window.blur());
    settle(&mut preview.cx);

    assert_eq!(preview.saved("people.csv").await, RENAMED);
}

async fn switch_windows_while_typing(autosave: settings::AutosaveSetting, cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.set_autosave(autosave);
    preview.start_renaming_ann();

    preview.cx.deactivate_window();
    settle(&mut preview.cx);

    assert_eq!(preview.saved("people.csv").await, RENAMED);
    assert_eq!(preview.text(), RENAMED);
}

#[gpui::test]
async fn autosave_on_focus_change_saves_the_cell_when_the_window_is_left(cx: &mut TestAppContext) {
    switch_windows_while_typing(settings::AutosaveSetting::OnFocusChange, cx).await;
}

#[gpui::test]
async fn autosave_on_window_change_saves_the_cell_when_the_window_is_left(cx: &mut TestAppContext) {
    switch_windows_while_typing(settings::AutosaveSetting::OnWindowChange, cx).await;
}

#[gpui::test]
async fn an_autosave_still_saves_the_file_when_the_cell_is_refused(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.set_autosave(settings::AutosaveSetting::OnFocusChange);
    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("31");
    preview.type_elsewhere(13..15, "99");

    preview.focus_another_pane();

    assert_eq!(
        preview.saved("people.csv").await,
        "name,age\nann,99\nbob,41\n"
    );
    assert_eq!(preview.notification_count(), 1);
}

/// Picks a menu entry that would reach into a quote that is never closed, and expects to be told.
async fn refused_on_an_unclosed_quote(
    content: &str,
    place: &'static str,
    keys: &str,
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("broken.csv", content, cx).await;

    preview.right_click(place);
    preview.keys(keys);

    assert_eq!(preview.text(), content);
    assert_eq!(preview.notification_count(), 1);
}

const UNCLOSED: &str = "a,b\n1,2\n3,\"oops\n5,6\n7,8\n";

#[gpui::test]
async fn deleting_the_row_of_an_unclosed_quote_says_why_not(cx: &mut TestAppContext) {
    refused_on_an_unclosed_quote(UNCLOSED, "csv-row-1", "end enter", cx).await;
}

#[gpui::test]
async fn a_row_below_an_unclosed_quote_says_why_not(cx: &mut TestAppContext) {
    refused_on_an_unclosed_quote(UNCLOSED, "csv-row-1", "home down enter", cx).await;
}

#[gpui::test]
async fn a_column_after_an_unclosed_quote_says_why_not(cx: &mut TestAppContext) {
    refused_on_an_unclosed_quote("\"oops\n", "csv-header-0", "end enter", cx).await;
}

/// Sorted by `age`, with a column then inserted to the left of it.
async fn sorted_with_a_column_inserted(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-sort-1");
    preview.right_click("csv-header-0");
    preview.keys("end up up enter");
    assert_eq!(preview.sorted_column(), Some(2));
    preview
}

#[gpui::test]
async fn an_undo_that_moves_the_columns_clears_the_sort(cx: &mut TestAppContext) {
    let mut preview = sorted_with_a_column_inserted(cx).await;

    preview.keys("secondary-z");

    assert_eq!(preview.text(), PEOPLE);
    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn a_redo_that_moves_the_columns_clears_the_sort(cx: &mut TestAppContext) {
    let mut preview = sorted_with_a_column_inserted(cx).await;
    preview.keys("secondary-z");
    preview.click("csv-sort-1");

    preview.keys("secondary-shift-z");

    assert_eq!(preview.column_count(), 3);
    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn an_undo_of_a_cell_keeps_the_sort(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-sort-1");
    preview.click("csv-cell-0-0");
    preview.keys("delete");

    preview.keys("secondary-z");

    assert_eq!(preview.text(), PEOPLE);
    assert_eq!(preview.sorted_column(), Some(1));
}

#[gpui::test]
async fn a_redo_with_nothing_to_redo_does_not_clear_a_later_sort(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-sort-1");
    preview.click("csv-cell-0-0");
    preview.keys("secondary-shift-z");

    preview.type_elsewhere(8..8, ",x");

    assert_eq!(preview.column_count(), 3);
    assert_eq!(preview.sorted_column(), Some(1));
}

impl Preview {
    fn show_the_editor_tab(&mut self) {
        let editor = self.editor.clone();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.activate_item(&editor, true, true, window, cx);
            });
        settle(&mut self.cx);
    }
}

#[gpui::test]
async fn opening_the_table_again_goes_to_its_tab_without_building_another(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    let built = std::rc::Rc::new(std::cell::Cell::new(0));
    preview.cx.update(|_, cx| {
        let built = built.clone();
        cx.observe_new(move |_: &mut CsvPreviewView, _, _| built.set(built.get() + 1))
            .detach();
    });
    preview.show_the_editor_tab();

    preview.cx.dispatch_action(OpenPreview);
    settle(&mut preview.cx);

    assert_eq!(built.get(), 0);
    let shown = preview.workspace.read_with(&preview.cx, |workspace, cx| {
        workspace.active_item(cx).map(|item| item.item_id())
    });
    assert_eq!(shown, Some(preview.view.entity_id()));
}

#[gpui::test]
async fn open_to_the_side_puts_one_table_beside_the_editor(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.close_tab_of(preview.view.entity_id());

    for _ in 0..2 {
        preview.show_the_editor_tab();
        preview.cx.dispatch_action(OpenPreviewToTheSide);
        settle(&mut preview.cx);
    }

    let editor = preview.editor.entity_id();
    preview.workspace.read_with(&preview.cx, |workspace, cx| {
        let tables = workspace
            .panes()
            .iter()
            .map(|pane| pane.read(cx).items_of_type::<CsvPreviewView>().count())
            .collect::<Vec<_>>();
        assert_eq!(tables, [0, 1], "one table, in a second pane");
        let shown = workspace
            .panes()
            .iter()
            .filter_map(|pane| pane.read(cx).active_item())
            .map(|item| (item.item_id() == editor, item.downcast::<CsvPreviewView>()))
            .map(|(is_editor, table)| (is_editor, table.is_some()))
            .collect::<Vec<_>>();
        assert_eq!(shown, [(true, false), (false, true)], "side by side");
    });
}

#[gpui::test]
async fn the_selection_stays_on_its_record_when_a_row_is_added_below_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name,age\nann,1\nbob,2\ncat,3\n", cx).await;
    preview.click("csv-sort-0");

    // The blank row sorts above everything.
    preview.right_click("csv-cell-1-0");
    preview.keys("home down enter");

    assert_eq!(preview.text(), "name,age\nann,1\nbob,2\n,\ncat,3\n");
    assert_eq!(preview.copied().as_deref(), Some("bob"));
}

#[gpui::test]
async fn a_row_split_underneath_the_editor_is_not_written(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nxy\n", cx).await;
    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("typed");

    preview.type_elsewhere(5..5, "\n");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b\nx\ny\n");
    assert_eq!(preview.notification_count(), 1);
}

impl Preview {
    /// What another program writes, which the clean buffer then reloads.
    async fn change_on_disk(&mut self, file_name: &str, content: &str) {
        self.fs
            .save(
                &std::path::Path::new(path!("/dir")).join(file_name),
                &content.into(),
                Default::default(),
            )
            .await
            .expect("the file is writable");
        settle(&mut self.cx);
        assert_eq!(self.text(), content, "the buffer reloads");
    }
}

#[gpui::test]
async fn an_empty_last_cell_is_not_written_into_a_row_added_below_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("notes.csv", "a,b\nx,\ny,\nz,\n", cx).await;
    preview.click("csv-cell-1-1");
    preview.keys("enter");
    preview.input("typed");

    preview.type_elsewhere(9..9, "\nnew,");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b\nx,\ny,typed\nnew,\nz,\n");
}

#[gpui::test]
async fn a_cell_opened_before_the_table_shows_its_own_new_row_is_written_in_its_row(
    cx: &mut TestAppContext,
) {
    let content = "tên,ghi chú\n\"Nguyễn\nAn\",\nLê,\nTrần,\n";
    let mut preview = open_preview("notes.csv", content, cx).await;

    preview.now(|view, window, cx| {
        let target = view.record_target(1).expect("the row is there");
        view.perform(TableOperation::InsertRowBelow, &target, None, window, cx);
        view.start_editing(
            CellPosition::new(Some(DisplayRow(0)), AnyColumn(1)),
            window,
            cx,
        );
    });
    settle(&mut preview.cx);
    preview.input("Huế");
    preview.keys("enter");

    assert_eq!(
        preview.text(),
        "tên,ghi chú\n\"Nguyễn\nAn\",Huế\n,\nLê,\nTrần,\n"
    );
}

async fn type_in_the_missing_cell_of_y(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny\nz,1\n", cx).await;
    preview.click("csv-cell-1-1");
    preview.keys("enter");
    preview.input("typed");
    preview
}

#[gpui::test]
async fn a_missing_cell_is_not_written_into_the_row_that_replaced_its_row(cx: &mut TestAppContext) {
    let mut preview = type_in_the_missing_cell_of_y(cx).await;

    preview.type_elsewhere(8..9, "queen");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b\nx,1\nqueen\nz,1\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn a_missing_cell_is_not_written_into_the_row_a_reload_put_there(cx: &mut TestAppContext) {
    let mut preview = type_in_the_missing_cell_of_y(cx).await;

    preview
        .change_on_disk("people.csv", "a,b\nx,1\nqueen\nz,1\n")
        .await;
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b\nx,1\nqueen\nz,1\n");
    assert_eq!(preview.notification_count(), 1);
}

async fn type_in_the_missing_third_cell_of_y(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", "a,b,c\nx,1,2\ny\n", cx).await;
    preview.click("csv-cell-1-2");
    preview.keys("enter");
    preview.input("typed");
    preview
}

#[gpui::test]
async fn a_missing_cell_is_not_written_once_a_column_is_added_on_its_left(cx: &mut TestAppContext) {
    let mut preview = type_in_the_missing_third_cell_of_y(cx).await;

    preview.type_elsewhere(12..12, "11,");
    preview.type_elsewhere(6..6, "10,");
    preview.type_elsewhere(0..0, "id,");
    preview.keys("enter");

    assert_eq!(preview.text(), "id,a,b,c\n10,x,1,2\n11,y\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn a_missing_cell_is_not_written_once_a_reload_adds_a_column(cx: &mut TestAppContext) {
    let mut preview = type_in_the_missing_third_cell_of_y(cx).await;

    preview
        .change_on_disk("people.csv", "id,a,b,c\n10,x,1,2\n11,y\n")
        .await;
    preview.keys("enter");

    assert_eq!(preview.text(), "id,a,b,c\n10,x,1,2\n11,y\n");
    assert_eq!(preview.notification_count(), 1);
}

#[gpui::test]
async fn a_missing_cell_is_not_written_once_the_header_alone_gains_a_column(
    cx: &mut TestAppContext,
) {
    let mut preview = type_in_the_missing_third_cell_of_y(cx).await;

    preview.type_elsewhere(0..0, "id,");
    preview.keys("enter");

    assert_eq!(preview.text(), "id,a,b,c\nx,1,2\ny\n");
    assert_eq!(preview.notification_count(), 1);
}

/// A small generator of the same numbers every run, so that a failure can be replayed.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

/// A row that is told apart by its first field, `name`.
fn random_row(random: &mut Random, name: String) -> String {
    let shapes = ["", ",", ",x", ",x,", ",,", ",x,y"];
    let shape = shapes.get(random.below(shapes.len())).copied();
    name + shape.unwrap_or_default()
}

/// What the table was aiming at when the buffer changed underneath.
#[derive(Clone, Copy, Debug)]
enum Aim {
    Typed(usize),
    Cleared(usize),
    Row(TableOperation),
    Column(TableOperation, usize),
}

fn lines_of(text: &str) -> Vec<String> {
    text.split('\n').map(str::to_string).collect()
}

/// What the text becomes if the operation lands on the line it was aimed at and nowhere else.
/// `None` when the aimed line or the header no longer reads as it did, so nothing may be written.
fn expected_write(before: &str, header: &str, aimed: &str, aim: Aim) -> Option<String> {
    let mut lines = lines_of(before);
    let index = lines.iter().position(|line| line == aimed)?;
    let with_field = |line: &str, column: usize, value: &str| {
        let mut fields = line.split(',').collect::<Vec<_>>();
        if fields.len() <= column {
            fields.resize(column + 1, "");
        }
        if let Some(field) = fields.get_mut(column) {
            *field = value;
        }
        fields.join(",")
    };
    match aim {
        Aim::Typed(column) | Aim::Cleared(column) => {
            let missing = aimed.split(',').count() <= column;
            if missing && lines.first().map(String::as_str) != Some(header) {
                return None;
            }
            let value = if matches!(aim, Aim::Typed(_)) {
                "TYPED"
            } else {
                ""
            };
            *lines.get_mut(index)? = with_field(aimed, column, value);
        }
        Aim::Row(operation) => {
            let width = lines.iter().map(|line| line.split(',').count()).max()?;
            let blank = ",".repeat(width - 1);
            match operation {
                TableOperation::InsertRowAbove => lines.insert(index, blank),
                TableOperation::InsertRowBelow => lines.insert(index + 1, blank),
                _ => {
                    lines.remove(index);
                }
            }
        }
        Aim::Column(operation, column) => {
            if lines.first().map(String::as_str) != Some(header) {
                return None;
            }
            for line in lines.iter_mut().filter(|line| !line.is_empty()) {
                let mut fields = line.split(',').collect::<Vec<_>>();
                if fields.len() <= column {
                    continue;
                }
                match operation {
                    TableOperation::InsertColumnLeft => fields.insert(column, ""),
                    TableOperation::InsertColumnRight => fields.insert(column + 1, ""),
                    _ => {
                        fields.remove(column);
                    }
                }
                *line = fields.join(",");
            }
        }
    }
    Some(lines.join("\n"))
}

impl Preview {
    fn replace_text(&mut self, content: &str) {
        let length = self.text().len();
        self.type_elsewhere(0..length, content);
    }

    /// One change of the kind another writer makes, at or around line `target` of `content`.
    fn change_around(
        &mut self,
        random: &mut Random,
        content: &str,
        target: usize,
        step: usize,
        may_show: bool,
    ) {
        let lines = content.split_inclusive('\n').collect::<Vec<_>>();
        let start = lines
            .iter()
            .take(target)
            .map(|line| line.len())
            .sum::<usize>();
        let line = lines.get(target).copied().unwrap_or_default();
        let end = start + line.trim_end_matches('\n').len();
        let row = random_row(random, format!("n{step}"));
        let parsed = random.below(2) == 0 && may_show;
        let mut edits = Vec::new();
        match random.below(10) {
            0 => edits.push((start..start, format!("{row}\n"))),
            1 => edits.push((end..end, format!("\n{row}"))),
            2 => edits.push((start..start + line.len(), String::new())),
            3 => edits.push((start - 1..end, String::new())),
            4 => edits.push((start..end, row)),
            5 => {
                // A column on the left of every line, last first so that the offsets hold.
                let mut offset = content.len();
                for line in lines.iter().rev() {
                    offset -= line.len();
                    edits.push((offset..offset, format!("c{step},")));
                }
            }
            6 => edits.push((0..0, format!("h{step},"))),
            7 => edits.push((end..end, "z".to_string())),
            8 => edits.push((start + 1..start + 1, "\n".to_string())),
            _ => {}
        }
        for (range, text) in edits {
            self.type_elsewhere_unparsed(range, &text);
        }
        if parsed {
            settle(&mut self.cx);
        }
    }
}

#[gpui::test]
async fn no_write_lands_outside_its_target_whatever_changes_underneath(cx: &mut TestAppContext) {
    write_whatever_changes_underneath(open_preview("random.csv", "id,b,c\n", cx).await);
}

#[gpui::test]
async fn no_write_to_a_large_file_lands_outside_its_target(cx: &mut TestAppContext) {
    let mut preview = open_preview("random.csv", "id,b,c\n", cx).await;
    preview.treat_as_large();
    write_whatever_changes_underneath(preview);
}

fn write_whatever_changes_underneath(mut preview: Preview) {
    const SEEDS: [u64; 3] = [0x1234_5678_9abc_def1, 0x9e37_79b9_7f4a_7c15, 41];
    const STEPS: usize = 100;
    let (mut written, mut refused) = (0, 0);

    for seed in SEEDS {
        let mut random = Random(seed);
        for step in 0..STEPS {
            let context = format!("seed {seed:#x}, step {step}");
            let header = "id,b,c";
            let mut content = format!("{header}\n");
            let rows = 4;
            for row in 0..rows {
                content.push_str(&random_row(&mut random, format!("r{row}")));
                if row + 1 < rows || random.below(2) == 0 {
                    content.push('\n');
                }
            }
            preview.replace_text(&content);
            let sorted = random.below(3) == 0;
            preview.now(|view, window, cx| {
                view.cancel_edit(window, cx);
                view.engine.applied_sorting = sorted.then_some(AppliedSorting {
                    col_idx: AnyColumn(1),
                    direction: SortDirection::Asc,
                });
                view.apply_sort();
            });

            let data_row = random.below(rows);
            let record = data_row + 1;
            let aimed = lines_of(&content).get(record).cloned().unwrap_or_default();
            let column = 1 + random.below(2);
            let aim = match random.below(4) {
                0 => Aim::Typed(column),
                1 => Aim::Cleared(column),
                2 => Aim::Row(match random.below(3) {
                    0 => TableOperation::InsertRowAbove,
                    1 => TableOperation::InsertRowBelow,
                    _ => TableOperation::DeleteRow,
                }),
                _ => Aim::Column(
                    match random.below(3) {
                        0 => TableOperation::InsertColumnLeft,
                        1 => TableOperation::InsertColumnRight,
                        _ => TableOperation::DeleteColumn,
                    },
                    column,
                ),
            };

            // The table's own row below, not shown yet when the cell is pointed at.
            let own_row_first = matches!(aim, Aim::Typed(_)) && random.below(4) == 0;
            let mut content_now = content.clone();
            let (target, opened) = preview.now(|view, window, cx| {
                let row = view.display_row_of_record(record);
                if own_row_first {
                    let above = view.record_target(record).expect("the row is there");
                    view.perform(TableOperation::InsertRowBelow, &above, None, window, cx);
                }
                let cell = CellPosition::new(row, AnyColumn(column));
                match aim {
                    Aim::Typed(_) => {
                        view.start_editing(cell, window, cx);
                        let editor = view.cell_editor.as_ref().map(|cell| cell.editor.clone());
                        if let Some(editor) = &editor {
                            editor.update(cx, |editor, cx| editor.set_text("TYPED", window, cx));
                        }
                        (None, editor.is_some())
                    }
                    Aim::Cleared(_) => {
                        view.selected = Some(cell);
                        (None, false)
                    }
                    Aim::Row(_) | Aim::Column(..) => (view.record_target(record), true),
                }
            });
            if own_row_first {
                content_now = preview.text();
            }

            // Delete aims and writes at once, so only a change the table has not shown can
            // come between.
            if !own_row_first {
                let may_show = !matches!(aim, Aim::Cleared(_));
                preview.change_around(&mut random, &content_now, record, step, may_show);
            }

            let before = preview.text();
            preview.now(|view, window, cx| match (aim, target) {
                (Aim::Typed(_), _) => {
                    view.commit_edit(window, cx);
                }
                (Aim::Cleared(_), _) => view.clear_selected_cell(window, cx),
                (Aim::Row(operation), Some(target)) => {
                    view.perform(operation, &target, None, window, cx)
                }
                (Aim::Column(operation, column), Some(target)) => {
                    view.perform(operation, &target, Some(AnyColumn(column)), window, cx)
                }
                _ => {}
            });
            settle(&mut preview.cx);
            let after = preview.text();

            if after == before {
                refused += 1;
                if opened {
                    assert!(
                        preview.notification_count() > 0,
                        "{context}: {aim:?} on {aimed:?} dropped without a word in {before:?}"
                    );
                }
            } else {
                written += 1;
                assert_eq!(
                    Some(&after),
                    expected_write(&before, header, &aimed, aim).as_ref(),
                    "{context}: {aim:?} on {aimed:?} in {before:?}"
                );
            }
            preview.workspace.update(&mut preview.cx, |workspace, cx| {
                workspace.clear_all_notifications(cx)
            });
        }
    }

    assert!(written > 50, "only {written} steps wrote");
    assert!(refused > 50, "only {refused} steps refused");
}

/// Sorted by name, with `ann` being renamed to `zed`, which belongs after the others.
async fn renaming_in_the_sorted_column(cx: &mut TestAppContext) -> Preview {
    let mut preview = open_preview("people.csv", "name,age\nann,1\nbob,2\ncat,3\n", cx).await;
    preview.click("csv-sort-0");
    preview.double_click("csv-cell-0-0");
    preview.input("zed");
    preview
}

#[gpui::test]
async fn a_double_click_that_closes_a_sorted_cell_opens_the_record_pointed_at(
    cx: &mut TestAppContext,
) {
    let mut preview = renaming_in_the_sorted_column(cx).await;

    preview.double_click("csv-cell-1-0");
    preview.input("ROB");
    preview.keys("enter");

    assert_eq!(preview.text(), "name,age\nzed,1\nROB,2\ncat,3\n");
}

#[gpui::test]
async fn a_click_that_closes_a_sorted_cell_selects_the_record_pointed_at(cx: &mut TestAppContext) {
    let mut preview = renaming_in_the_sorted_column(cx).await;

    preview.click("csv-cell-1-0");
    preview.keys("delete");

    assert_eq!(preview.text(), "name,age\nzed,1\n,2\ncat,3\n");
}

#[gpui::test]
async fn sorting_keeps_the_selection_on_its_record(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "name,age\ncat,1\nann,2\nbob,3\n", cx).await;
    preview.click("csv-cell-0-0");

    preview.click("csv-sort-0");
    preview.keys("backspace");

    assert_eq!(preview.text(), "name,age\n,1\nann,2\nbob,3\n");
}

impl Preview {
    /// Whether a change was refused aloud since the last time this was asked.
    fn told(&mut self) -> bool {
        let told = self.notification_count() == 1;
        self.workspace.update(&mut self.cx, |workspace, cx| {
            workspace.clear_all_notifications(cx)
        });
        told
    }
}

#[gpui::test]
async fn a_row_with_an_unclosed_quote_takes_no_cell_writes(cx: &mut TestAppContext) {
    let mut preview = open_preview("broken.csv", UNCLOSED, cx).await;

    preview.click("csv-cell-1-1");
    preview.keys("backspace");
    assert_eq!(preview.text(), UNCLOSED, "Backspace");
    assert!(preview.told(), "Backspace");

    preview.keys("enter");
    preview.input("9");
    preview.keys("enter");
    assert_eq!(preview.text(), UNCLOSED, "typing");
    assert!(preview.told(), "typing");

    preview.click("csv-cell-1-0");
    preview.keys("backspace");
    assert_eq!(preview.text(), UNCLOSED, "the field before the quote");
    assert!(preview.told(), "the field before the quote");
}

const UNCLOSED_VIETNAMESE: &str = "tên,ghi chú\n\"Nguyễn\nAn\",ổn\nLê,\"dở dang\nTrần,1\n";

/// The header menu lists: two rows, a separator, then Insert Column Left, Right and Delete.
async fn refuses_every_column_operation(content: &str, cx: &mut TestAppContext) {
    let mut preview = open_preview("broken.csv", content, cx).await;

    for (header, keys, operation) in [
        ("csv-header-1", "end enter", "delete the quoted column"),
        ("csv-header-0", "end enter", "delete the other column"),
        ("csv-header-1", "end up enter", "insert on the right"),
        ("csv-header-0", "end up up enter", "insert on the left"),
    ] {
        preview.right_click(header);
        preview.keys(keys);
        assert_eq!(preview.text(), content, "{operation}");
        assert!(preview.told(), "{operation}");
    }
}

#[gpui::test]
async fn a_file_with_an_unclosed_quote_keeps_its_columns(cx: &mut TestAppContext) {
    refuses_every_column_operation(UNCLOSED, cx).await;
}

#[gpui::test]
async fn a_vietnamese_file_with_an_unclosed_quote_keeps_its_columns(cx: &mut TestAppContext) {
    refuses_every_column_operation(UNCLOSED_VIETNAMESE, cx).await;
}

#[gpui::test]
async fn undo_in_a_cell_just_opened_keeps_its_value(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter secondary-z");

    preview.click("csv-cell-1-1");

    assert_eq!(preview.text(), PEOPLE);
}

#[gpui::test]
async fn undoing_past_what_was_typed_gets_the_value_back(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.click("csv-cell-1-0");
    preview.keys("enter");
    preview.input("bobby");

    // More steps than there is typing to take back.
    preview.keys(&"secondary-z ".repeat(8));
    preview.keys("enter");

    assert_eq!(preview.text(), PEOPLE);
}

/// Columns `c0`, `c1` and so on, over one short row.
fn as_wide_as(columns: usize) -> String {
    let header = (0..columns)
        .map(|column| format!("c{column}"))
        .collect::<Vec<_>>();
    format!("{}\n1\n", header.join(","))
}

fn very_wide() -> String {
    as_wide_as(520)
}

#[gpui::test]
async fn a_very_wide_file_shows_only_its_first_columns_and_says_so(cx: &mut TestAppContext) {
    let mut preview = open_preview("wide.csv", &very_wide(), cx).await;
    assert!(preview.on_screen("csv-hidden-columns"));
    assert!(preview.on_screen("csv-header-499"));
    assert!(!preview.on_screen("csv-header-500"));
    preview.click("csv-header-0");

    preview.keys("end");

    assert_eq!(preview.copied().as_deref(), Some("c499"));
    assert_eq!(preview.text(), very_wide());
}

#[gpui::test]
async fn a_narrow_file_has_no_notice_about_columns(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;

    assert!(!preview.on_screen("csv-hidden-columns"));
}

#[gpui::test]
async fn a_very_wide_file_takes_no_new_column(cx: &mut TestAppContext) {
    let mut preview = open_preview("wide.csv", &very_wide(), cx).await;
    preview.now(|view, window, cx| {
        view.engine.applied_sorting = Some(AppliedSorting {
            col_idx: AnyColumn(499),
            direction: SortDirection::Asc,
        });
        view.apply_sort();
        let target = view.record_target(0).expect("the header is there");
        view.perform(
            TableOperation::InsertColumnLeft,
            &target,
            Some(AnyColumn(0)),
            window,
            cx,
        );
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), very_wide());
    assert!(preview.told());
    assert_eq!(preview.sorted_column(), Some(499), "nothing has moved");
}

#[gpui::test]
async fn an_undo_before_the_table_shows_the_operation_clears_the_sort(cx: &mut TestAppContext) {
    let content = "a,b,c\n1,9,2\n2,8,1\n";
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.click("csv-sort-1");

    preview.now(|view, window, cx| {
        let target = view.record_target(1).expect("the row is there");
        let column = Some(AnyColumn(0));
        view.perform(
            TableOperation::InsertColumnLeft,
            &target,
            column,
            window,
            cx,
        );
        view.undo(window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), content);
    assert_eq!(preview.sorted_column(), None);
}

#[gpui::test]
async fn a_sort_applied_right_after_an_undo_stays(cx: &mut TestAppContext) {
    let mut preview = sorted_with_a_column_inserted(cx).await;

    preview.now(|view, window, cx| {
        view.undo(window, cx);
        view.engine.applied_sorting = Some(AppliedSorting {
            col_idx: AnyColumn(0),
            direction: SortDirection::Asc,
        });
        view.apply_sort();
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), PEOPLE);
    assert_eq!(preview.sorted_column(), Some(0));
}

#[gpui::test]
async fn a_cell_pushed_out_of_view_while_open_is_scrolled_back_to(cx: &mut TestAppContext) {
    let rows = |name: &str| {
        (0..200)
            .map(|row| format!("{name}{row},{row}\n"))
            .collect::<String>()
    };
    let content = format!("a,b\n{}", rows("r"));
    let mut preview = open_preview("long.csv", &content, cx).await;
    preview.double_click("csv-cell-2-0");
    preview.input("typed");

    preview.type_elsewhere(4..4, &rows("n"));
    preview.input("MORE");
    preview.keys("enter");

    let changed = rows("r").replace("r2,2\n", "typedMORE,2\n");
    assert_eq!(preview.text(), format!("a,b\n{}{changed}", rows("n")));
}

#[gpui::test]
async fn a_value_that_would_move_the_delimiter_is_quoted(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\n1,2\n", cx).await;
    preview.click("csv-header-1");
    preview.keys("enter");
    preview.input("x;y;z");
    preview.keys("enter");
    preview.click("csv-cell-0-1");
    preview.keys("enter");

    preview.input("p;q;r");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,x;y;z\n1,\"p;q;r\"\n");
}

/// The header menu's last entry is "Delete Column".
#[gpui::test]
async fn a_column_whose_removal_would_move_the_delimiter_is_kept(cx: &mut TestAppContext) {
    let content = "z,k,a;b;c\n0,1,x;y;z\n";
    let mut preview = open_preview("people.csv", content, cx).await;

    preview.right_click("csv-header-0");
    preview.keys("end enter");

    assert_eq!(preview.text(), content);
    assert!(preview.told());
}

/// The row menu's last entry is "Delete Row".
#[gpui::test]
async fn a_row_whose_removal_would_move_the_delimiter_is_kept(cx: &mut TestAppContext) {
    let content = "a,x;y;z\nb,x;y;z\nc,d\n";
    let mut preview = open_preview("people.csv", content, cx).await;

    preview.right_click("csv-row-1");
    preview.keys("end enter");

    assert_eq!(preview.text(), content);
    assert!(preview.told());
}

/// Selects a cell, changes the buffer without the table showing it, then opens the cell, types
/// and presses Enter: nothing may be written, and the user is told.
async fn typing_after_an_unseen_change_writes_nothing(
    content: &str,
    cell: &'static str,
    range: std::ops::Range<usize>,
    replacement: &str,
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.click(cell);
    preview.type_elsewhere_unparsed(range, replacement);
    let changed = preview.text();

    preview.keys("enter");
    assert!(!preview.on_screen("csv-cell-editor"), "nothing is opened");
    assert!(preview.told(), "and it is said");
    preview.input("typed");
    preview.keys("enter");

    assert_eq!(preview.text(), changed);
}

#[gpui::test]
async fn a_missing_cell_is_not_opened_on_a_row_replaced_unseen(cx: &mut TestAppContext) {
    let content = "a,b\nx,1\ny\nz,1\n";
    typing_after_an_unseen_change_writes_nothing(content, "csv-cell-1-1", 8..9, "queen", cx).await;
}

#[gpui::test]
async fn an_empty_cell_is_not_opened_on_a_row_replaced_unseen(cx: &mut TestAppContext) {
    let content = "a,b\nx,1\ny,\nz,1\n";
    typing_after_an_unseen_change_writes_nothing(content, "csv-cell-1-1", 8..10, "queen,", cx)
        .await;
}

#[gpui::test]
async fn an_empty_cell_is_not_opened_once_the_columns_were_swapped_unseen(cx: &mut TestAppContext) {
    let content = "id,old,new\n1,,\n2,,\n";
    typing_after_an_unseen_change_writes_nothing(content, "csv-cell-0-1", 3..10, "new,old", cx)
        .await;
}

#[gpui::test]
async fn a_double_click_does_not_open_a_row_replaced_unseen(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny,\nz,1\n", cx).await;
    let position = preview
        .bounds("csv-cell-1-1")
        .expect("y is on screen")
        .center();

    preview.type_elsewhere_unparsed(8..10, "queen,");
    for click_count in [1, 2] {
        preview.cx.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        preview.cx.simulate_event(MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
        });
    }
    settle(&mut preview.cx);

    assert!(!preview.on_screen("csv-cell-editor"));
    assert!(preview.told());
}

#[gpui::test]
async fn a_cell_that_was_not_opened_shows_what_is_there_at_once(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.type_elsewhere_unparsed(13..15, "99");

    let (opened, shown) = preview.now(|view, window, cx| {
        view.start_editing(at(0, 1), window, cx);
        (view.cell_editor.is_some(), view.cell_value(at(0, 1)))
    });

    assert!(!opened);
    assert_eq!(shown.as_ref(), "99");
    settle(&mut preview.cx);
    assert!(preview.told());

    preview.double_click("csv-cell-0-1");
    preview.input("31");
    preview.keys("enter");
    assert_eq!(preview.text(), "name,age\nann,31\nbob,41\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_change_shown_while_leaving_one_cell_is_no_aim_for_the_next(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny,\nz,1\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("X");
    preview.type_elsewhere_unparsed(8..10, "queen,");

    // Writing the first cell reads the buffer again, before the second one is looked for.
    let opened = preview.now(|view, window, cx| {
        view.start_editing(at(1, 1), window, cx);
        view.cell_editor.is_some()
    });
    settle(&mut preview.cx);

    assert!(!opened);
    assert!(preview.told());
    assert_eq!(preview.text(), "a,b\nX,1\nqueen,\nz,1\n");
}

#[gpui::test]
async fn a_cell_is_not_written_once_the_header_names_its_column_otherwise(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "id,old,new\n1,,\n2,,\n", cx).await;
    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("typed");

    preview.type_elsewhere(3..10, "new,old");
    preview.keys("enter");

    assert_eq!(preview.text(), "id,new,old\n1,,\n2,,\n");
    assert!(preview.told());
}

#[gpui::test]
async fn a_cell_is_not_opened_once_the_file_is_split_otherwise(cx: &mut TestAppContext) {
    // The row and the header keep their text; only what splits them changes.
    let mut preview = open_preview("people.csv", "a,b;c\n1,2;3\nx,y\n", cx).await;
    preview.click("csv-cell-0-1");
    assert_eq!(preview.copied().as_deref(), Some("2;3"));

    preview.type_elsewhere(12..15, "x;y");
    assert_eq!(preview.copied().as_deref(), Some("nothing copied"));
    preview.keys("backspace");

    assert_eq!(preview.text(), "a,b;c\n1,2;3\nx;y\n");
}

#[gpui::test]
async fn delete_right_after_a_value_typed_in_the_same_row_clears_the_next_cell(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny,2\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("X");

    preview.now(|view, window, cx| {
        view.commit_and_move(Movement::Right, window, cx);
        view.clear_selected_cell(window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), "a,b\nX,\ny,2\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn delete_right_after_a_value_typed_in_an_empty_cell_clears_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nx,\ny,2\n", cx).await;
    preview.click("csv-cell-0-1");
    preview.keys("enter");
    preview.input("9");

    preview.now(|view, window, cx| {
        view.commit_and_move(Movement::Right, window, cx);
        view.clear_selected_cell(window, cx);
    });
    settle(&mut preview.cx);

    assert_eq!(preview.text(), "a,b\nx,\ny,2\n");
    assert_eq!(preview.notification_count(), 0);
}

/// Types over `x`, moves to the cell beside it and, before the table shows any of it, has
/// `range` changed from outside; then presses Delete.
async fn delete_after_an_own_and_an_outside_change(
    range: std::ops::Range<usize>,
    replacement: &str,
    cx: &mut TestAppContext,
) -> (String, usize) {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny,2\n", cx).await;
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("X");
    let editor = preview.editor.clone();
    preview.now(|view, window, cx| {
        view.commit_and_move(Movement::Right, window, cx);
        editor.update(cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("one buffer");
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(range, replacement)], None, cx);
            });
        });
        view.clear_selected_cell(window, cx);
    });
    settle(&mut preview.cx);
    (preview.text(), preview.notification_count())
}

#[gpui::test]
async fn delete_is_refused_when_someone_else_changed_the_row_after_the_table_did(
    cx: &mut TestAppContext,
) {
    let (text, notices) = delete_after_an_own_and_an_outside_change(6..7, "7", cx).await;
    assert_eq!(text, "a,b\nX,7\ny,2\n");
    assert_eq!(notices, 1);
}

#[gpui::test]
async fn delete_goes_ahead_when_someone_else_changed_another_row_after_the_table_did(
    cx: &mut TestAppContext,
) {
    let (text, notices) = delete_after_an_own_and_an_outside_change(8..8, "w,0\n", cx).await;
    assert_eq!(text, "a,b\nX,\nw,0\ny,2\n");
    assert_eq!(notices, 0);
}

/// Runs a column operation and opens `cell`, as it is on screen, before the table shows it.
async fn open_right_after(
    operation: TableOperation,
    column: usize,
    cell: CellPosition,
    cx: &mut TestAppContext,
) -> Preview {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny,2\n", cx).await;
    preview.now(|view, window, cx| {
        let target = view.record_target(1).expect("the row is there");
        view.perform(operation, &target, Some(AnyColumn(column)), window, cx);
        view.start_editing(cell, window, cx);
    });
    settle(&mut preview.cx);
    preview
}

#[gpui::test]
async fn a_cell_opens_right_after_a_column_is_added(cx: &mut TestAppContext) {
    let operation = TableOperation::InsertColumnRight;
    let mut preview = open_right_after(operation, 1, at(0, 0), cx).await;
    preview.input("X");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,b,\nX,1,\ny,2,\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_cell_opened_right_after_a_column_is_added_on_its_left_is_the_one_seen(
    cx: &mut TestAppContext,
) {
    let operation = TableOperation::InsertColumnLeft;
    let mut preview = open_right_after(operation, 1, at(0, 1), cx).await;
    preview.input("5");
    preview.keys("enter");

    assert_eq!(preview.text(), "a,,b\nx,,5\ny,,2\n");
    assert_eq!(preview.notification_count(), 0);
}

#[gpui::test]
async fn a_cell_whose_column_the_table_just_deleted_is_not_opened(cx: &mut TestAppContext) {
    let operation = TableOperation::DeleteColumn;
    let mut preview = open_right_after(operation, 0, at(0, 0), cx).await;

    assert!(!preview.on_screen("csv-cell-editor"));
    assert_eq!(preview.text(), "b\n1\n2\n");
}

/// Presses Backspace on the cell that shows `2`, after `reloaded` was read from disk.
async fn backspace_after_a_reload(
    content: &str,
    reloaded: &str,
    cx: &mut TestAppContext,
) -> Preview {
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.click("csv-cell-1-1");
    assert_eq!(preview.copied().as_deref(), Some("2"));
    preview.change_on_disk("people.csv", reloaded).await;
    preview.keys("backspace");
    preview
}

#[gpui::test]
async fn the_selection_does_not_move_to_the_row_after_a_removed_one(cx: &mut TestAppContext) {
    let reloaded = "a,b\nx,1\nz,3\n";
    let mut preview = backspace_after_a_reload("a,b\nx,1\ny,2\nz,3\n", reloaded, cx).await;

    assert_eq!(preview.text(), reloaded);
    assert_eq!(preview.copied().as_deref(), Some("nothing copied"));
}

#[gpui::test]
async fn the_selection_does_not_move_to_another_column_on_a_reload(cx: &mut TestAppContext) {
    let reloaded = "id,a,b\n10,x,1\n11,y,2\n";
    let mut preview = backspace_after_a_reload("a,b\nx,1\ny,2\n", reloaded, cx).await;

    assert_eq!(preview.text(), reloaded);
}

#[gpui::test]
async fn the_selection_does_not_stay_on_a_column_that_was_renamed(cx: &mut TestAppContext) {
    let reloaded = "a,c\nx,1\ny,2\n";
    let mut preview = backspace_after_a_reload("a,b\nx,1\ny,2\n", reloaded, cx).await;

    assert_eq!(preview.text(), reloaded);
}

#[gpui::test]
async fn the_selection_does_not_move_when_an_undo_removes_a_column(cx: &mut TestAppContext) {
    let content = "a,b,c\nx,1,5\ny,2,6\n";
    let mut preview = open_preview("people.csv", content, cx).await;
    preview.right_click("csv-header-0");
    preview.keys("end up up enter");
    assert_eq!(preview.text(), ",a,b,c\n,x,1,5\n,y,2,6\n");
    preview.click("csv-cell-1-1");
    assert_eq!(preview.copied().as_deref(), Some("y"));

    preview.keys("secondary-z");
    preview.keys("backspace");

    assert_eq!(preview.text(), content);
}

#[gpui::test]
async fn the_selection_does_not_move_when_a_redo_adds_a_column(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.right_click("csv-header-0");
    preview.keys("end up up enter");
    preview.keys("secondary-z");
    preview.click("csv-cell-0-1");

    preview.keys("secondary-shift-z");
    preview.keys("backspace");

    assert_eq!(preview.text(), ",name,age\n,ann,30\n,bob,41\n");
}

/// What Backspace leaves of `a,b,c` / `x,1,5` / `y,2,6` with `2` selected, after the table's own
/// operation on column `column`.
async fn backspace_after(
    operation: TableOperation,
    column: usize,
    cx: &mut TestAppContext,
) -> String {
    let mut preview = open_preview("people.csv", "a,b,c\nx,1,5\ny,2,6\n", cx).await;
    preview.click("csv-cell-1-1");
    preview.now(|view, window, cx| {
        let target = view.record_target(1).expect("the row is there");
        view.perform(operation, &target, Some(AnyColumn(column)), window, cx);
    });
    settle(&mut preview.cx);
    preview.keys("backspace");
    preview.text()
}

#[gpui::test]
async fn the_selection_follows_its_column_when_the_table_adds_one_on_its_left(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        backspace_after(TableOperation::InsertColumnLeft, 0, cx).await,
        ",a,b,c\n,x,1,5\n,y,,6\n"
    );
}

#[gpui::test]
async fn the_selection_follows_its_column_when_the_table_adds_one_right_beside_it(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        backspace_after(TableOperation::InsertColumnLeft, 1, cx).await,
        "a,,b,c\nx,,1,5\ny,,,6\n"
    );
}

#[gpui::test]
async fn the_selection_stays_when_the_table_adds_a_column_on_its_right(cx: &mut TestAppContext) {
    assert_eq!(
        backspace_after(TableOperation::InsertColumnRight, 1, cx).await,
        "a,b,,c\nx,1,,5\ny,,,6\n"
    );
}

#[gpui::test]
async fn the_selection_follows_its_column_when_the_table_deletes_one_on_its_left(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        backspace_after(TableOperation::DeleteColumn, 0, cx).await,
        "b,c\n1,5\n,6\n"
    );
}

#[gpui::test]
async fn the_selection_goes_with_the_column_it_is_in(cx: &mut TestAppContext) {
    assert_eq!(
        backspace_after(TableOperation::DeleteColumn, 1, cx).await,
        "a,c\nx,5\ny,6\n"
    );
}

#[gpui::test]
async fn the_selection_goes_with_the_row_the_table_deletes(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", PEOPLE, cx).await;
    preview.right_click("csv-cell-0-0");
    // Two insert entries, "Move Row Down", then "Delete Row".
    preview.keys("home down down down enter");
    assert_eq!(preview.text(), "name,age\nbob,41\n");

    preview.keys("backspace");

    assert_eq!(preview.text(), "name,age\nbob,41\n");
}

/// What Backspace leaves with the `2` of `a,b,c` / `x,1,5` / `y,2,6` selected, after `y,2,6`
/// became `row` where the table shows it.
async fn backspace_after_the_row_became(row: &str, cx: &mut TestAppContext) -> String {
    let mut preview = open_preview("people.csv", "a,b,c\nx,1,5\ny,2,6\n", cx).await;
    preview.click("csv-cell-1-1");
    let start = 12;
    let kept_start = "y,2,6"
        .bytes()
        .zip(row.bytes())
        .take_while(|(old, new)| old == new)
        .count();
    preview.type_elsewhere(
        start + kept_start..start + 5,
        row.get(kept_start..).unwrap_or(""),
    );
    preview.keys("backspace");
    preview.text()
}

#[gpui::test]
async fn the_selection_stays_on_a_row_changed_in_another_cell(cx: &mut TestAppContext) {
    assert_eq!(
        backspace_after_the_row_became("y,2,7", cx).await,
        "a,b,c\nx,1,5\ny,,7\n"
    );
}

#[gpui::test]
async fn the_selection_does_not_stay_on_a_row_replaced_by_another(cx: &mut TestAppContext) {
    assert_eq!(
        backspace_after_the_row_became("queen,9,8", cx).await,
        "a,b,c\nx,1,5\nqueen,9,8\n"
    );
}

#[gpui::test]
async fn the_selection_does_not_stay_on_a_row_that_lost_a_field(cx: &mut TestAppContext) {
    assert_eq!(
        backspace_after_the_row_became("y,6", cx).await,
        "a,b,c\nx,1,5\ny,6\n"
    );
}

#[gpui::test]
async fn leaving_a_cell_whose_row_was_replaced_selects_no_other(cx: &mut TestAppContext) {
    let mut preview = type_in_the_missing_cell_of_y(cx).await;
    preview.type_elsewhere(8..9, "queen");

    preview.keys("enter");
    preview.keys("backspace");

    assert_eq!(preview.text(), "a,b\nx,1\nqueen\nz,1\n");
    assert_eq!(preview.copied().as_deref(), Some("nothing copied"));
}

#[gpui::test]
async fn deleting_a_row_that_became_the_header_says_why_not(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a,b\nx,1\ny,2\n", cx).await;
    preview.right_click("csv-row-0");
    preview.type_elsewhere(0..4, "");

    preview.keys("end enter");

    assert_eq!(preview.text(), "x,1\ny,2\n");
    assert!(preview.told());
}

#[gpui::test]
async fn deleting_a_column_that_is_no_longer_there_says_why_not(cx: &mut TestAppContext) {
    let mut preview = open_preview("people.csv", "a\nx,1\ny\n", cx).await;
    // `y` is too short to have the second column, which goes away with the one cell in it.
    preview.right_click("csv-cell-1-1");
    preview.type_elsewhere(3..5, "");

    preview.keys("end enter");

    assert_eq!(preview.text(), "a\nx\ny\n");
    assert!(preview.told());
}

/// The header menu ends in Insert Column Left, Insert Column Right and Delete Column while a
/// column can be added; otherwise "end up" reaches Insert Row Below.
#[gpui::test]
async fn a_file_as_wide_as_the_table_shows_is_offered_no_new_column(cx: &mut TestAppContext) {
    let mut preview = open_preview("wide.csv", &as_wide_as(500), cx).await;
    assert!(preview.on_screen("csv-hidden-columns"), "it says why");

    preview.right_click("csv-header-0");
    preview.keys("end up enter");

    assert_eq!(preview.column_count(), 500);
}

#[gpui::test]
async fn a_file_one_column_short_of_that_still_takes_one(cx: &mut TestAppContext) {
    let mut preview = open_preview("wide.csv", &as_wide_as(499), cx).await;
    assert!(!preview.on_screen("csv-hidden-columns"));

    preview.right_click("csv-header-0");
    preview.keys("end up enter");

    assert_eq!(preview.column_count(), 500);
}

#[gpui::test]
async fn a_column_offered_before_the_file_grew_too_wide_is_refused(cx: &mut TestAppContext) {
    let mut preview = open_preview("wide.csv", &as_wide_as(499), cx).await;
    preview.right_click("csv-header-0");
    // Another row grows, so that neither the header nor what was clicked has changed.
    let end = preview.text().len() - 1;
    preview.type_elsewhere(end..end, &",".repeat(499));
    let before = preview.text();

    preview.keys("end up enter");

    assert_eq!(preview.text(), before);
    assert!(preview.told());
}
