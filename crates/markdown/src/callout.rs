//! The GitHub callouts, `> [!NOTE]` and its kin, drawn as titled boxes where they are asked for.

use std::ops::Range;

use gpui::{App, FontWeight, Hsla, TextStyleRefinement};
use pulldown_cmark::{BlockQuoteKind, Event, Parser, Tag};
use ui::prelude::*;

use crate::parser::PARSE_OPTIONS;
use crate::{MarkdownElement, MarkdownElementBuilder};

/// The kind of callout the quote starting with `quote` is, if it is one.
pub(crate) fn callout_kind(quote: &str) -> Option<BlockQuoteKind> {
    // The first line settles it, so a long quote is not read again for each frame.
    let first_line = quote.lines().next()?;
    match Parser::new_ext(first_line, PARSE_OPTIONS).next()? {
        Event::Start(Tag::BlockQuote(kind)) => kind,
        _ => None,
    }
}

fn look(kind: BlockQuoteKind, cx: &App) -> (&'static str, IconName, &'static str, Hsla) {
    let status = cx.theme().status();
    match kind {
        BlockQuoteKind::Note => ("Note", IconName::Info, "markdown-callout-note", status.info),
        BlockQuoteKind::Tip => (
            "Tip",
            IconName::Sparkle,
            "markdown-callout-tip",
            status.success,
        ),
        BlockQuoteKind::Important => (
            "Important",
            IconName::Star,
            "markdown-callout-important",
            cx.theme().colors().terminal_ansi_magenta,
        ),
        BlockQuoteKind::Warning => (
            "Warning",
            IconName::Warning,
            "markdown-callout-warning",
            status.warning,
        ),
        BlockQuoteKind::Caution => (
            "Caution",
            IconName::XCircle,
            "markdown-callout-caution",
            status.error,
        ),
    }
}

impl MarkdownElement {
    /// A titled box in place of a quote's bar. It is popped the way a quote is.
    pub(crate) fn push_callout(
        &self,
        builder: &mut MarkdownElementBuilder,
        kind: BlockQuoteKind,
        range: &Range<usize>,
        markdown_end: usize,
        cx: &App,
    ) {
        let (label, icon, selector, color) = look(kind, cx);
        // Plain body text, where a quote's is set back.
        builder.push_text_style(TextStyleRefinement::default());
        builder.push_div(
            div()
                .debug_selector(move || selector.to_string())
                .mb_2()
                .pl_3()
                .pr_2()
                .py_1()
                .rounded_r_md()
                .border_l_4()
                .border_color(color)
                .bg(color.opacity(0.08)),
            range,
            markdown_end,
        );
        builder.push_div(
            h_flex().gap_1().mb_1().child(
                Icon::new(icon)
                    .size(IconSize::Small)
                    .color(Color::Custom(color)),
            ),
            range,
            markdown_end,
        );
        builder.push_text_style(TextStyleRefinement {
            color: Some(color),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        });
        // The label stands for the marker line, so a click on it lands on that line.
        builder.push_text(label, range.start..range.start);
        builder.pop_text_style();
        builder.pop_div();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Markdown, MarkdownElement, MarkdownStyle};
    use gpui::{Context, Entity, IntoElement, Render, TestAppContext, Window, size};

    #[test]
    fn reads_the_kind_off_the_first_line() {
        for (source, kind) in [
            ("> [!NOTE]\n> a", BlockQuoteKind::Note),
            ("> [!TIP]\n> a", BlockQuoteKind::Tip),
            ("> [!IMPORTANT]\n> a", BlockQuoteKind::Important),
            ("> [!WARNING]\n> a", BlockQuoteKind::Warning),
            ("> [!CAUTION]\n> a", BlockQuoteKind::Caution),
            ("> [!note]", BlockQuoteKind::Note),
            ("> [!NOTE]\r\n> a", BlockQuoteKind::Note),
        ] {
            assert_eq!(callout_kind(source), Some(kind), "{source:?}");
        }
        for source in ["> a", "> [!NOPE]\n> a", "> [!NOTE] a", "> a\n> [!NOTE]", ""] {
            assert_eq!(callout_kind(source), None, "{source:?}");
        }
    }

    struct Page {
        markdown: Entity<Markdown>,
        callouts: bool,
    }

    impl Page {
        fn element(&self) -> MarkdownElement {
            let element = MarkdownElement::new(self.markdown.clone(), MarkdownStyle::default());
            if self.callouts {
                element.show_callouts()
            } else {
                element
            }
        }
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.element()
        }
    }

    const SELECTORS: [&str; 5] = [
        "markdown-callout-note",
        "markdown-callout-tip",
        "markdown-callout-important",
        "markdown-callout-warning",
        "markdown-callout-caution",
    ];

    const QUOTES: &str = "> [!NOTE]\n> one\n\n> [!TIP]\n> two\n\n> [!IMPORTANT]\n> three\n\n\
                          > [!WARNING]\n> four\n\n> [!CAUTION]\n> five\n\n> six\n";

    fn page(callouts: bool, cx: &mut TestAppContext) -> (Vec<bool>, String) {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                settings::init(cx);
                theme_settings::init(theme::LoadThemes::JustBase, cx);
            }
        });
        let markdown = cx.new(|cx| Markdown::new(QUOTES.into(), None, None, cx));
        cx.run_until_parked();
        let (page, window_cx) = cx.add_window_view(|_, _| Page {
            markdown: markdown.clone(),
            callouts,
        });
        window_cx.run_until_parked();
        let boxes = SELECTORS
            .iter()
            .map(|selector| window_cx.debug_bounds(selector).is_some())
            .collect();
        let (drawn, _) = window_cx.draw(Default::default(), size(px(600.0), px(600.0)), |_, cx| {
            page.read(cx).element()
        });
        let text = drawn
            .text
            .lines
            .iter()
            .map(|line| line.layout.wrapped_text())
            .collect::<Vec<_>>()
            .join("\n");
        (boxes, text)
    }

    #[gpui::test]
    fn draws_a_titled_box_for_each_kind_only_where_asked(cx: &mut TestAppContext) {
        let (boxes, text) = page(true, cx);
        assert_eq!(boxes, vec![true; 5]);
        assert_eq!(
            text,
            "Note\none\nTip\ntwo\nImportant\nthree\nWarning\nfour\nCaution\nfive\nsix"
        );

        let (boxes, text) = page(false, cx);
        assert_eq!(boxes, vec![false; 5]);
        assert_eq!(text, "one\ntwo\nthree\nfour\nfive\nsix");
    }
}
