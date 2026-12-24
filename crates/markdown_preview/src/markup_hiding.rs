//! Hides the formatting characters of the open block, except around the caret, and draws what is
//! left the way the rendered page does.

use std::any::TypeId;
use std::ops::Range;
use std::sync::Arc;

use editor::{
    Editor, FoldPlaceholder, HighlightKey, MultiBufferOffset, ToOffset as _, display_map::Crease,
};
use gpui::{
    Context, FontStyle, FontWeight, HighlightStyle, IntoElement as _, Refineable as _,
    StrikethroughStyle, TextStyleRefinement, Window, px, rems,
};
use markdown::MarkdownStyle;
use pulldown_cmark::HeadingLevel;

use crate::markup::{BlockFace, Construct, Mark, block_face, constructs, inline_constructs};

/// Tags the folds made here, so that no other fold is taken away with them.
struct HiddenMarkup;

const MARKS: [Mark; 6] = [
    Mark::Bold,
    Mark::Italic,
    Mark::Strikethrough,
    Mark::Code,
    Mark::Link,
    Mark::Heading,
];

/// Brings what is hidden, and how the text is drawn, up to date with the text and the cursors.
pub(crate) fn refresh_hidden_markup(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let text = editor.text(cx);
    let constructs = constructs(&text);
    let preview = MarkdownStyle::document(window, cx);
    hide_markers(editor, &constructs, window, cx);
    style_marks(editor, &constructs, &preview, cx);
    editor.set_text_style_refinement(face_style(block_face(&text), &preview));
    cx.notify();
}

/// The same for one cell of a table.
pub(crate) fn refresh_cell_markup(
    editor: &mut Editor,
    header: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let constructs = inline_constructs(&editor.text(cx));
    let preview = MarkdownStyle::document(window, cx);
    hide_markers(editor, &constructs, window, cx);
    style_marks(editor, &constructs, &preview, cx);
    let mut style = face_style(BlockFace::Prose, &preview);
    style.font_weight = header.then_some(FontWeight::SEMIBOLD);
    editor.set_text_style_refinement(style);
    cx.notify();
}

fn hide_markers(
    editor: &mut Editor,
    constructs: &[Construct],
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    // Unfolding under a held button would slide the text, and the next twitch of the pointer would
    // select what slid under it. The release reports the selection again.
    if editor.has_pending_selection() {
        return;
    }
    let display_snapshot = editor.display_snapshot(cx);
    let selections = editor
        .selections
        .all::<MultiBufferOffset>(&display_snapshot);
    let touched = |reveal: &Range<usize>| {
        selections
            .iter()
            .any(|selection| selection.start.0 <= reveal.end && selection.end.0 >= reveal.start)
    };
    let mut hidden = constructs
        .iter()
        .filter(|construct| !touched(&construct.reveal))
        .flat_map(|construct| construct.markers.iter().cloned())
        .filter(|marker| !marker.is_empty())
        .collect::<Vec<_>>();
    hidden.sort_unstable_by_key(|marker| marker.start);

    let buffer = display_snapshot.buffer_snapshot();
    let whole = MultiBufferOffset(0)..buffer.len();
    let tag = TypeId::of::<HiddenMarkup>();
    let folded = display_snapshot
        .folds_in_range(whole.clone())
        .filter(|fold| fold.placeholder.type_tag == Some(tag))
        .map(|fold| fold.range.start.to_offset(buffer).0..fold.range.end.to_offset(buffer).0)
        .filter(|range| !range.is_empty())
        .collect::<Vec<_>>();
    // Folding again what is already folded would have the editor lay the text out afresh.
    if folded == hidden {
        return;
    }
    editor.remove_folds_with_type(&[whole], tag, false, cx);
    let placeholder = FoldPlaceholder {
        render: Arc::new(|_, _, _| gpui::Empty.into_any_element()),
        // With nothing to draw and no width imposed, the fold takes no room at all.
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(tag),
        // Without a character of its own the fold could not be told from the text after it. The
        // editor draws most invisible characters as a marked space, this one among the few not.
        collapsed_text: Some("\u{34F}".into()),
    };
    let creases = hidden
        .into_iter()
        .map(|marker| {
            Crease::simple(
                MultiBufferOffset(marker.start)..MultiBufferOffset(marker.end),
                placeholder.clone(),
            )
        })
        .collect();
    editor.fold_creases(creases, false, window, cx);
}

