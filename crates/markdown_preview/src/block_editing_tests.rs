use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

use editor::{Editor, MultiBufferOffset};
use gpui::{
    AppContext as _, Entity, Focusable as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    Pixels, Point, TestAppContext, VisualTestContext, point, px,
};
use language::{Capability, Language, LanguageConfig, LanguageMatcher};
use markdown::{Markdown, MarkdownOptions};
use project::{FakeFs, Fs as _, Project};
use serde_json::json;
use ui::design_metrics::markdown as markdown_metrics;
use util::path;
use util::rel_path::rel_path;
use workspace::dock::{DockPosition, test::TestPanel};
use workspace::searchable::{SearchToken, SearchableItem as _};
use workspace::{AppState, MultiWorkspace, SaveIntent, Workspace};

use crate::block_editing::root_block_starts;
use crate::markdown_formatting::BlockTemplate;
use crate::markdown_preview_view::{MarkdownPreviewView, Piece, handle_url_click};
use crate::table_grid_tests::open_source;
use crate::{FinishEditingBlock, OpenPreview, ToggleBold};

const DOCUMENT: &str =
    "# Title\n\nSecond paragraph with a word.\n\n- [ ] task\n- other\n\nLast one.\n";

pub(crate) struct Harness {
    pub(crate) fs: Arc<FakeFs>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) source: Entity<Editor>,
    pub(crate) preview: Entity<MarkdownPreviewView>,
    pub(crate) cx: VisualTestContext,
}

/// `README.md` holding `content`, shown as a preview that took over its editor's tab, with the
/// platform's default keymap loaded.
pub(crate) async fn open_preview_of(content: &str, cx: &mut TestAppContext) -> Harness {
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
    fs.insert_tree(
        path!("/dir"),
        json!({ "README.md": content, "OTHER.md": "# Other\n", "todo.txt": "todo" }),
    )
    .await;
    let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(Arc::new(Language::new(
            LanguageConfig {
                name: "Markdown".into(),
                matcher: LanguageMatcher {
                    path_suffixes: vec!["md".into()],
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        )))
    });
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
    let source = workspace
        .update_in(&mut cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path("README.md")), None, true, window, cx)
        })
        .await
        .expect("opens")
        .downcast::<Editor>()
        .expect("an editor");
    cx.run_until_parked();
    cx.dispatch_action(OpenPreview);
    cx.run_until_parked();
    let preview = workspace
        .read_with(&cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<MarkdownPreviewView>())
        })
        .expect("the preview took the tab");
    Harness {
        fs,
        workspace,
        source,
        preview,
        cx,
    }
}

impl Harness {
    pub(crate) fn text(&mut self) -> String {
        self.source
            .read_with(&self.cx, |editor, cx| editor.text(cx))
    }

    pub(crate) fn block_editor(&mut self) -> Option<Entity<Editor>> {
        self.preview.read_with(&self.cx, |preview, _| {
            preview.block_edit.as_ref().map(|edit| edit.editor.clone())
        })
    }

    pub(crate) fn block_text(&mut self) -> Option<String> {
        let editor = self.block_editor()?;
        Some(editor.read_with(&self.cx, |editor, cx| editor.text(cx)))
    }

    /// Opens the block holding `needle`, as a double-click on it would, cursor before `needle`.
    pub(crate) fn open_at(&mut self, needle: &str) {
        let index = self.text().find(needle).expect("the needle is there");
        self.preview.update_in(&mut self.cx, |preview, window, cx| {
            preview.open_block_at(index, window, cx)
        });
        self.cx.run_until_parked();
    }

    pub(crate) fn select_in_block(&mut self, needle: &str) {
        let editor = self.block_editor().expect("a block is open");
        editor.update_in(&mut self.cx, |editor, window, cx| {
            let start = editor.text(cx).find(needle).expect("the needle is there");
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([
                    MultiBufferOffset(start)..MultiBufferOffset(start + needle.len())
                ])
            });
        });
    }

    pub(crate) fn press(&mut self, keystrokes: &str) {
        self.cx.simulate_keystrokes(keystrokes);
        self.cx.run_until_parked();
    }

    pub(crate) fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    pub(crate) fn insert(&mut self, template: BlockTemplate) {
        self.preview.update_in(&mut self.cx, |preview, window, cx| {
            preview.insert_block(template, window, cx)
        });
        self.cx.run_until_parked();
    }

    pub(crate) fn mouse_click(&mut self, position: Point<Pixels>, click_count: usize) {
        self.cx.simulate_event(MouseDownEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count,
            first_mouse: false,
        });
        self.cx.simulate_event(MouseUpEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count,
        });
        self.cx.run_until_parked();
    }

    /// A click reported at `index` of `piece`, for offsets the pointer cannot be aimed at.
    pub(crate) fn click_at_offset(&mut self, piece: Piece, index: usize) {
        self.preview.update_in(&mut self.cx, |preview, window, cx| {
            preview.source_clicked(piece, index, 1, window, cx);
            preview.open_clicked_block(window, cx);
        });
        self.cx.run_until_parked();
    }

    pub(crate) fn double_click(&mut self, position: Point<Pixels>) {
        self.mouse_click(position, 1);
        self.mouse_click(position, 2);
    }

    /// A point on the first line of the rendered document.
    pub(crate) fn first_line(&mut self) -> Point<Pixels> {
        let viewport = self
            .preview
            .read_with(&self.cx, |preview, _| preview.scroll_handle.bounds());
        let article_width = viewport
            .size
            .width
            .min(px(markdown_metrics::ARTICLE_MAX_WIDTH));
        let padding = px(markdown_metrics::ARTICLE_PADDING);
        point(
            viewport.left() + (viewport.size.width - article_width) / 2. + padding + px(30.),
            // A heading has a 16px margin above it.
            viewport.top() + padding + px(26.),
        )
    }

    /// Gives the editor its tab back and opens a preview in a pane beside it, which is the preview
    /// from here on.
    pub(crate) fn move_preview_to_the_side(&mut self) {
        self.cx.dispatch_action(OpenPreview);
        self.cx.run_until_parked();
        self.cx.dispatch_action(crate::OpenPreviewToTheSide);
        self.cx.run_until_parked();
        let preview = self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .items_of_type::<MarkdownPreviewView>(cx)
                .next()
                .expect("a preview beside the editor")
        });
        self.preview = preview.clone();
        self.cx.update(|window, cx| {
            preview.focus_handle(cx).focus(window, cx);
        });
        self.cx.run_until_parked();
    }

    pub(crate) async fn open_file(&mut self, name: &str) {
        let worktree_id = self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .project()
                .read(cx)
                .worktrees(cx)
                .next()
                .expect("one worktree")
                .read(cx)
                .id()
        });
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.open_path((worktree_id, rel_path(name)), None, true, window, cx)
            })
            .await
            .expect("opens");
        self.cx.run_until_parked();
    }

    pub(crate) async fn close_source_tab(&mut self) {
        let pane = self
            .workspace
            .read_with(&self.cx, |workspace, _| workspace.pane_for(&self.source))
            .expect("the editor has a tab");
        let id = self.source.entity_id();
        pane.update_in(&mut self.cx, |pane, window, cx| {
            pane.close_item_by_id(id, SaveIntent::Close, window, cx)
        })
        .await
        .expect("closes");
        self.cx.run_until_parked();
    }

    /// Lets the re-parse that an edit from elsewhere waits for happen.
    pub(crate) fn wait_for_the_page(&mut self) {
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
    }

    pub(crate) fn source_cursor(&mut self) -> usize {
        self.source.update_in(&mut self.cx, |editor, _, cx| {
            editor
                .selections
                .newest::<MultiBufferOffset>(&editor.display_snapshot(cx))
                .head()
                .0
        })
    }
}

