use std::{any::TypeId, collections::HashMap, sync::Arc};

use editor::{
    Editor, FoldPlaceholder, HighlightKey, MultiBufferOffset, ToOffset as _, display_map::Crease,
};
use gpui::{
    Entity, EntityInputHandler as _, FontStyle, FontWeight, HighlightStyle, IntoElement as _,
    Modifiers, MouseButton, TestAppContext, TextStyle, UpdateGlobal as _, point, px,
};
use markdown::MarkdownStyle;

use crate::block_editing_tests::{Harness, open_preview_of};

fn head(harness: &mut Harness, editor: &Entity<Editor>) -> usize {
    editor.update_in(&mut harness.cx, |editor, _, cx| {
        editor
            .selections
            .newest::<MultiBufferOffset>(&editor.display_snapshot(cx))
            .head()
            .0
    })
}

/// Where each offset of the first row starts, in the layout that was painted: what a click there
/// would hit. Fold elements count for their painted width in it, not for their placeholder text.
fn painted_starts(harness: &mut Harness, editor: &Entity<Editor>) -> HashMap<usize, f32> {
    let bounds = editor
        .read_with(&harness.cx, |editor, _| editor.last_bounds().copied())
        .expect("the block editor was painted");
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        let mut starts = HashMap::new();
        for half_pixel in 0..600 {
            let x = half_pixel as f32 / 2.;
            let position = point(bounds.left() + px(x), bounds.top() + px(4.));
            if let Some(offset) = editor.character_index_for_point(position, window, cx) {
                starts.entry(offset).or_insert(x);
            }
        }
        starts
    })
}

#[track_caller]
fn assert_close(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() <= 1.,
        "{what}: {actual} against {expected}"
    );
}

// What the public fold API of the editor does with a placeholder that takes no room, which is what
// hiding markup stands on.
#[gpui::test]
async fn test_prototype_a_zero_width_fold(cx: &mut TestAppContext) {
    struct Prototype;

    let mut harness = open_preview_of("a ++bold++ b\n", cx).await;
    harness.open_at("a ");
    let editor = harness.block_editor().expect("a block is open");
    let placeholder = FoldPlaceholder {
        render: Arc::new(|_, _, _| gpui::Empty.into_any_element()),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(TypeId::of::<Prototype>()),
        collapsed_text: Some("\u{34F}".into()),
    };
    let unfolded = painted_starts(&mut harness, &editor);
    editor.update_in(&mut harness.cx, |editor, window, cx| {
        editor.fold_creases(
            vec![
                Crease::simple(
                    MultiBufferOffset(2)..MultiBufferOffset(4),
                    placeholder.clone(),
                ),
                Crease::simple(MultiBufferOffset(8)..MultiBufferOffset(10), placeholder),
            ],
            false,
            window,
            cx,
        );
    });
    harness.cx.run_until_parked();

    let display = editor.update(&mut harness.cx, |editor, cx| editor.display_text(cx));
    assert_eq!(display, "a \u{34F}bold\u{34F} b");
    let folded = painted_starts(&mut harness, &editor);
    let character = unfolded[&3] - unfolded[&2];
    assert!(character > 1.);
    assert_close(folded[&4], unfolded[&2], "the opening run takes no room");
    assert_close(
        folded[&10],
        unfolded[&8] - 2. * character,
        "nor does the closing one",
    );

    // One press crosses a hidden run, in either direction.
    let mut heads = Vec::new();
    for key in ["home", "right", "right", "right", "left", "left"] {
        harness.press(key);
        heads.push(head(&mut harness, &editor));
    }
    assert_eq!(heads, [0, 1, 2, 4, 2, 1]);

    // Typing on either side of a hidden run edits the buffer on that side of it.
    harness.press("right right");
    harness.type_text("X");
    assert_eq!(harness.text(), "a ++Xbold++ b\n");
    harness.press("secondary-z");
    assert_eq!(harness.text(), "a ++bold++ b\n");
    harness.press("left");
    harness.type_text("Y");
    assert_eq!(harness.text(), "a Y++bold++ b\n");
    harness.press("secondary-z");
    assert_eq!(harness.text(), "a ++bold++ b\n");
    let display = editor.update(&mut harness.cx, |editor, cx| editor.display_text(cx));
    assert_eq!(
        display, "a \u{34F}bold\u{34F} b",
        "the folds outlive an undo"
    );

    // The editor stores folds only for a singleton buffer of an editor in a workspace; the block
    // editor is neither, so hidden markup never turns up as folded code in the file.
    editor.read_with(&harness.cx, |editor, cx| {
        assert!(!editor.buffer().read(cx).is_singleton());
        assert!(editor.workspace().is_none());
    });
}

