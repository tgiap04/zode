//! The metadata a document opens with, between `---` or `+++` lines, which is shown apart from the
//! text instead of being read as Markdown.

use std::borrow::Cow;
use std::ops::Range;

use gpui::{App, TextStyleRefinement, rems};
use ui::prelude::*;

use crate::{MarkdownElement, MarkdownElementBuilder};

#[derive(Debug, PartialEq, Eq)]
pub struct FrontMatter {
    /// Both delimiter lines and what is between them, without the line break after the last one.
    pub range: Range<usize>,
    /// The lines between the delimiters, without the last line break.
    pub content: Range<usize>,
}

/// Whether the lines under an opening `---` read as YAML: nothing, or a key or a list item, with
/// any comments before those. Anything else is what follows a divider, a slide's `# Title`
/// included.
fn opens_yaml<'a>(lines: impl Iterator<Item = &'a str>) -> bool {
    let (mut after_a_comment, mut after_a_blank_line) = (false, false);
    for line in lines {
        let line = line.trim_end();
        if line.trim_start().starts_with('#') {
            after_a_comment = true;
            continue;
        }
        // Blank lines may part a comment from the key it is about.
        if line.is_empty() && after_a_comment {
            after_a_blank_line = true;
            continue;
        }
        // `# Title` with a divider under it is a heading between two dividers.
        if line == "---" || line == "..." {
            return !after_a_comment;
        }
        // A list under a heading and an empty line is a slide's, not YAML's.
        let list_item = line == "-" || line.starts_with("- ");
        return is_key(line) || (list_item && !after_a_blank_line);
    }
    false
}

fn is_key(line: &str) -> bool {
    // What Markdown opens with and a plain YAML key cannot.
    if line.starts_with([' ', '\t', ':', '*', '`', '<', '>', '[', '!', '|']) {
        return false;
    }
    line.find(": ")
        .or_else(|| line.strip_suffix(':').map(str::len))
        .is_some_and(|colon| colon > 0)
}

/// The front matter `source` opens with. A `---` is the start of some only over lines that read as
/// YAML, so that a document opening with a divider stays one to edit.
pub fn find_front_matter(source: &str) -> Option<FrontMatter> {
    let mut lines = source.split_inclusive('\n');
    let opening = lines.next()?;
    let delimiter = opening.trim_end();
    if !matches!(delimiter, "---" | "+++") {
        return None;
    }
    let content_start = opening.len();
    if delimiter == "---" && !opens_yaml(source.get(content_start..)?.lines()) {
        return None;
    }
    let mut line_start = content_start;
    for (index, line) in lines.enumerate() {
        let text = line.trim_end();
        if text == delimiter || (delimiter == "---" && text == "...") {
            let content = source.get(content_start..line_start)?;
            return Some(FrontMatter {
                range: 0..line_start + text.len(),
                content: content_start
                    ..content_start + content.trim_end_matches(['\r', '\n']).len(),
            });
        }
        if index == 0 && text.is_empty() {
            return None;
        }
        line_start += line.len();
    }
    None
}

/// `source` with its front matter blanked out byte for byte, so that what reads it as Markdown
/// sees empty lines there and every offset after it still holds.
pub fn mask_front_matter(source: &str) -> Cow<'_, str> {
    let Some((metadata, rest)) = find_front_matter(source)
        .and_then(|front_matter| source.split_at_checked(front_matter.range.end))
    else {
        return Cow::Borrowed(source);
    };
    let mut masked = String::with_capacity(source.len());
    masked.extend(metadata.bytes().map(|byte| match byte {
        b'\r' => '\r',
        b'\n' => '\n',
        _ => ' ',
    }));
    masked.push_str(rest);
    Cow::Owned(masked)
}

