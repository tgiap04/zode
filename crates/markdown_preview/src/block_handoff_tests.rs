use editor::MultiBufferOffset;
use gpui::{Modifiers, MouseButton, Pixels, Point, TestAppContext, point, px};
use ui::design_metrics::markdown as markdown_metrics;

use crate::block_editing_tests::{Harness, open_preview_of};
use crate::table_grid_tests::open_source;

/// The open block and where its caret is.
fn caret(harness: &mut Harness) -> (String, usize) {
    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, _, cx| {
        let head = editor
            .selections
            .newest::<MultiBufferOffset>(&editor.display_snapshot(cx))
            .head()
            .0;
        (editor.text(cx), head)
    })
}

fn at(block: &str, offset: usize) -> (String, usize) {
    (block.to_string(), offset)
}

/// Points on the first line of a document that starts with a paragraph: its left edge, a little
/// way in, and past its end.
fn first_paragraph_points(harness: &mut Harness) -> [Point<Pixels>; 3] {
    let viewport = harness
        .preview
        .read_with(&harness.cx, |preview, _| preview.scroll_handle.bounds());
    let article_width = viewport
        .size
        .width
        .min(px(markdown_metrics::ARTICLE_MAX_WIDTH));
    let padding = px(markdown_metrics::ARTICLE_PADDING);
    let left = viewport.left() + (viewport.size.width - article_width) / 2. + padding;
    let y = viewport.top() + padding + px(10.);
    [
        point(left + px(1.), y),
        point(left + px(40.), y),
        point(left + article_width - padding - padding - px(5.), y),
    ]
}

#[gpui::test]
async fn test_a_click_opens_the_block_where_it_landed(cx: &mut TestAppContext) {
    let document = "First paragraph here.\n\nSecond one.\n";
    let block = "First paragraph here.";
    let mut harness = open_preview_of(document, cx).await;
    let [start, middle, end] = first_paragraph_points(&mut harness);

    harness.mouse_click(start, 1);
    assert_eq!(caret(&mut harness), at(block, 0));
    harness.press("escape");

    harness.mouse_click(end, 1);
    assert_eq!(caret(&mut harness), at(block, block.len()));
    harness.press("escape");

    harness.mouse_click(middle, 1);
    let (text, offset) = caret(&mut harness);
    assert_eq!(text, block);
    assert!(
        (1..block.len()).contains(&offset),
        "inside the line, got {offset}"
    );
    assert_eq!(harness.source_cursor(), offset);
    harness.press("escape");
    assert_eq!(harness.text(), document);
}

#[gpui::test]
async fn test_dragging_over_rendered_text_opens_nothing(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("First paragraph here.\n", cx).await;
    let [start, _, end] = first_paragraph_points(&mut harness);

    harness
        .cx
        .simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    harness
        .cx
        .simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    harness
        .cx
        .simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    harness.cx.run_until_parked();
    assert_eq!(harness.block_text(), None);
}

const BLOCKS: &str = "# Title\n\nSecond line\nthird line\n\nLast one.\n";
const TITLE: &str = "# Title";
const SECOND: &str = "Second line\nthird line";
const LAST: &str = "Last one.";

#[gpui::test]
async fn test_up_and_down_cross_into_the_neighbouring_blocks(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(BLOCKS, cx).await;
    harness.open_at("tle");
    assert_eq!(caret(&mut harness), at(TITLE, 4));

    harness.press("down");
    assert_eq!(caret(&mut harness), at(SECOND, 4));
    harness.press("down");
    assert_eq!(caret(&mut harness), at(SECOND, 16));
    harness.press("down");
    assert_eq!(caret(&mut harness), at(LAST, 4));
    harness.press("up");
    assert_eq!(caret(&mut harness), at(SECOND, 16));
    harness.press("up");
    assert_eq!(caret(&mut harness), at(SECOND, 4));
    harness.press("up");
    assert_eq!(caret(&mut harness), at(TITLE, 4));
    // Nothing above, so the key stays the editor's.
    harness.press("up");
    assert_eq!(caret(&mut harness), at(TITLE, 0));

    harness.press("down down down down");
    assert_eq!(caret(&mut harness).0, LAST);
    assert_eq!(harness.text(), BLOCKS);
}

