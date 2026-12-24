use gpui::{Modifiers, TestAppContext, point, px};

use crate::block_editing::root_block_starts;
use crate::block_editing_tests::{Harness, open_preview_of};
use crate::markdown_preview_view::Piece;

const FRONT_MATTER: &str = "---\ntitle: Kế hoạch\ntags: [a, b]\n---";

const CALLOUTS: &str = "> [!NOTE]\n> one\n\n> [!TIP]\n> two\n\n> [!IMPORTANT]\n> three\n\n\
                        > [!WARNING]\n> four\n\n> [!CAUTION]\n> five";

fn document() -> String {
    format!("{FRONT_MATTER}\n\n# Head\n\n{CALLOUTS}\n\nLast.\n")
}

fn caret_block(harness: &mut Harness) -> Option<String> {
    harness.block_text()
}

fn drawn(harness: &mut Harness, selector: &'static str) -> bool {
    harness.cx.debug_bounds(selector).is_some()
}

#[test]
fn front_matter_is_not_a_block_of_the_page() {
    let text = document();
    let first = text.find("# Head");
    assert_eq!(root_block_starts(&text).first().copied(), first);
    assert_eq!(root_block_starts(&text).len(), 7);
    // A divider with text under it further down is still what it was.
    assert_eq!(root_block_starts("a\n\n---\nb: 1\n---\n"), [0, 3, 7]);
}

#[gpui::test]
async fn test_front_matter_and_callouts_are_drawn_as_their_own_boxes(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(&document(), cx).await;

    let boxes = [
        "markdown-front-matter",
        "markdown-callout-note",
        "markdown-callout-tip",
        "markdown-callout-important",
        "markdown-callout-warning",
        "markdown-callout-caution",
    ];
    for selector in boxes {
        assert!(drawn(&mut harness, selector), "{selector}");
    }

    // They stay while a block further down is open.
    harness.open_at("Last");
    for selector in boxes {
        assert!(drawn(&mut harness, selector), "{selector} beside a block");
    }
}

#[gpui::test]
async fn test_front_matter_is_read_only_in_the_preview(cx: &mut TestAppContext) {
    let document = document();
    let mut harness = open_preview_of(&document, cx).await;

    let box_bounds = harness
        .cx
        .debug_bounds("markdown-front-matter")
        .expect("front matter is drawn");
    harness.cx.simulate_click(
        point(box_bounds.left() + px(30.), box_bounds.center().y),
        Modifiers::default(),
    );
    harness.cx.run_until_parked();
    assert_eq!(caret_block(&mut harness), None);
    harness.click_at_offset(Piece::Whole, 8);
    assert_eq!(caret_block(&mut harness), None);

    // The keys stop at the first block under it.
    harness.open_at("Head");
    harness.press("up left");
    assert_eq!(caret_block(&mut harness).as_deref(), Some("# Head"));
    harness.press("backspace");
    harness.press("escape");
    assert_eq!(harness.text(), document);
}

#[gpui::test]
async fn test_moving_past_front_matter_and_callouts_changes_nothing(cx: &mut TestAppContext) {
    let document = document();
    let mut harness = open_preview_of(&document, cx).await;
    harness.open_at("Head");

    let mut visited = vec![harness.block_text().unwrap_or_default()];
    for key in ["down", "up"] {
        for _ in 0..30 {
            harness.press(key);
            let block = harness.block_text().unwrap_or_default();
            if visited.last() != Some(&block) {
                visited.push(block);
            }
        }
    }
    assert_eq!(visited.len(), 7 + 6, "{visited:?}");
    assert!(
        visited.iter().all(|block| !block.contains("title:")),
        "{visited:?}"
    );
    for key in ["right", "left"] {
        for _ in 0..90 {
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