fn style_marks(
    editor: &mut Editor,
    constructs: &[Construct],
    preview: &MarkdownStyle,
    cx: &mut Context<Editor>,
) {
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    for (index, mark) in MARKS.into_iter().enumerate() {
        let ranges = constructs
            .iter()
            .filter(|construct| construct.mark == mark && !construct.content.is_empty())
            .map(|construct| {
                snapshot.anchor_after(MultiBufferOffset(construct.content.start))
                    ..snapshot.anchor_before(MultiBufferOffset(construct.content.end))
            })
            .collect::<Vec<_>>();
        // The block editor is private to the preview, so a numbered key kept for styled runs is
        // free to use.
        let key = HighlightKey::ConsoleAnsiHighlight(index);
        if ranges.is_empty() {
            editor.clear_highlights(key, cx);
        } else {
            editor.highlight_text(key, ranges, mark_style(mark, preview), cx);
        }
    }
}

pub(crate) fn mark_style(mark: Mark, preview: &MarkdownStyle) -> HighlightStyle {
    let mut style = HighlightStyle::default();
    match mark {
        Mark::Bold => style.font_weight = Some(FontWeight::BOLD),
        Mark::Italic => style.font_style = Some(FontStyle::Italic),
        Mark::Strikethrough => {
            style.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.),
                color: None,
            })
        }
        Mark::Code => style.background_color = preview.inline_code.background_color,
        Mark::Link => {
            style.color = preview.link.color;
            style.underline = preview.link.underline;
        }
        Mark::Heading => style.font_weight = Some(FontWeight::SEMIBOLD),
    }
    style
}

/// The preview's own text style for prose and headings; the editor's for what stays source.
fn face_style(face: BlockFace, preview: &MarkdownStyle) -> TextStyleRefinement {
    if face == BlockFace::Source {
        return TextStyleRefinement::default();
    }
    let body = &preview.base_text_style;
    let mut style = TextStyleRefinement {
        font_family: Some(body.font_family.clone()),
        font_fallbacks: body.font_fallbacks.clone(),
        font_features: Some(body.font_features.clone()),
        font_size: Some(body.font_size),
        line_height: Some(body.line_height),
        color: Some(body.color),
        ..Default::default()
    };
    if let BlockFace::Heading(level) = face {
        style.refine(&heading_style(level, preview));
    }
    style
}

fn heading_style(level: HeadingLevel, preview: &MarkdownStyle) -> TextStyleRefinement {
    let styles = preview.heading_level_styles.as_ref();
    // The sizes the renderer gives a level its style says nothing about.
    let (style, size) = match level {
        HeadingLevel::H1 => (styles.and_then(|styles| styles.h1.clone()), 1.875),
        HeadingLevel::H2 => (styles.and_then(|styles| styles.h2.clone()), 1.5),
        HeadingLevel::H3 => (styles.and_then(|styles| styles.h3.clone()), 1.25),
        HeadingLevel::H4 => (styles.and_then(|styles| styles.h4.clone()), 1.125),
        HeadingLevel::H5 => (styles.and_then(|styles| styles.h5.clone()), 1.),
        HeadingLevel::H6 => (styles.and_then(|styles| styles.h6.clone()), 0.875),
    };
    style.unwrap_or_else(|| TextStyleRefinement {
        font_size: Some(rems(size).into()),
        ..Default::default()
    })
}