#[gpui::test]
async fn test_left_and_right_cross_at_the_ends_of_a_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(BLOCKS, cx).await;
    harness.open_at("Second");

    harness.press("left");
    assert_eq!(caret(&mut harness), at(TITLE, TITLE.len()));
    harness.press("right");
    assert_eq!(caret(&mut harness), at(SECOND, 0));
    harness.press("down end right");
    assert_eq!(caret(&mut harness), at(LAST, 0));
    harness.press("left");
    assert_eq!(caret(&mut harness), at(SECOND, SECOND.len()));

    harness.open_at("# Title");
    harness.press("left");
    assert_eq!(caret(&mut harness), at(TITLE, 0));
    harness.open_at("one.");
    harness.press("end right");
    assert_eq!(caret(&mut harness), at(LAST, LAST.len()));
    assert_eq!(harness.text(), BLOCKS);
}

#[gpui::test]
async fn test_a_selection_or_several_cursors_keep_the_keys_in_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(BLOCKS, cx).await;
    harness.open_at("Second");

    harness.press("shift-down shift-down shift-down");
    assert_eq!(caret(&mut harness).0, SECOND);
    harness.press("left left");
    assert_eq!(caret(&mut harness), at(TITLE, TITLE.len()));

    harness.open_at("Second");
    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([
                MultiBufferOffset(0)..MultiBufferOffset(0),
                MultiBufferOffset(SECOND.len())..MultiBufferOffset(SECOND.len()),
            ])
        });
    });
    harness.press("down left up");
    assert_eq!(harness.block_text().as_deref(), Some(SECOND));
    assert_eq!(harness.text(), BLOCKS);
}

#[gpui::test]
async fn test_backspace_at_the_start_joins_the_block_above(cx: &mut TestAppContext) {
    for above in ["One.", "# One", "- one", "> one"] {
        let document = format!("{above}\n\nTwo.\n");
        let joined = format!("{above}Two.");
        let mut harness = open_preview_of(&document, cx).await;
        harness.open_at("Two");

        harness.press("backspace");
        assert_eq!(harness.text(), format!("{joined}\n"), "{above}");
        assert_eq!(caret(&mut harness), at(&joined, above.len()));
        harness.press("secondary-z");
        assert_eq!(harness.text(), document, "one undo splits them again");
    }
}

#[gpui::test]
async fn test_backspace_only_moves_up_where_joining_would_break_the_markup(
    cx: &mut TestAppContext,
) {
    for (document, needle, above) in [
        ("```\ncode\n```\n\nTwo.\n", "Two", "```\ncode\n```"),
        // A table is a grid, and the cursor lands at the end of its last cell.
        ("| a |\n|---|\n\nTwo.\n", "Two", "a"),
        ("---\n\nTwo.\n", "Two", "---"),
        ("Đầu\n===\n\nTwo.\n", "Two", "Đầu\n==="),
        ("One.\n\n## Two\n", "## Two", "One."),
        ("One.\n\n- two\n", "- two", "One."),
        // The definition below a paragraph opens with it, and is not a line to write on.
        ("One.\n\n[a]: b\n\nTwo.\n", "Two", "One.\n\n[a]: b"),
        ("## One {#first}\n\nTwo.\n", "Two", "## One {#first}"),
    ] {
        let mut harness = open_preview_of(document, cx).await;
        harness.open_at(needle);

        harness.press("backspace");
        assert_eq!(harness.text(), document);
        assert_eq!(caret(&mut harness), at(above, above.len()));
    }

    let mut harness = open_preview_of("One.\n", cx).await;
    harness.open_at("One");
    harness.press("backspace");
    assert_eq!(caret(&mut harness), at("One.", 0));
    assert_eq!(harness.text(), "One.\n");
}