/// The block editor as it reads on screen: a hidden run is one character of no width.
fn shown(harness: &mut Harness) -> String {
    let editor = harness.block_editor().expect("a block is open");
    editor.update(&mut harness.cx, |editor, cx| {
        editor.display_text(cx).replace('\u{34F}', "¦")
    })
}

/// Every highlighted stretch of the block with its style, in the order it appears.
fn highlighted(harness: &mut Harness) -> Vec<(String, HighlightStyle)> {
    let editor = harness.block_editor().expect("a block is open");
    editor.update(&mut harness.cx, |editor, cx| {
        let text = editor.text(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let mut found = (0..16)
            .filter_map(|index| {
                editor.text_highlights(HighlightKey::ConsoleAnsiHighlight(index), cx)
            })
            .flat_map(|(style, ranges)| ranges.iter().map(move |range| (style, range.clone())))
            .map(|(style, range)| {
                (
                    range.start.to_offset(&snapshot).0..range.end.to_offset(&snapshot).0,
                    style,
                )
            })
            .collect::<Vec<_>>();
        found.sort_by_key(|(range, _)| range.start);
        found
            .into_iter()
            .map(|(range, style)| (text[range].to_string(), style))
            .collect()
    })
}

fn text_style(harness: &mut Harness) -> TextStyle {
    let editor = harness.block_editor().expect("a block is open");
    editor.update(&mut harness.cx, |editor, cx| editor.style(cx).text.clone())
}

fn preview_style(harness: &mut Harness) -> MarkdownStyle {
    harness
        .cx
        .update(|window, cx| MarkdownStyle::document(window, cx))
}

const STYLED: &str =
    "# Title\n\nPlain **bold** _it_ ~~gone~~ `code` [link](https://example.com) end.\n";

#[gpui::test]
async fn test_a_block_opens_with_its_markers_hidden_and_its_text_styled(cx: &mut TestAppContext) {
    let mut harness = open_preview_of(STYLED, cx).await;
    // Unlike the buffer font's, which the editor would use by itself.
    harness.cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.theme.ui_font_weight = Some(settings::FontWeightContent(600.));
            });
        });
    });
    harness.open_at("Plain");

    assert_eq!(
        shown(&mut harness),
        "Plain ¦bold¦ ¦it¦ ¦gone¦ ¦code¦ ¦link¦ end."
    );
    let highlighted = highlighted(&mut harness);
    let words = highlighted
        .iter()
        .map(|(word, _)| word.as_str())
        .collect::<Vec<_>>();
    assert_eq!(words, ["bold", "it", "gone", "code", "link"]);
    let preview = preview_style(&mut harness);
    assert_eq!(highlighted[0].1.font_weight, Some(FontWeight::BOLD));
    assert_eq!(highlighted[1].1.font_style, Some(FontStyle::Italic));
    assert!(highlighted[2].1.strikethrough.is_some());
    assert_eq!(
        highlighted[3].1.background_color,
        preview.inline_code.background_color
    );
    assert_eq!(highlighted[4].1.color, preview.link.color);
    assert!(highlighted[4].1.underline.is_some());

    let style = text_style(&mut harness);
    assert_eq!(style.font_family, preview.base_text_style.font_family);
    assert_eq!(style.font_size, preview.base_text_style.font_size);
    assert_eq!(style.font_weight, preview.base_text_style.font_weight);
    assert_eq!(style.line_height, preview.base_text_style.line_height);
    assert_eq!(harness.text(), STYLED);
}

#[gpui::test]
async fn test_the_caret_unfolds_exactly_the_construct_it_touches(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("a **bold** and _it_ end\n", cx).await;
    harness.open_at("a ");
    assert_eq!(shown(&mut harness), "a ¦bold¦ and ¦it¦ end");

    harness.press("right");
    assert_eq!(shown(&mut harness), "a ¦bold¦ and ¦it¦ end");
    harness.press("right");
    assert_eq!(shown(&mut harness), "a **bold** and ¦it¦ end");
    // Right up to the far side of the closing marker the run is still being touched.
    harness.press("right right right right right right right right");
    assert_eq!(shown(&mut harness), "a **bold** and ¦it¦ end");
    harness.press("right");
    assert_eq!(shown(&mut harness), "a ¦bold¦ and ¦it¦ end");

    harness.press("end left left left left");
    assert_eq!(shown(&mut harness), "a ¦bold¦ and _it_ end");

    // A selection reaching into a run shows what it would take with it.
    harness.press("home shift-right shift-right shift-right");
    assert_eq!(shown(&mut harness), "a **bold** and ¦it¦ end");
}