#[gpui::test]
async fn test_one_click_on_a_block_opens_exactly_its_source(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;

    let title = harness.first_line();
    harness.mouse_click(title, 1);
    assert_eq!(harness.block_text().as_deref(), Some("# Title"));
    let editor = harness.block_editor().expect("a block is open");
    let focused = harness
        .cx
        .update(|window, cx| editor.focus_handle(cx).is_focused(window));
    assert!(focused, "typing goes to the block that was opened");

    // A click on another block while one is open goes straight to that block.
    let below = editor
        .read_with(&harness.cx, |editor, _| editor.last_bounds().copied())
        .expect("the block editor was painted");
    harness.mouse_click(point(title.x, below.bottom() + px(20.)), 1);
    assert_eq!(
        harness.block_text().as_deref(),
        Some("Second paragraph with a word.")
    );
    let cursor = harness.source_cursor();
    assert!(
        (9..38).contains(&cursor),
        "the source editor's cursor follows the click, got {cursor}"
    );

    harness.press("escape");
    assert_eq!(harness.block_text(), None);

    // The second click of a double-click lands in the block the first one opened.
    harness.double_click(title);
    assert_eq!(harness.block_text().as_deref(), Some("# Title"));
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_a_preview_beside_its_editor_closes_the_block_when_the_editor_is_focused(
    cx: &mut TestAppContext,
) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.move_preview_to_the_side();

    harness.open_at("Second");
    harness.type_text("A ");
    assert_eq!(harness.text(), DOCUMENT.replace("Second", "A Second"));
    assert!(
        harness.block_text().is_some(),
        "typing keeps the block open"
    );

    let source = harness.source.clone();
    harness.cx.update(|window, cx| {
        source.focus_handle(cx).focus(window, cx);
    });
    harness.cx.run_until_parked();
    assert_eq!(harness.block_text(), None);
}

// With the source tab gone, nothing in the window would ask before dropping what was typed.
#[gpui::test]
async fn test_a_preview_whose_source_tab_was_closed_writes_nothing(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.move_preview_to_the_side();
    harness.close_source_tab().await;

    assert_eq!(
        harness.cx.debug_bounds("markdown-preview-toolbar-bold"),
        None,
        "no toolbar"
    );
    let title = harness.first_line();
    harness.double_click(title);
    assert_eq!(harness.block_text(), None);

    let marker = DOCUMENT.find("[ ]").expect("a task");
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.toggle_task_marker(marker..marker + 3, true, window, cx)
        });
    harness.insert(BlockTemplate::Divider);
    harness.cx.dispatch_action(editor::actions::Undo);
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), DOCUMENT);
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_closing_the_source_tab_closes_the_open_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.move_preview_to_the_side();
    harness.open_at("Second");
    assert!(harness.block_text().is_some());

    harness.close_source_tab().await;
    assert_eq!(harness.block_text(), None);
    assert_eq!(
        harness.cx.debug_bounds("markdown-preview-toolbar-bold"),
        None,
        "no toolbar"
    );
}

#[gpui::test]
async fn test_saving_from_a_preview_beside_its_editor_writes_the_file(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.move_preview_to_the_side();
    harness.open_at("Second");
    harness.type_text("A ");

    harness.press("secondary-s");
    let saved = harness
        .fs
        .load(path!("/dir/README.md").as_ref())
        .await
        .expect("the file is there");
    assert_eq!(saved, DOCUMENT.replace("Second", "A Second"));
    let dirty = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).is_dirty(cx)
    });
    assert!(!dirty);
    assert_eq!(
        harness.block_text().as_deref(),
        Some("A Second paragraph with a word."),
        "saving leaves the block open"
    );
}