impl MarkdownElement {
    /// A quiet box for the metadata. The text events after this one fill it.
    pub(crate) fn push_front_matter(
        &self,
        builder: &mut MarkdownElementBuilder,
        range: &Range<usize>,
        markdown_end: usize,
        cx: &App,
    ) {
        let colors = cx.theme().colors();
        // Set in from the gutter like the blocks below, where they are marked.
        let set_in = self.show_root_block_markers;
        builder.push_div(div().when(set_in, |this| this.pl_4()), range, markdown_end);
        builder.push_div(
            div()
                .debug_selector(|| "markdown-front-matter".to_string())
                .mb_4()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(colors.element_background)
                .child(
                    Label::new("Front Matter")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            range,
            markdown_end,
        );
        builder.push_text_style(TextStyleRefinement {
            color: Some(colors.text_muted),
            font_size: Some(rems(0.8125).into()),
            ..Default::default()
        });
    }

    pub(crate) fn pop_front_matter(&self, builder: &mut MarkdownElementBuilder) {
        builder.pop_text_style();
        builder.pop_div();
        builder.pop_div();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{
        MarkdownEvent, MarkdownTag, MarkdownTagEnd, parse_markdown_with_options,
        parse_with_front_matter,
    };
    use crate::{Markdown, MarkdownElement, MarkdownStyle};
    use gpui::TestAppContext;

    fn found(source: &str) -> Option<(&str, &str)> {
        let front_matter = find_front_matter(source)?;
        Some((
            source.get(front_matter.range)?,
            source.get(front_matter.content)?,
        ))
    }

    #[test]
    fn finds_metadata_only_where_a_document_opens_with_it() {
        assert_eq!(
            found("---\ntitle: A\ntags: [x]\n---\n\ntext\n"),
            Some(("---\ntitle: A\ntags: [x]\n---", "title: A\ntags: [x]"))
        );
        assert_eq!(
            found("+++\r\na = 1\r\n+++\r\ntext"),
            Some(("+++\r\na = 1\r\n+++", "a = 1"))
        );
        assert_eq!(found("---\na: 1\n...\n"), Some(("---\na: 1\n...", "a: 1")));
        assert_eq!(found("---\n---\n"), Some(("---\n---", "")));
        assert_eq!(
            found("---  \nđ: 🎉\n---"),
            Some(("---  \nđ: 🎉\n---", "đ: 🎉"))
        );
        // A divider, not front matter.
        assert_eq!(found("---\n\ntext\n\n---\n"), None);
        assert_eq!(found("text\n\n---\na: 1\n---\n"), None);
        assert_eq!(found("\n---\na: 1\n---\n"), None);
        assert_eq!(found(" ---\na: 1\n---\n"), None);
        assert_eq!(found("----\na: 1\n----\n"), None);
        assert_eq!(found("---\nnever closed\n"), None);
        assert_eq!(found("+++\na = 1\n---\n"), None);
        assert_eq!(found("---"), None);
        assert_eq!(found(""), None);
    }

    #[test]
    fn a_dash_divider_opens_metadata_only_over_what_reads_as_yaml() {
        for source in [
            "---\ntitle: A\n---\n",
            "---\ntags:\n  - a\n---\n",
            "---\n- a\n- b\n---\n",
            "---\n# a comment\n# another\ntitle: A\n---\n",
            "---\n\"a: b\": 1\n---\n",
            "---\ntiêu đề: A\n...\n",
            "---\n---\n",
            "---\n# Settings\n\ntitle: A\n---\n",
            "---\n# one\n\n# two\n\n\ntitle: A\n---\n",
        ] {
            assert!(find_front_matter(source).is_some(), "{source:?}");
        }
        // Slides and other documents that open with a divider.
        for source in [
            "---\n# Title\n\ntext\n\n---\n",
            "---\n# Title\n---\n",
            "---\n# Title\n\n---\n",
            "---\n# Title\n\n- point\n---\n",
            "---\n# Title\n\n\nOnly words.\n---\n",
            "---\n\ntitle: A\n---\n",
            "---\nOnly words.\n---\n",
            "---\n**Bold**: word\n---\n",
            "---\n<div>: x\n---\n",
            "---\nhttp://example.com\n---\n",
            "---\n![a](b.png)\n---\n",
        ] {
            assert_eq!(find_front_matter(source), None, "{source:?}");
        }
    }

    #[test]
    fn masking_keeps_every_offset() {
        let source = "---\nđ: 🎉\n---\n\nđoạn\n";
        let masked = mask_front_matter(source);
        assert_eq!(masked.len(), source.len());
        assert_eq!(masked.find("đoạn"), source.find("đoạn"));
        assert_eq!(masked.matches('\n').count(), source.matches('\n').count());
        assert_eq!(masked.trim(), "đoạn");
    }

    #[test]
    fn parses_metadata_apart_from_the_text_after_it() {
        let source = "---\ntitle: A\n---\n\n# Head\n";
        let parsed = parse_with_front_matter(source, false, true);
        let opening = parsed.events.iter().take(3).collect::<Vec<_>>();
        assert!(
            matches!(
                opening.as_slice(),
                [
                    (_, MarkdownEvent::Start(MarkdownTag::MetadataBlock(_))),
                    (text, MarkdownEvent::Text),
                    (_, MarkdownEvent::End(MarkdownTagEnd::MetadataBlock(_))),
                ] if source.get(text.clone()) == Some("title: A")
            ),
            "{opening:?}"
        );
        // Not a block of the page, and not read as a rule and a heading.
        assert_eq!(
            parsed.root_block_starts,
            vec![source.find('#').unwrap_or(0)]
        );
        assert!(
            !parsed
                .events
                .iter()
                .any(|(_, event)| *event == MarkdownEvent::Rule)
        );
        assert_eq!(parsed.heading_slugs.len(), 1);

        // Without any, it is the usual parse.
        assert_eq!(
            parse_with_front_matter("a\n\n---\n", false, false),
            parse_markdown_with_options("a\n\n---\n", false, false)
        );
    }

    fn rendered(source: &str, front_matter: bool, cx: &mut TestAppContext) -> String {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                settings::init(cx);
                theme_settings::init(theme::LoadThemes::JustBase, cx);
            }
        });
        let cx = cx.add_empty_window();
        let markdown = cx.new(|cx| {
            let markdown = Markdown::new(source.to_string().into(), None, None, cx);
            if front_matter {
                markdown.with_front_matter(cx)
            } else {
                markdown
            }
        });
        cx.run_until_parked();
        MarkdownElement::rendered_text(markdown, cx, |_, _| MarkdownStyle::default())
    }

    #[gpui::test]
    fn draws_metadata_as_text_only_where_it_is_asked_for(cx: &mut TestAppContext) {
        let source = "---\ntitle: **A**\n---\n\nbody\n";
        assert_eq!(rendered(source, true, cx), "title: **A**\nbody");
        // Every other caller reads it as it always has: a rule, then a heading.
        assert_eq!(rendered(source, false, cx), "title: A\nbody");
        assert_ne!(
            parse_markdown_with_options(source, false, false),
            parse_with_front_matter(source, false, false)
        );
    }
}