#[gpui::test]
async fn test_enter_at_the_end_starts_a_block_below(cx: &mut TestAppContext) {
    let document = "One.\n\nTwo.\n";
    let mut harness = open_preview_of(document, cx).await;
    harness.open_at("One");

    harness.press("end enter");
    assert_eq!(caret(&mut harness), at("", 0));
    harness.type_text("New");
    assert_eq!(harness.text(), "One.\n\nNew\n\nTwo.\n");
    assert_eq!(caret(&mut harness), at("New", 3));

    // Backspace takes the empty block away again, to the byte.
    harness.open_at("Two");
    harness.press("end enter backspace");
    assert_eq!(harness.text(), "One.\n\nNew\n\nTwo.\n");
    assert_eq!(caret(&mut harness), at("Two.", 4));

    // At the end of the file, and undone.
    harness.press("enter");
    harness.type_text("Z");
    assert_eq!(harness.text(), "One.\n\nNew\n\nTwo.\n\nZ\n");
    harness.open_at("Two");
    harness.press("end enter secondary-z");
    assert_eq!(harness.text(), "One.\n\nNew\n\nTwo.\n\nZ\n");
}

#[gpui::test]
async fn test_enter_starts_a_block_only_where_the_block_has_ended(cx: &mut TestAppContext) {
    // With the next block on the very next line, a blank line is put between them.
    let mut harness = open_preview_of("One.\n# Two\n", cx).await;
    harness.open_at("One");
    harness.press("end enter");
    harness.type_text("X");
    assert_eq!(harness.text(), "One.\n\nX\n\n# Two\n");

    let mut harness = open_preview_of("```\ncode\n```\n", cx).await;
    harness.open_at("code");
    harness.press("down end enter");
    harness.type_text("x");
    assert_eq!(harness.text(), "```\ncode\n```\n\nx\n");

    // Inside a fence that is not closed yet, and at the end of a list item, the line only breaks.
    let mut harness = open_preview_of("```\ncode\n", cx).await;
    harness.open_at("code");
    harness.press("end enter");
    assert_eq!(harness.text(), "```\ncode\n\n");

    let mut harness = open_preview_of("- a\n", cx).await;
    harness.open_at("a");
    harness.press("end enter");
    assert_eq!(harness.block_text().as_deref(), Some("- a\n"));
    // On the blank line that leaves, the list is over.
    harness.press("enter");
    harness.type_text("b");
    assert_eq!(harness.text(), "- a\n\nb\n");

    let mut harness = open_preview_of("- a\n- \n", cx).await;
    harness.open_at("a");
    harness.press("down end enter");
    harness.type_text("b");
    assert_eq!(harness.text(), "- a\n\nb\n");
}

#[gpui::test]
async fn test_moving_through_every_block_changes_nothing(cx: &mut TestAppContext) {
    // The tables are the odd shapes a grid must not rewrite: no outer pipes, short and long
    // rows, padding, a pipe in code, a `<br>`; and two that stay source, in a list and a quote.
    let document = "# Đầu 🎉\n\nA **bold** [link](u).\n\n- one\n- two\n\n> quoted\n\n```\ncode\n```\n\n| a |\n|---|\n| 1 |\n\n---\n\n<div>\nhtml\n</div>\n\nbare|table\n:-|-:\n`x\\|y`|**z**\n\n| a | b | c |\n|:--|:-:|--:|\n| 1 |\n| 1 | 2 | 3 | spare |\n|   padded   | x<br>y | \\\\| c |\n||\n\nBetween.\n\n- item\n\n  | listed |\n  |---|\n\nAgain.\n\n> | quoted |\n> |---|\n\nlast";
    let mut harness = open_preview_of(document, cx).await;
    harness.open_at("Đầu");
    let mut visited = vec![open_source(&mut harness)];
    for key in ["down", "up"] {
        for _ in 0..60 {
            harness.press(key);
            let block = open_source(&mut harness);
            if visited.last() != Some(&block) {
                visited.push(block);
            }
        }
    }
    assert_eq!(visited.len(), 15 + 14, "{visited:?}");
    for key in ["right", "left"] {
        for _ in 0..400 {
            harness.press(key);
        }
    }
    harness.press("escape");
    assert_eq!(harness.text(), document);
    let dirty = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).is_dirty(cx)
    });
    assert!(!dirty);
}