#[gpui::test]
async fn test_a_block_inserted_out_of_view_is_scrolled_to(cx: &mut TestAppContext) {
    let document = "A paragraph that takes a line.\n\n".repeat(200);
    let mut harness = open_preview_of(&document, cx).await;

    harness.insert(BlockTemplate::Table);
    let editor = harness.block_editor().expect("a block is open");
    let editor_bounds = editor
        .read_with(&harness.cx, |editor, _| editor.last_bounds().copied())
        .expect("the block editor was painted");
    let viewport = harness
        .preview
        .read_with(&harness.cx, |preview, _| preview.scroll_handle.bounds());
    assert!(
        editor_bounds.top() >= viewport.top() && editor_bounds.top() < viewport.bottom(),
        "the new block starts in view: {editor_bounds:?} in {viewport:?}"
    );
}

#[gpui::test]
async fn test_typing_changes_only_the_open_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;

    harness.open_at("paragraph");
    harness.type_text("short ");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("paragraph", "short paragraph")
    );

    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        editor.select_all(&editor::actions::SelectAll, window, cx)
    });
    harness.type_text("Replaced 🎉");
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("Second paragraph with a word.", "Replaced 🎉")
    );
    assert_eq!(harness.block_text().as_deref(), Some("Replaced 🎉"));
}

#[gpui::test]
async fn test_enter_breaks_the_line_and_escape_closes_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;

    harness.open_at("one.");
    harness.press("enter");
    let edited = DOCUMENT.replace("Last one.", "Last \none.");
    assert_eq!(harness.text(), edited);

    harness.press("escape");
    assert_eq!(harness.block_text(), None);
    assert_eq!(harness.text(), edited, "closing keeps the edit");
    let preview = harness.preview.clone();
    let focused = harness
        .cx
        .update(|window, cx| preview.focus_handle(cx).is_focused(window));
    assert!(focused, "the preview's keys work again");

    harness.open_at("Last");
    assert_eq!(harness.block_text().as_deref(), Some("Last \none."));
    harness.cx.dispatch_action(FinishEditingBlock);
    harness.cx.run_until_parked();
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_formatting_keys_toggle_the_selection(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");
    harness.select_in_block("word");

    harness.press("secondary-b");
    assert_eq!(harness.text(), DOCUMENT.replace("word", "**word**"));
    harness.press("secondary-b");
    assert_eq!(harness.text(), DOCUMENT);
    harness.press("secondary-i");
    assert_eq!(harness.text(), DOCUMENT.replace("word", "_word_"));
    harness.press("secondary-z");
    assert_eq!(harness.text(), DOCUMENT, "a format is one step to undo");

    // Outside a block the same action has nothing to act on.
    harness.press("escape");
    harness.cx.dispatch_action(ToggleBold);
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), DOCUMENT);
}

fn click_button(harness: &mut Harness, button: &'static str) {
    let bounds = harness
        .cx
        .debug_bounds(button)
        .expect("the button is on screen");
    harness.mouse_click(bounds.center(), 1);
}