#[gpui::test]
async fn test_typing_and_undo_keep_the_text_and_the_folds_together(cx: &mut TestAppContext) {
    let document = "a **bold** end\n";
    let mut harness = open_preview_of(document, cx).await;
    harness.open_at("old");
    assert_eq!(shown(&mut harness), "a **bold** end");

    harness.type_text("X");
    assert_eq!(harness.text(), "a **bXold** end\n");
    harness.press("end");
    assert_eq!(shown(&mut harness), "a ¦bXold¦ end");
    harness.press("secondary-z");
    assert_eq!(harness.text(), document);
    assert_eq!(shown(&mut harness), "a ¦bold¦ end");

    // Markup typed just now folds once the caret has left it.
    harness.press("end");
    harness.type_text(" **n** then");
    assert_eq!(shown(&mut harness), "a ¦bold¦ end ¦n¦ then");
}

#[gpui::test]
async fn test_a_heading_block_is_drawn_at_the_size_of_its_heading(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("## Title\n\ntext\n", cx).await;
    harness.open_at("itle");

    assert_eq!(shown(&mut harness), "¦Title");
    let preview = preview_style(&mut harness);
    let heading = preview
        .heading_level_styles
        .as_ref()
        .and_then(|styles| styles.h2.clone())
        .expect("the preview styles second-level headings");
    let style = text_style(&mut harness);
    assert_eq!(Some(style.font_size), heading.font_size);
    assert_eq!(Some(style.font_weight), heading.font_weight);
    assert_eq!(style.font_family, preview.base_text_style.font_family);

    harness.press("home");
    assert_eq!(shown(&mut harness), "## Title");
    harness.press("end");
    assert_eq!(shown(&mut harness), "¦Title");

    // It stops being a heading under the toolbar, and looks it.
    let body = harness
        .cx
        .debug_bounds("markdown-preview-toolbar-body")
        .expect("the button is on screen");
    harness.mouse_click(body.center(), 1);
    assert_eq!(shown(&mut harness), "Title");
    let style = text_style(&mut harness);
    assert_eq!(style.font_size, preview.base_text_style.font_size);
}

#[gpui::test]
async fn test_code_keeps_its_source_and_its_font(cx: &mut TestAppContext) {
    let block = "```\n**not**\n```";
    let mut harness = open_preview_of("```\n**not**\n```\n", cx).await;
    harness.open_at("");
    assert_eq!(shown(&mut harness), block);
    let source = harness.source.clone();
    let source = source.update(&mut harness.cx, |editor, cx| editor.style(cx).text.clone());
    let style = text_style(&mut harness);
    assert_eq!(style.font_size, source.font_size);
    assert_eq!(style.line_height, source.line_height);

    let mut harness = open_preview_of("![**alt**](a.png) text\n", cx).await;
    harness.open_at("text");
    assert_eq!(shown(&mut harness), "![**alt**](a.png) text");
    let preview = preview_style(&mut harness);
    assert_eq!(
        text_style(&mut harness).font_size,
        preview.base_text_style.font_size
    );
}

#[gpui::test]
async fn test_a_cell_hides_its_markers_and_is_drawn_like_the_page(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("| **a** z |\n|---|\n| # b |\n", cx).await;
    harness.open_at("z");
    assert_eq!(shown(&mut harness), "¦a¦ z");
    assert_eq!(
        highlighted(&mut harness)
            .iter()
            .map(|(text, style)| (text.as_str(), style.font_weight))
            .collect::<Vec<_>>(),
        [("a", Some(FontWeight::BOLD))]
    );
    let preview = preview_style(&mut harness);
    let style = text_style(&mut harness);
    assert_eq!(style.font_size, preview.base_text_style.font_size);
    assert_eq!(style.font_weight, FontWeight::SEMIBOLD, "a header cell");

    // A cell is one line of prose: nothing in it is a heading.
    harness.press("down");
    assert_eq!(shown(&mut harness), "# b");
    assert_eq!(
        text_style(&mut harness).font_size,
        preview.base_text_style.font_size
    );
}

// Unfolding under a held button would slide the text, and the next twitch of the pointer would
// select what slid under it.
#[gpui::test]
async fn test_a_press_in_the_block_unfolds_only_when_it_is_released(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("a **bold** end\n", cx).await;
    harness.open_at("a ");
    let editor = harness.block_editor().expect("a block is open");
    let starts = painted_starts(&mut harness, &editor);
    let bounds = editor
        .read_with(&harness.cx, |editor, _| editor.last_bounds().copied())
        .expect("the block editor was painted");
    let inside_bold = point(bounds.left() + px(starts[&5] + 1.), bounds.top() + px(4.));

    harness
        .cx
        .simulate_mouse_down(inside_bold, MouseButton::Left, Modifiers::default());
    harness.cx.run_until_parked();
    assert_eq!(shown(&mut harness), "a ¦bold¦ end");

    harness
        .cx
        .simulate_mouse_up(inside_bold, MouseButton::Left, Modifiers::default());
    harness.cx.run_until_parked();
    assert_eq!(shown(&mut harness), "a **bold** end");
    assert_eq!(head(&mut harness, &editor), 5);
}