#[gpui::test]
async fn test_moving_to_another_block_keeps_the_page_up(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(BLOCKS, cx).await;
    harness.open_at("Second");
    let draws = |harness: &mut Harness| {
        harness.preview.read_with(&harness.cx, |preview, _| {
            preview.whole_page_draws_over_a_block
        })
    };
    let before = draws(&mut harness);

    harness.press("down down");
    assert_eq!(caret(&mut harness).0, LAST);
    harness.press("up");
    assert_eq!(caret(&mut harness).0, SECOND);
    assert_eq!(
        draws(&mut harness),
        before,
        "the rendered blocks never left"
    );

    let editor = harness.block_editor().expect("a block is open");
    let focused = harness
        .cx
        .update(|window, cx| gpui::Focusable::focus_handle(&editor, cx).is_focused(window));
    assert!(focused);
    harness.type_text("X");
    assert_eq!(harness.text(), BLOCKS.replace("third", "Xthird"));
}

// Pressed in one go, before the page around the next block has been parsed.
#[gpui::test]
async fn test_keys_typed_right_after_crossing_land_in_the_new_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(BLOCKS, cx).await;
    harness.open_at("Second");

    harness.press("down down X");
    assert_eq!(harness.text(), BLOCKS.replace("Last", "XLast"));
    assert_eq!(caret(&mut harness), at("XLast one.", 1));
}

#[gpui::test]
async fn test_enter_never_removes_a_line_that_holds_text(cx: &mut TestAppContext) {
    // Each last line goes on with the paragraph above, whatever it looks like.
    for (document, needle) in [
        ("> Năm đó\n> 1984.\n", "1984"),
        ("- sinh năm\n  1984.\n", "1984"),
        ("> Xem mục\n> 7)\n", "7)"),
    ] {
        let mut harness = open_preview_of(document, cx).await;
        harness.open_at(needle);
        harness.press("end enter");
        assert_eq!(
            harness.text().trim_end(),
            document.trim_end(),
            "{document:?}"
        );
        assert!(
            harness.text().len() > document.len(),
            "the line only breaks"
        );
        harness.press("secondary-z");
        assert_eq!(harness.text(), document);
    }
}

#[gpui::test]
async fn test_enter_on_an_empty_item_or_quote_line_leaves_the_block(cx: &mut TestAppContext) {
    for (document, left) in [
        ("- một\n- \n", "- một\n\nx\n"),
        ("1. một\n2. \n", "1. một\n\nx\n"),
        ("- [ ] một\n- [ ] \n", "- [ ] một\n\nx\n"),
        ("> một\n>\n", "> một\n\nx\n"),
        ("> - một\n> - \n", "> - một\n\nx\n"),
    ] {
        let mut harness = open_preview_of(document, cx).await;
        harness.open_at("một");
        harness.press("down end enter");
        harness.type_text("x");
        assert_eq!(harness.text(), left, "{document:?}");
    }
}

#[gpui::test]
async fn test_backspace_does_not_join_text_onto_a_callout_marker(cx: &mut TestAppContext) {
    for above in ["> [!NOTE]", "> [!warning]  "] {
        let document = format!("{above}\n\nHai.\n");
        let mut harness = open_preview_of(&document, cx).await;
        harness.open_at("Hai");
        harness.press("backspace");
        assert_eq!(harness.text(), document, "{above:?}");
        assert_eq!(harness.block_text().as_deref(), Some(above));
    }
    // With a line under the marker, the text goes onto that one.
    let mut harness = open_preview_of("> [!NOTE]\n> một\n\nHai.\n", cx).await;
    harness.open_at("Hai");
    harness.press("backspace");
    assert_eq!(harness.text(), "> [!NOTE]\n> mộtHai.\n");
}
