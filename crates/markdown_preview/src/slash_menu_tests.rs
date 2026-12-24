use gpui::{Modifiers, TestAppContext};

use crate::block_editing_tests::{Harness, open_preview_of};

const ALL: [&str; 19] = [
    "body",
    "heading-1",
    "heading-2",
    "heading-3",
    "heading-4",
    "heading-5",
    "bullet-list",
    "numbered-list",
    "task-list",
    "quote",
    "bold",
    "italic",
    "strikethrough",
    "code",
    "link",
    "code-block",
    "table",
    "divider",
    "mermaid",
];

/// A preview of `Text.` with an empty block open below it.
async fn on_an_empty_line(cx: &mut TestAppContext) -> Harness {
    let mut harness = open_preview_of("Text.\n", cx).await;
    start_an_empty_line(&mut harness);
    harness
}

fn start_an_empty_line(harness: &mut Harness) {
    harness.open_at("Text.");
    harness.press("right right right right right enter");
    assert_eq!(harness.block_text().as_deref(), Some(""));
}

fn shown(harness: &mut Harness) -> Vec<&'static str> {
    harness
        .preview
        .read_with(&harness.cx, |preview, cx| preview.shown_slash_commands(cx))
}

fn menu_is_drawn(harness: &mut Harness) -> bool {
    harness.cx.debug_bounds("markdown-slash-menu").is_some()
}

#[gpui::test]
async fn test_a_slash_on_an_empty_line_lists_what_can_be_inserted(cx: &mut TestAppContext) {
    let mut harness = on_an_empty_line(cx).await;
    assert!(!menu_is_drawn(&mut harness));

    harness.type_text("/");

    let mut expected = ALL.to_vec();
    expected.push("image");
    assert_eq!(shown(&mut harness), expected);
    assert!(menu_is_drawn(&mut harness));
    assert_eq!(harness.text(), "Text.\n\n/\n", "the slash is in the buffer");
}

#[gpui::test]
async fn test_typing_filters_the_slash_menu(cx: &mut TestAppContext) {
    let mut harness = on_an_empty_line(cx).await;

    harness.type_text("/HEA");
    assert_eq!(
        shown(&mut harness),
        [
            "heading-1",
            "heading-2",
            "heading-3",
            "heading-4",
            "heading-5"
        ]
    );
    harness.press("backspace backspace backspace");
    harness.type_text("h4");
    assert_eq!(shown(&mut harness), ["heading-4"]);
    harness.press("backspace backspace");
    harness.type_text("flow");
    assert_eq!(shown(&mut harness), ["mermaid"]);

    harness.type_text("zzz");
    assert_eq!(shown(&mut harness), [""; 0]);
    assert!(!menu_is_drawn(&mut harness));
    harness.press("enter");
    assert_eq!(
        harness.text(),
        "Text.\n\n/flowzzz\n\n\n",
        "with nothing to choose, Enter is the block's own"
    );
}

#[gpui::test]
async fn test_each_slash_entry_inserts_in_place_of_what_was_typed(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    // What is typed, and the document from the second block on once Enter has chosen.
    let cases = [
        ("/paragraph", "\n"),
        ("/h1", "# \n"),
        ("/h2", "## \n"),
        ("/h3", "### \n"),
        ("/h4", "#### \n"),
        ("/h5", "##### \n"),
        ("/bullet", "- \n"),
        ("/numbered", "1. \n"),
        ("/check", "- [ ] \n"),
        ("/quote", "> \n"),
        ("/bold", "**bold**\n"),
        ("/italic", "_italic_\n"),
        ("/strike", "~~strikethrough~~\n"),
        ("/inline", "`code`\n"),
        ("/link", "[text](url)\n"),
        ("/snippet", "```\n\n```\n"),
        (
            "/table",
            "| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |\n",
        ),
        ("/divider", "---\n"),
        (
            "/mermaid",
            "```mermaid\ngraph TD\n  A[Start] --> B[End]\n```\n",
        ),
    ];
    for (typed, inserted) in cases {
        harness.press("escape");
        harness
            .source
            .update_in(&mut harness.cx, |editor, window, cx| {
                editor.set_text("Text.\n", window, cx)
            });
        harness.wait_for_the_page();
        start_an_empty_line(&mut harness);
        harness.type_text(typed);
        harness.press("enter");

        let expected = format!("Text.\n\n{inserted}");
        assert_eq!(harness.text(), expected, "{typed}");
        assert_eq!(shown(&mut harness), [""; 0], "{typed}");

        harness.press(if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        });
        assert_eq!(
            harness.text(),
            format!("Text.\n\n{typed}\n"),
            "one undo takes the whole insertion back: {typed}"
        );
    }
}

#[gpui::test]
async fn test_what_a_slash_entry_inserts_is_ready_to_be_typed_over(cx: &mut TestAppContext) {
    let mut harness = on_an_empty_line(cx).await;
    harness.type_text("/h4");
    harness.press("enter");
    harness.type_text("Deep");
    assert_eq!(harness.text(), "Text.\n\n#### Deep\n");

    harness.press("enter");
    harness.type_text("/table");
    harness.press("enter");
    harness.type_text("Name");
    assert!(
        harness.text().contains("| Name     | Column 2 |"),
        "{:?}",
        harness.text()
    );

    harness.press("escape");
    start_below_the_last_block(&mut harness);
    harness.type_text("/bold");
    harness.press("enter");
    harness.type_text("loud");
    assert!(
        harness.text().ends_with("\n\n**loud**\n"),
        "{:?}",
        harness.text()
    );
}