#[gpui::test]
async fn test_every_toolbar_button_edits_the_open_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let paragraph = "Second paragraph with a word.";
    let after_paragraph =
        |block: &str| DOCUMENT.replace("a word.\n", &format!("a word.\n\n{block}\n"));
    let cases = [
        (
            "markdown-preview-toolbar-bold",
            DOCUMENT.replace("word", "**word**"),
        ),
        (
            "markdown-preview-toolbar-italic",
            DOCUMENT.replace("word", "_word_"),
        ),
        (
            "markdown-preview-toolbar-strikethrough",
            DOCUMENT.replace("word", "~~word~~"),
        ),
        (
            "markdown-preview-toolbar-code",
            DOCUMENT.replace("word", "`word`"),
        ),
        (
            "markdown-preview-toolbar-link",
            DOCUMENT.replace("word", "[word](url)"),
        ),
        (
            "markdown-preview-toolbar-heading-1",
            DOCUMENT.replace(paragraph, &format!("# {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-heading-2",
            DOCUMENT.replace(paragraph, &format!("## {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-heading-3",
            DOCUMENT.replace(paragraph, &format!("### {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-bullet-list",
            DOCUMENT.replace(paragraph, &format!("- {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-numbered-list",
            DOCUMENT.replace(paragraph, &format!("1. {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-task-list",
            DOCUMENT.replace(paragraph, &format!("- [ ] {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-quote",
            DOCUMENT.replace(paragraph, &format!("> {paragraph}")),
        ),
        (
            "markdown-preview-toolbar-code-block",
            after_paragraph("```\n\n```"),
        ),
        (
            "markdown-preview-toolbar-table",
            after_paragraph(
                "| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |",
            ),
        ),
        ("markdown-preview-toolbar-divider", after_paragraph("---")),
    ];

    for (button, expected) in cases {
        harness.open_at("Second");
        harness.select_in_block("word");
        click_button(&mut harness, button);
        assert_eq!(harness.text(), expected, "{button}");
        harness.press("secondary-z");
        assert_eq!(harness.text(), DOCUMENT, "{button} is one step to undo");
        harness.press("escape");
    }

    // Body Text takes a prefix off, so it needs a block that has one.
    harness.open_at("Title");
    click_button(&mut harness, "markdown-preview-toolbar-body");
    assert_eq!(harness.text(), DOCUMENT.replace("# Title", "Title"));
    // The focus stayed in the block, so typing goes on where it was.
    harness.type_text("New ");
    assert_eq!(harness.text(), DOCUMENT.replace("# Title", "New Title"));
}

#[gpui::test]
async fn test_an_insert_button_works_with_no_block_open(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;

    click_button(&mut harness, "markdown-preview-toolbar-table");
    let table = "| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |";
    assert_eq!(harness.text(), format!("{DOCUMENT}\n{table}\n"));
    assert_eq!(open_source(&mut harness).as_deref(), Some(table));
    // A table opens as a grid, on its first title.
    assert_eq!(harness.block_text().as_deref(), Some("Column 1"));
}

#[gpui::test]
async fn test_undo_and_redo_are_the_buffers(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Last");
    harness.type_text("V");
    let typed = DOCUMENT.replace("Last", "VLast");
    harness.press("escape");

    // Opened again, the block has no history of its own, yet the buffer's is all there.
    harness.open_at("VLast");
    harness.press("secondary-z");
    assert_eq!(harness.text(), DOCUMENT);
    harness.press("secondary-shift-z");
    assert_eq!(harness.text(), typed);

    harness.press("escape");
    harness.press("secondary-z");
    assert_eq!(
        harness.text(),
        DOCUMENT,
        "with no block open, on the preview"
    );
    harness.press("secondary-shift-z");
    assert_eq!(harness.text(), typed);
}

#[gpui::test]
async fn test_inserting_with_no_block_open_appends_and_opens(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;

    harness.insert(BlockTemplate::Table);
    let table = "| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |";
    assert_eq!(harness.text(), format!("{DOCUMENT}\n{table}\n"));
    assert_eq!(open_source(&mut harness).as_deref(), Some(table));
    // A table opens as a grid, on its first title.
    assert_eq!(harness.block_text().as_deref(), Some("Column 1"));
    harness.type_text("Name");
    assert!(
        harness.text().contains("| Name     | Column 2 |"),
        "the first header cell is selected, ready to be typed over"
    );
}

#[gpui::test]
async fn test_inserting_after_the_open_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");

    harness.insert(BlockTemplate::Divider);
    assert_eq!(
        harness.text(),
        DOCUMENT.replace("a word.\n", "a word.\n\n---\n")
    );
    assert_eq!(harness.block_text().as_deref(), Some("---"));
    harness.press("secondary-z");
    assert_eq!(harness.text(), DOCUMENT, "one undo takes the block out");
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_inserting_into_an_empty_document(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("", cx).await;

    harness.insert(BlockTemplate::Code);
    assert_eq!(harness.text(), "```\n\n```\n");
    harness.type_text("let a = 1;");
    assert_eq!(harness.text(), "```\nlet a = 1;\n```\n");
}

#[gpui::test]
async fn test_a_read_only_buffer_opens_no_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton().expect("one buffer")
    });
    buffer.update(&mut harness.cx, |buffer, cx| {
        buffer.set_capability(Capability::ReadOnly, cx)
    });
    harness.cx.run_until_parked();

    assert_eq!(
        harness.cx.debug_bounds("markdown-preview-toolbar-table"),
        None,
        "no toolbar"
    );
    let title = harness.first_line();
    harness.double_click(title);
    assert_eq!(harness.block_text(), None);
    harness.insert(BlockTemplate::Divider);
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_a_buffer_turning_read_only_closes_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");
    assert!(harness.block_text().is_some());

    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton().expect("one buffer")
    });
    buffer.update(&mut harness.cx, |buffer, cx| {
        buffer.set_capability(Capability::ReadOnly, cx)
    });
    harness.cx.run_until_parked();
    assert_eq!(harness.block_text(), None);
    assert_eq!(
        harness.cx.debug_bounds("markdown-preview-toolbar-table"),
        None,
        "no toolbar"
    );
}

#[gpui::test]
async fn test_a_following_preview_closes_the_block_when_it_switches_files(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.cx.dispatch_action(OpenPreview);
    harness.cx.run_until_parked();
    harness.cx.dispatch_action(crate::OpenFollowingPreview);
    harness.cx.run_until_parked();
    harness.preview = harness
        .workspace
        .read_with(&harness.cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<MarkdownPreviewView>())
        })
        .expect("a following preview");
    harness.open_at("Second");
    harness.type_text("A ");
    let typed = DOCUMENT.replace("Second", "A Second");

    harness.open_file("OTHER.md").await;
    assert_eq!(harness.block_text(), None);
    assert_eq!(harness.text(), typed, "what was typed stays in its file");
    let shown = harness.preview.read_with(&harness.cx, |preview, cx| {
        preview
            .editable_source(cx)
            .map(|(editor, _)| editor.read(cx).text(cx))
    });
    assert_eq!(
        shown.as_deref(),
        Some("# Other\n"),
        "and the preview moved on"
    );
}

#[gpui::test]
async fn test_task_checkboxes_toggle_with_and_without_an_open_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let marker = DOCUMENT.find("[ ]").expect("a task");
    let toggle = |harness: &mut Harness, range: std::ops::Range<usize>, checked: bool| {
        harness
            .preview
            .update_in(&mut harness.cx, |preview, window, cx| {
                preview.toggle_task_marker(range, checked, window, cx)
            });
        harness.cx.run_until_parked();
    };

    toggle(&mut harness, marker..marker + 3, true);
    assert_eq!(harness.text(), DOCUMENT.replace("[ ]", "[x]"));

    harness.open_at("Second");
    toggle(&mut harness, marker..marker + 3, false);
    assert_eq!(harness.text(), DOCUMENT);
    assert!(harness.block_text().is_some(), "the block stays open");

    // A checkbox drawn before the text moved must not write over what is there now.
    toggle(&mut harness, marker - 1..marker + 2, true);
    assert_eq!(harness.text(), DOCUMENT);
}

// The checkbox is drawn by the piece after the block, which counts from its own start.
#[gpui::test]
async fn test_clicking_a_checkbox_below_the_open_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let text_left = harness.first_line().x - px(30.);
    // The checkbox has no name to find it by; try the points where the first item below the
    // block can be until one of them reaches it.
    let points = (0..10).flat_map(|row| (0..8).map(move |column| (column, row)));
    let mut toggled = false;
    for (column, row) in points {
        harness.open_at("Second");
        let below = harness
            .block_editor()
            .expect("a block is open")
            .read_with(&harness.cx, |editor, _| editor.last_bounds().copied())
            .expect("the block editor was painted")
            .bottom();
        harness.mouse_click(
            point(
                text_left + px(6. * column as f32),
                below + px(8. + 6. * row as f32),
            ),
            1,
        );
        if harness.text() != DOCUMENT {
            toggled = true;
            break;
        }
    }
    assert!(toggled, "a click reached the checkbox");
    assert_eq!(harness.text(), DOCUMENT.replace("[ ]", "[x]"));
    assert_eq!(
        harness.block_text().as_deref(),
        Some("Second paragraph with a word."),
        "toggling a task does not dismiss the block"
    );
}

#[gpui::test]
async fn test_switching_to_another_tab_closes_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");

    harness.open_file("todo.txt").await;
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_a_reload_from_disk_closes_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");

    harness
        .fs
        .insert_file(path!("/dir/README.md"), b"# Rewritten\n".to_vec())
        .await;
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), "# Rewritten\n");
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_edits_from_elsewhere_reach_the_rendered_pieces(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");

    harness.source.update_in(&mut harness.cx, |editor, _, cx| {
        let end = editor.text(cx).len();
        editor.edit(
            [
                (MultiBufferOffset(0)..MultiBufferOffset(0), "Intro\n\n"),
                (MultiBufferOffset(end)..MultiBufferOffset(end), "Outro\n"),
            ],
            cx,
        );
    });
    harness.cx.run_until_parked();

    let (before, after) = harness.preview.read_with(&harness.cx, |preview, cx| {
        let edit = preview.block_edit.as_ref().expect("still open");
        (
            edit.before.read(cx).source().to_string(),
            edit.after.read(cx).source().to_string(),
        )
    });
    assert_eq!(before, "Intro\n\n# Title\n\n");
    assert_eq!(after, "\n\n- [ ] task\n- other\n\nLast one.\nOutro\n");
    assert_eq!(
        harness.block_text().as_deref(),
        Some("Second paragraph with a word.")
    );
}