fn start_below_the_last_block(harness: &mut Harness) {
    let length = harness.text().len();
    harness
        .preview
        .update_in(&mut harness.cx, |preview, window, cx| {
            preview.open_block_at(length, window, cx)
        });
    harness.cx.run_until_parked();
    let editor = harness.block_editor().expect("a block is open");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
    });
    harness.press("enter");
    assert_eq!(harness.block_text().as_deref(), Some(""));
}

#[gpui::test]
async fn test_escape_closes_the_slash_menu_and_leaves_what_was_typed(cx: &mut TestAppContext) {
    let mut harness = on_an_empty_line(cx).await;
    harness.type_text("/ta");

    harness.press("escape");

    assert_eq!(shown(&mut harness), [""; 0]);
    assert!(!menu_is_drawn(&mut harness));
    assert_eq!(
        harness.block_text().as_deref(),
        Some("/ta"),
        "the block stays"
    );
    assert_eq!(harness.text(), "Text.\n\n/ta\n");
    harness.type_text("b");
    assert_eq!(
        shown(&mut harness),
        [""; 0],
        "it does not come back by itself"
    );
    harness.press("enter");
    assert_eq!(harness.text(), "Text.\n\n/tab\n\n\n");
}

#[gpui::test]
async fn test_arrows_and_a_click_choose_in_the_slash_menu(cx: &mut TestAppContext) {
    let mut harness = on_an_empty_line(cx).await;
    harness.type_text("/");

    // Up from the first row would leave the block if the menu did not have the keys.
    harness.press("up");
    assert_eq!(harness.block_text().as_deref(), Some("/"));
    harness.press("down down down");
    assert_eq!(shown(&mut harness).len(), 20);
    harness.press("enter");
    assert_eq!(
        harness.text(),
        "Text.\n\n## \n",
        "round to the last row, then three down"
    );

    harness.press("escape");
    start_below_the_last_block(&mut harness);
    harness.type_text("/h");
    let row = harness
        .cx
        .debug_bounds("markdown-slash-heading-3")
        .expect("the row is drawn");
    harness
        .cx
        .simulate_click(row.center(), Modifiers::default());
    harness.cx.run_until_parked();
    assert!(
        harness.text().ends_with("\n\n### \n"),
        "{:?}",
        harness.text()
    );
}

#[gpui::test]
async fn test_only_a_slash_typed_on_an_empty_line_outside_code_opens_the_menu(
    cx: &mut TestAppContext,
) {
    let document = "Word\n\n```\ncode\n\n```\n\n/kept\n";
    let mut harness = open_preview_of(document, cx).await;

    harness.open_at("Word");
    harness.press("right right right right");
    harness.type_text("/");
    assert_eq!(shown(&mut harness), [""; 0], "after other text");

    harness.press("escape");
    harness.open_at("code");
    harness.press("down");
    harness.type_text("/");
    assert!(harness.text().contains("code\n/\n"), "{:?}", harness.text());
    assert_eq!(shown(&mut harness), [""; 0], "inside a code block");

    harness.press("escape");
    harness.open_at("kept");
    harness.type_text("x");
    harness.press("backspace");
    assert_eq!(
        shown(&mut harness),
        [""; 0],
        "a slash that was already there"
    );

    harness.press("escape");
    start_below_the_last_block(&mut harness);
    harness.type_text("/");
    assert_ne!(shown(&mut harness), [""; 0]);
    harness.press("backspace");
    assert_eq!(shown(&mut harness), [""; 0], "the slash was deleted");
}

#[gpui::test]
async fn test_a_slash_format_that_cannot_apply_leaves_what_was_typed(cx: &mut TestAppContext) {
    // A link's address takes no formatting.
    for typed in ["/bold", "/italic", "/strikethrough"] {
        let mut harness = open_preview_of("Văn [a](\nmore\n) cuối.\n", cx).await;
        harness.open_at("Văn");
        harness.select_in_block("more");
        harness.press("backspace");

        harness.type_text(typed);
        harness.press("enter");

        let expected = format!("Văn [a](\n{typed}\n) cuối.\n");
        assert_eq!(harness.text(), expected, "{typed}");
        assert_eq!(shown(&mut harness), [""; 0], "{typed}");
    }
}

#[gpui::test]
async fn test_a_slash_format_directly_under_text_keeps_the_text(cx: &mut TestAppContext) {
    for (typed, expected) in [
        // A blank line keeps the list from turning the line above into a heading.
        ("/bullet", "Văn.\n\n- \n"),
        ("/bold", "Văn.\n**bold**\n"),
    ] {
        let mut harness = open_preview_of("Văn.\nmore\n", cx).await;
        harness.open_at("Văn.");
        harness.select_in_block("more");
        harness.press("backspace");
        assert_eq!(harness.block_text().as_deref(), Some("Văn.\n"));

        harness.type_text(typed);
        harness.press("enter");

        assert_eq!(harness.text(), expected, "{typed}");
    }
}