#[gpui::test]
async fn test_opening_and_closing_a_block_keeps_the_scroll_position(cx: &mut TestAppContext) {
    let document = "A paragraph that takes a line.\n\n".repeat(200);
    let mut harness = open_preview_of(&document, cx).await;
    let scroll_offset = |harness: &mut Harness| {
        harness
            .preview
            .read_with(&harness.cx, |preview, _| preview.scroll_handle.offset())
    };
    harness.preview.update(&mut harness.cx, |preview, cx| {
        preview.scroll_handle.set_offset(point(px(0.), px(-1500.)));
        cx.notify();
    });
    harness.cx.run_until_parked();
    let before = scroll_offset(&mut harness);

    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.open_block_at(document.len() / 2, window, cx)
        });
    harness.cx.run_until_parked();
    assert!(harness.block_text().is_some());
    assert_eq!(scroll_offset(&mut harness), before);
    harness.press("escape");
    assert_eq!(scroll_offset(&mut harness), before);
}

#[gpui::test]
async fn test_the_block_editor_does_not_take_back_the_focus(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    // A panel standing for the terminal or anything else in a dock.
    let panel = harness
        .workspace
        .update_in(&mut harness.cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Right, 100, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.toggle_dock(DockPosition::Right, window, cx);
            panel
        });
    harness.cx.run_until_parked();

    let index = DOCUMENT.find("Second").expect("the paragraph");
    // The focus moves on while the page is still being laid out around the block.
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.open_block_at(index, window, cx);
            window.focus(&panel.focus_handle(cx), cx);
        });
    harness.cx.run_until_parked();

    assert!(harness.block_text().is_some());
    let kept = harness
        .cx
        .update(|window, cx| panel.focus_handle(cx).is_focused(window));
    assert!(kept);
}

#[gpui::test]
async fn test_undo_keeps_a_block_that_was_emptied_by_hand(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");
    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        editor.select_all(&editor::actions::SelectAll, window, cx)
    });
    harness.press("backspace");
    assert_eq!(harness.block_text().as_deref(), Some(""));
    harness.type_text("V");

    harness.press("secondary-z");
    assert_eq!(harness.block_text().as_deref(), Some(""));
    harness.press("secondary-z");
    assert_eq!(harness.text(), DOCUMENT);
    assert_eq!(
        harness.block_text().as_deref(),
        Some("Second paragraph with a word.")
    );
}

#[gpui::test]
async fn test_a_block_deleted_from_elsewhere_closes(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");

    let block = "Second paragraph with a word.";
    let start = DOCUMENT.find(block).expect("the paragraph");
    harness.source.update_in(&mut harness.cx, |editor, _, cx| {
        editor.edit(
            [(
                MultiBufferOffset(start)..MultiBufferOffset(start + block.len()),
                "",
            )],
            cx,
        );
    });
    harness.cx.run_until_parked();
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_formatting_leaves_the_other_cursors_alone(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");
    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([
                MultiBufferOffset(0)..MultiBufferOffset(6),
                MultiBufferOffset(24)..MultiBufferOffset(28),
            ])
        });
    });

    harness.press("secondary-b");
    assert_eq!(harness.text(), DOCUMENT.replace("word", "**word**"));
    let selected = editor.update_in(&mut harness.cx, |editor, _, cx| {
        let text = editor.text(cx);
        editor
            .selections
            .all::<MultiBufferOffset>(&editor.display_snapshot(cx))
            .into_iter()
            .map(|selection| text[selection.start.0..selection.end.0].to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(selected, ["Second", "word"]);
}

// Following a link or a footnote below the block is reading, not a way out of the block.
#[gpui::test]
async fn test_following_a_link_keeps_the_block_open(cx: &mut TestAppContext) {
    let document = "# Title\n\nSecond.\n\n[a rather long link](https://example.com)\n";
    let mut harness = open_preview_of(document, cx).await;
    let link_x = harness.first_line().x;
    for row in 0..10 {
        harness.open_at("Second");
        let below = harness
            .block_editor()
            .expect("a block is open")
            .read_with(&harness.cx, |editor, _| editor.last_bounds().copied())
            .expect("the block editor was painted")
            .bottom();
        harness.mouse_click(point(link_x, below + px(8. + 6. * row as f32)), 1);
        if harness.cx.opened_url().is_some() {
            break;
        }
    }
    assert_eq!(
        harness.cx.opened_url().as_deref(),
        Some("https://example.com")
    );
    assert_eq!(harness.block_text().as_deref(), Some("Second."));
}

#[gpui::test]
async fn test_block_starts_match_the_rendered_document(cx: &mut TestAppContext) {
    let document = "+++\ntitle = 1\n+++\n\n# Title\n\n<div>\nhtml\n</div>\n\n[ref]: a.png\n\n- a\n\n  - b\n\n> quote\n\n---\n\n| a |\n|---|\n\n[^1]: note\n\n```\nx\n```\n";
    let markdown = cx.new(|cx| {
        Markdown::new_with_options(
            document.into(),
            None,
            None,
            MarkdownOptions {
                parse_html: true,
                ..Default::default()
            },
            cx,
        )
    });
    cx.run_until_parked();
    let rendered = markdown.read_with(cx, |markdown, _| {
        markdown.parsed_markdown().root_block_starts().to_vec()
    });
    assert!(!rendered.is_empty());
    assert_eq!(root_block_starts(document), rendered);
}

// What is on screen was parsed before the last edit, so an offset clicked in it can point past the
// end of the document.
#[gpui::test]
async fn test_a_double_click_on_a_stale_rendering_past_the_end(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness
        .source
        .update_in(&mut harness.cx, |editor, window, cx| {
            editor.set_text("x", window, cx);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
            });
        });

    // The re-parse is still waiting out its debounce, so the old title is what gets clicked.
    let title = harness.first_line();
    harness.double_click(title);
    assert_eq!(harness.block_text(), None);
    assert_eq!(harness.source_cursor(), 0);

    // The paragraph that replaces the title sits higher: it has no margin above it.
    harness.wait_for_the_page();
    harness.double_click(point(title.x, title.y - px(16.)));
    assert_eq!(harness.block_text().as_deref(), Some("x"));
    assert_eq!(harness.source_cursor(), 1);

    // An offset past the end is held to it.
    harness.press("escape");
    harness.click_at_offset(Piece::Whole, 500);
    assert_eq!(harness.block_text().as_deref(), Some("x"));
    assert_eq!(harness.source_cursor(), 1);
}

#[gpui::test]
async fn test_a_stale_click_inside_a_character_lands_before_it(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness
        .source
        .update_in(&mut harness.cx, |editor, window, cx| {
            editor.set_text("# đ🎉", window, cx)
        });
    let cursor = harness.source_cursor();
    let click = |harness: &mut Harness| harness.click_at_offset(Piece::Whole, 6);

    click(&mut harness);
    assert_eq!(harness.block_text(), None);
    assert_eq!(harness.source_cursor(), cursor);

    // Byte 6 is inside the last character of the new text, and the cursor lands before it.
    harness.wait_for_the_page();
    click(&mut harness);
    assert_eq!(harness.block_text().as_deref(), Some("# đ🎉"));
    assert_eq!(harness.source_cursor(), 4);
}

#[gpui::test]
async fn test_a_double_click_on_a_stale_rendering_does_nothing(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("# Đầu 🎉\n\nmột.\n", cx).await;
    harness
        .source
        .update_in(&mut harness.cx, |editor, window, cx| {
            editor.set_text("hai\n\n# Đầu 🎉\n\nmột.\n", window, cx)
        });
    let cursor = harness.source_cursor();

    let title = harness.first_line();
    harness.double_click(title);
    assert_eq!(
        harness.block_text(),
        None,
        "not the block now at that offset"
    );
    assert_eq!(harness.source_cursor(), cursor);
}

// Typing leaves what is around the block as it is, so a long document is not copied and compared
// for it on every keystroke.
#[gpui::test]
async fn test_only_edits_around_the_block_rebuild_the_rendered_pieces(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("Second");
    let pieces = |harness: &mut Harness| {
        harness.preview.read_with(&harness.cx, |preview, cx| {
            let edit = preview.block_edit.as_ref().expect("a block is open");
            (
                edit.piece_updates,
                edit.before.read(cx).source().to_string(),
                edit.after.read(cx).source().to_string(),
            )
        })
    };
    let replace = |harness: &mut Harness, replacements: &[(&str, &str)]| {
        let text = harness.text();
        let edits = replacements
            .iter()
            .map(|(old, new)| {
                let start = text.find(old).expect("the text to replace is there");
                (
                    MultiBufferOffset(start)..MultiBufferOffset(start + old.len()),
                    new.to_string(),
                )
            })
            .collect::<Vec<_>>();
        harness.source.update_in(&mut harness.cx, |editor, _, cx| {
            editor.edit(edits, cx);
        });
        harness.cx.run_until_parked();
    };
    let title = "# Title\n\n".to_string();
    let rest = "\n\n- [ ] task\n- other\n\nLast one.\n".to_string();

    harness.type_text("A 🎉 ");
    harness.press("enter");
    harness.press("backspace");
    harness.press("secondary-z");
    replace(&mut harness, &[("word", "words")]);
    assert_eq!(pieces(&mut harness), (0, title, rest.clone()));

    // As long as before, so only where the edit was gives it away.
    replace(&mut harness, &[("Title", "Heads")]);
    assert_eq!(
        pieces(&mut harness),
        (1, "# Heads\n\n".to_string(), rest.clone())
    );
    replace(&mut harness, &[("Last", "Past")]);
    let rest = rest.replace("Last", "Past");
    assert_eq!(
        pieces(&mut harness),
        (2, "# Heads\n\n".to_string(), rest.clone())
    );
    replace(&mut harness, &[("Heads", "Đầu"), ("words", "word")]);
    assert_eq!(
        pieces(&mut harness),
        (3, "# Đầu\n\n".to_string(), rest.clone())
    );

    // A deletion across the start of the block leaves its mark inside it, yet shortens what is
    // before.
    let text = harness.text();
    let block_start = text.find("\n\n").expect("the title ends") + 2;
    harness.source.update_in(&mut harness.cx, |editor, _, cx| {
        editor.edit(
            [(
                MultiBufferOffset(block_start - 1)..MultiBufferOffset(block_start + 1),
                "",
            )],
            cx,
        );
    });
    harness.cx.run_until_parked();
    assert_eq!(pieces(&mut harness), (4, "# Đầu\n".to_string(), rest));
}

// A preview holding its editor's tab keeps that editor off screen, where it cannot use the focus.
// One beside its editor hands it over.
#[gpui::test]
async fn test_a_double_click_on_read_only_text_focuses_only_an_editor_on_screen(
    cx: &mut TestAppContext,
) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton().expect("one buffer")
    });
    buffer.update(&mut harness.cx, |buffer, cx| {
        buffer.set_capability(Capability::ReadOnly, cx)
    });
    harness.cx.run_until_parked();

    // Looked at before the next frame, when the workspace would take a lost focus back.
    let kept = harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.source_clicked(Piece::Whole, 4, 2, window, cx);
            preview.focus_handle(cx).is_focused(window)
        });
    assert!(kept, "the preview keeps its keys");
    harness.cx.run_until_parked();
    assert_eq!(
        harness.source_cursor(),
        4,
        "the cursor still goes where the click was, for when the editor is back"
    );

    harness.move_preview_to_the_side();
    let title = harness.first_line();
    harness.double_click(title);
    let source = harness.source.clone();
    let focused = harness
        .cx
        .update(|window, cx| source.focus_handle(cx).is_focused(window));
    assert!(focused);
}

// The whole document is hidden while a block is open, so a scroll asked of it then would only
// happen once it is back.
#[gpui::test]
async fn test_a_search_match_reached_with_a_block_open_does_not_move_the_page_later(
    cx: &mut TestAppContext,
) {
    let document = "A paragraph that takes a line.\n\n".repeat(200);
    let mut harness = open_preview_of(&document, cx).await;
    let scroll_offset = |harness: &mut Harness| {
        harness
            .preview
            .read_with(&harness.cx, |preview, _| preview.scroll_handle.offset())
    };
    let last = document.rfind("paragraph").expect("a last paragraph");
    let activate_the_match = |harness: &mut Harness| {
        harness
            .preview
            .update_in(&mut harness.cx, |preview, window, cx| {
                preview.activate_match(
                    0,
                    &[last..last + "paragraph".len()],
                    SearchToken::default(),
                    window,
                    cx,
                )
            });
        harness.cx.run_until_parked();
    };

    harness.open_at("A paragraph");
    let before = scroll_offset(&mut harness);
    activate_the_match(&mut harness);
    harness.press("escape");
    assert_eq!(harness.block_text(), None);
    assert_eq!(scroll_offset(&mut harness), before);

    // With the whole document up, the page does go to the match.
    activate_the_match(&mut harness);
    assert_ne!(scroll_offset(&mut harness), before);
}

/// Follows `#target` and says whether the source editor held the focus right after, before a frame
/// lets the workspace take it back from an editor that is off screen.
fn follow_heading_link(harness: &mut Harness) -> Option<bool> {
    let preview = harness.preview.downgrade();
    let workspace = harness.workspace.downgrade();
    let source_focus = harness
        .source
        .read_with(&harness.cx, |editor, cx| editor.focus_handle(cx));
    let focused = Rc::new(Cell::new(None));
    harness.cx.update(|window, cx| {
        handle_url_click("#target".into(), &preview, None, &workspace, window, cx);
        let focused = focused.clone();
        window.defer(cx, move |window, _| {
            focused.set(Some(source_focus.is_focused(window)));
        });
    });
    harness.cx.run_until_parked();
    focused.get()
}

const LINKED: &str = "[đến mục 🎉](#target)\n\nMột đoạn.\n\n## Target\n\nCuối.\n";

#[gpui::test]
async fn test_a_heading_link_leaves_a_hidden_editor_unfocused(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(LINKED, cx).await;
    let heading = LINKED.find("Target\n").expect("the heading is there");

    assert_eq!(
        follow_heading_link(&mut harness),
        Some(false),
        "the editor is off screen"
    );
    assert_eq!(harness.source_cursor(), heading);
}

#[gpui::test]
async fn test_a_heading_link_focuses_an_editor_that_is_on_screen(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(LINKED, cx).await;
    harness.move_preview_to_the_side();
    let heading = LINKED.find("Target\n").expect("the heading is there");

    assert_eq!(follow_heading_link(&mut harness), Some(true));
    assert_eq!(harness.source_cursor(), heading);

    // With its tab closed nothing would ask before dropping it: it is left alone.
    harness.close_source_tab().await;
    harness
        .source
        .update_in(&mut harness.cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
            });
        });
    harness.cx.update(|window, cx| {
        harness.preview.focus_handle(cx).focus(window, cx);
    });
    assert_eq!(follow_heading_link(&mut harness), Some(false));
}

#[gpui::test]
async fn test_escape_goes_back_to_one_cursor_before_it_closes_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("# Đầu 🎉\n\nmột hai một.\n", cx).await;
    harness.open_at("một");
    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        let text = editor.text(cx);
        let second = text.rfind("một").expect("the word is there twice");
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([
                MultiBufferOffset(0)..MultiBufferOffset("một".len()),
                MultiBufferOffset(second)..MultiBufferOffset(second + "một".len()),
            ])
        });
    });
    let cursors = |harness: &mut Harness| {
        editor.read_with(&harness.cx, |editor, _| editor.selections.count())
    };
    assert_eq!(cursors(&mut harness), 2);

    harness.press("escape");
    assert!(harness.block_text().is_some(), "the block stays open");
    assert_eq!(cursors(&mut harness), 1);

    harness.press("escape");
    assert_eq!(harness.block_text(), None);
}

// An edit from elsewhere waits out a debounce before the page is read again, and until then an
// offset from the page points at other text.
#[gpui::test]
async fn test_a_checkbox_on_a_stale_rendering_ticks_nothing(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("- [ ] một\n- [ ] hai\n", cx).await;
    let edited = "- [ ] bốn!\n- [ ] một\n- [ ] hai\n";
    harness
        .source
        .update_in(&mut harness.cx, |editor, window, cx| {
            editor.set_text(edited, window, cx)
        });

    // The box of the first task, where the page still has it.
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.checkbox_clicked(Piece::Whole, 2..5, true, window, cx)
        });
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), edited);

    // Once the page is read again the box on it is the one that is ticked.
    harness.wait_for_the_page();
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.checkbox_clicked(Piece::Whole, 2..5, true, window, cx)
        });
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), edited.replacen("[ ]", "[x]", 1));
}

#[gpui::test]
async fn test_body_keeps_the_block_apart_from_the_line_after_it(cx: &mut TestAppContext) {
    for (document, block, expected) in [
        ("# Đầu 🎉\ntext\n", "Đầu", "Đầu 🎉\n\ntext\n"),
        ("text\n# Đầu 🎉\n", "Đầu", "text\n\nĐầu 🎉\n"),
        ("- mục\n---\n\nx\n", "mục", "mục\n\n---\n\nx\n"),
        // There is nothing to keep it apart from.
        ("# Đầu 🎉\n\ntext\n", "Đầu", "Đầu 🎉\n\ntext\n"),
    ] {
        let mut harness = open_preview_of(document, cx).await;
        harness.open_at(block);
        click_button(&mut harness, "markdown-preview-toolbar-body");
        assert_eq!(harness.text(), expected);
    }
}

// The pointer goes down on one text and comes up on another: what it pressed is gone.
#[gpui::test]
async fn test_a_click_is_forgotten_when_the_text_changes_before_the_release(
    cx: &mut TestAppContext,
) {
    let mut harness = open_preview_of("# Đầu\n\nmột.\n\nhai.\n", cx).await;
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.source_clicked(Piece::Whole, 11, 1, window, cx);
        });
    harness
        .source
        .update_in(&mut harness.cx, |editor, window, cx| {
            editor.set_text("# Đầu\n\nx\n\nmột.\n\nhai.\n", window, cx)
        });
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.open_clicked_block(window, cx);
        });
    harness.cx.run_until_parked();
    assert_eq!(
        harness.block_text(),
        None,
        "not the block now at that offset"
    );
}

#[gpui::test]
async fn test_the_source_switch_opens_the_editor_and_the_preview_comes_back(
    cx: &mut TestAppContext,
) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.open_at("paragraph");

    click_button(&mut harness, "markdown-preview-source-switch");
    let active = |harness: &mut Harness| {
        harness.workspace.read_with(&harness.cx, |workspace, cx| {
            workspace.active_item(cx).map(|item| item.item_id())
        })
    };
    assert_eq!(active(&mut harness), Some(harness.source.entity_id()));
    assert_eq!(harness.block_text(), None);
    assert_eq!(
        harness.source_cursor(),
        DOCUMENT.find("paragraph").expect("the word"),
        "the source opens where the caret was"
    );
    let source = harness.source.clone();
    let focused = harness
        .cx
        .update(|window, cx| source.focus_handle(cx).is_focused(window));
    assert!(focused);

    harness.cx.dispatch_action(OpenPreview);
    harness.cx.run_until_parked();
    let back = harness.workspace.read_with(&harness.cx, |workspace, cx| {
        MarkdownPreviewView::active_replacing_preview(workspace, cx).is_some()
    });
    assert!(back, "the preview has the tab again");
    assert_eq!(harness.text(), DOCUMENT);
}

#[gpui::test]
async fn test_the_source_switch_of_a_preview_beside_its_editor_goes_to_that_editor(
    cx: &mut TestAppContext,
) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    harness.move_preview_to_the_side();

    click_button(&mut harness, "markdown-preview-source-switch");
    let source = harness.source.clone();
    let focused = harness
        .cx
        .update(|window, cx| source.focus_handle(cx).is_focused(window));
    assert!(focused);
}

// Reading the source is not writing to it.
#[gpui::test]
async fn test_a_read_only_preview_still_has_the_source_switch(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(DOCUMENT, cx).await;
    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton().expect("one buffer")
    });
    buffer.update(&mut harness.cx, |buffer, cx| {
        buffer.set_capability(Capability::ReadOnly, cx)
    });
    harness.cx.run_until_parked();

    assert!(
        harness
            .cx
            .debug_bounds("markdown-preview-source-switch")
            .is_some()
    );
    assert_eq!(
        harness.cx.debug_bounds("markdown-preview-toolbar-bold"),
        None
    );
}
