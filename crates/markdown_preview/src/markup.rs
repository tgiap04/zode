//! Where the formatting characters of one block of Markdown source are.

use std::ops::Range;

use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{Event, HeadingLevel, LinkType, Parser, Tag, TagEnd};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mark {
    Bold,
    Italic,
    Strikethrough,
    Code,
    Link,
    Heading,
}

/// One piece of formatting: the characters that make it, and the text they format.
#[derive(Debug, PartialEq)]
pub(crate) struct Construct {
    /// A caret or selection touching this, ends included, shows the markers as source.
    pub(crate) reveal: Range<usize>,
    pub(crate) markers: Vec<Range<usize>>,
    pub(crate) content: Range<usize>,
    pub(crate) mark: Mark,
}

/// How the source of a block is drawn while it is edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BlockFace {
    Prose,
    Heading(HeadingLevel),
    /// The layout of the characters carries meaning: code, tables, HTML and dividers.
    Source,
}

pub(crate) fn block_face(text: &str) -> BlockFace {
    let mut face = None;
    for (event, _) in Parser::new_ext(text, PARSE_OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Table(_) | Tag::HtmlBlock) | Event::Rule => {
                return BlockFace::Source;
            }
            Event::Start(Tag::Heading { level, .. }) => {
                face.get_or_insert(BlockFace::Heading(level));
            }
            Event::Start(_) => {
                face.get_or_insert(BlockFace::Prose);
            }
            _ => {}
        }
    }
    face.unwrap_or(BlockFace::Prose)
}

/// The formatting of one cell of a table, which is prose whatever it starts with.
pub(crate) fn inline_constructs(text: &str) -> Vec<Construct> {
    let mut found = constructs(text);
    found.retain(|construct| construct.mark != Mark::Heading);
    found
}

/// The formatting of `text`, one block read on its own. Images and tables are left out, as they
/// are edited as source.
pub(crate) fn constructs(text: &str) -> Vec<Construct> {
    let mut found = Vec::new();
    // The links being read, each with the stretch its own text covers so far.
    let mut links: Vec<Option<Range<usize>>> = Vec::new();
    let mut verbatim_depth = 0usize;
    for (event, range) in Parser::new_ext(text, PARSE_OPTIONS).into_offset_iter() {
        if matches!(event, Event::End(TagEnd::Link)) {
            if let Some(Some(content)) = links.pop()
                && verbatim_depth == 0
            {
                found.extend(link(text, range.clone(), content));
            }
        }
        if let Some(Some(content)) = links.last_mut() {
            content.start = content.start.min(range.start);
            content.end = content.end.max(range.end);
        } else if let Some(content) = links.last_mut()
            && !matches!(event, Event::Start(Tag::Link { .. }))
        {
            *content = Some(range.clone());
        }
        match event {
            Event::Start(Tag::Image { .. } | Tag::Table(_)) => verbatim_depth += 1,
            Event::End(TagEnd::Image | TagEnd::Table) => {
                verbatim_depth = verbatim_depth.saturating_sub(1)
            }
            Event::Start(Tag::Link { link_type, .. }) => {
                // Only a link written in full has its address after its text.
                if link_type == LinkType::Inline {
                    links.push(None);
                } else {
                    links.push(Some(range.clone()));
                }
            }
            _ if verbatim_depth > 0 => {}
            Event::Start(Tag::Strong) => {
                found.extend(wrapped(text, range, &["**", "__"], Mark::Bold))
            }
            Event::Start(Tag::Emphasis) => {
                found.extend(wrapped(text, range, &["*", "_"], Mark::Italic))
            }
            Event::Start(Tag::Strikethrough) => {
                found.extend(wrapped(text, range, &["~~"], Mark::Strikethrough))
            }
            Event::Start(Tag::Heading { .. }) => heading(text, range, &mut found),
            Event::Code(_) => found.extend(code(text, range)),
            _ => {}
        }
    }
    // Folding a line break away would join two lines on screen.
    for construct in &mut found {
        let breaks_a_line = |marker: &Range<usize>| {
            text.get(marker.clone())
                .is_none_or(|marker| marker.contains('\n'))
        };
        if construct.markers.iter().any(breaks_a_line) {
            construct.markers.clear();
        }
    }
    found
}

/// A construct whose markers are the `length` bytes at each end of `range`.
fn enclosed(range: Range<usize>, length: usize, mark: Mark) -> Option<Construct> {
    let content = range.start + length..range.end.checked_sub(length)?;
    if content.is_empty() {
        return None;
    }
    Some(Construct {
        reveal: range.clone(),
        markers: vec![range.start..content.start, content.end..range.end],
        content,
        mark,
    })
}

fn wrapped(text: &str, range: Range<usize>, markers: &[&str], mark: Mark) -> Option<Construct> {
    let source = text.get(range.clone())?;
    let marker = markers
        .iter()
        .find(|marker| source.starts_with(**marker) && source.ends_with(**marker))?;
    enclosed(range, marker.len(), mark)
}

fn code(text: &str, range: Range<usize>) -> Option<Construct> {
    let source = text.get(range.clone())?;
    let ticks = source.len() - source.trim_start_matches('`').len();
    let inside = source.get(ticks..source.len().checked_sub(ticks)?)?;
    // A space on both sides only keeps a backtick in the code apart from the ones around it.
    let padded = inside.starts_with(' ') && inside.ends_with(' ') && !inside.trim().is_empty();
    enclosed(range, ticks + usize::from(padded), Mark::Code)
}

fn link(text: &str, range: Range<usize>, content: Range<usize>) -> Option<Construct> {
    if !text.get(range.clone())?.starts_with('[') || !text.get(content.end..)?.starts_with("](") {
        return None;
    }
    Some(Construct {
        reveal: range.clone(),
        markers: vec![range.start..content.start, content.end..range.end],
        content,
        mark: Mark::Link,
    })
}

/// The `#` run before a heading, and the one some write after it. A heading underlined instead
/// keeps its underline, which folding would leave as an empty line.
fn heading(text: &str, range: Range<usize>, found: &mut Vec<Construct>) {
    let Some(source) = text.get(range.clone()) else {
        return;
    };
    let line = source.lines().next().unwrap_or_default().trim_end();
    let after_hashes = line.trim_start_matches('#');
    if after_hashes.len() == line.len() {
        found.push(Construct {
            reveal: range.clone(),
            markers: Vec::new(),
            content: range.start..range.start + source.trim_end().len(),
            mark: Mark::Heading,
        });
        return;
    }
    let title = after_hashes.trim_start();
    let start = range.start + (line.len() - title.len());
    let without_closing = title.trim_end_matches('#');
    let end = if without_closing.len() < title.len() && without_closing.ends_with([' ', '\t']) {
        start + without_closing.trim_end().len()
    } else {
        start + title.len()
    };
    if start == end {
        return;
    }
    let line_end = range.start + line.len();
    found.push(Construct {
        reveal: range.start..start,
        markers: vec![range.start..start],
        content: start..end,
        mark: Mark::Heading,
    });
    if end < line_end {
        found.push(Construct {
            reveal: end..line_end,
            markers: vec![end..line_end],
            content: end..end,
            mark: Mark::Heading,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each construct of `text` as its hidden markers and its formatted text.
    fn found(text: &str) -> Vec<(Mark, Vec<&str>, &str)> {
        let slice = |range: &Range<usize>| text.get(range.clone()).unwrap_or("<out of bounds>");
        constructs(text)
            .iter()
            .map(|construct| {
                (
                    construct.mark,
                    construct.markers.iter().map(slice).collect(),
                    slice(&construct.content),
                )
            })
            .collect()
    }

    #[test]
    fn finds_the_markers_of_inline_formatting() {
        use Mark::{Bold, Code, Italic, Link, Strikethrough};
        assert_eq!(
            found("**đậm** __b__ *i* _j_ ~~gone~~"),
            [
                (Bold, vec!["**", "**"], "đậm"),
                (Bold, vec!["__", "__"], "b"),
                (Italic, vec!["*", "*"], "i"),
                (Italic, vec!["_", "_"], "j"),
                (Strikethrough, vec!["~~", "~~"], "gone"),
            ]
        );
        assert_eq!(
            found("***both***"),
            [
                (Italic, vec!["*", "*"], "**both**"),
                (Bold, vec!["**", "**"], "both"),
            ]
        );
        assert_eq!(
            found("`a` `` `b` `` `   `"),
            [
                (Code, vec!["`", "`"], "a"),
                (Code, vec!["`` ", " ``"], "`b`"),
                (Code, vec!["`", "`"], "   "),
            ]
        );
        assert_eq!(
            found("[a **b**](https://example.com/(x) \"title\") 🎉"),
            [
                (Bold, vec!["**", "**"], "b"),
                (
                    Link,
                    vec!["[", "](https://example.com/(x) \"title\")"],
                    "a **b**"
                ),
            ]
        );
    }

    #[test]
    fn finds_the_hashes_of_a_heading() {
        use Mark::{Bold, Heading};
        assert_eq!(found("# Đầu 🎉"), [(Heading, vec!["# "], "Đầu 🎉")]);
        assert_eq!(
            found("### A **b** ###\n"),
            [
                (Heading, vec!["### "], "A **b**"),
                (Heading, vec![" ###"], ""),
                (Bold, vec!["**", "**"], "b"),
            ]
        );
        assert_eq!(found("# C#"), [(Heading, vec!["# "], "C#")]);
        // Nothing would be left to see, or a line would be left empty.
        assert_eq!(found("#"), []);
        assert_eq!(found("Title\n==="), [(Heading, vec![], "Title\n===")]);
        assert_eq!(found("> ## q"), [(Heading, vec!["## "], "q")]);
    }

    #[test]
    fn leaves_what_is_edited_as_source_alone() {
        for text in [
            "plain",
            "```\n**a**\n```",
            "    **a**",
            "| **a** |\n|---|\n| `b` |",
            "![**alt**](a.png)",
            "<https://example.com>",
            "<b>*</b>",
            "[a][reference]",
            "[](url)",
            "~a~ \\*b\\*",
            "**unclosed",
            "",
        ] {
            assert_eq!(found(text), [], "{text:?}");
        }
        // A marker holding a line break would join two lines when folded away.
        assert_eq!(found("[a](\nurl)"), [(Mark::Link, vec![], "a")]);
    }

    #[test]
    fn tells_which_face_a_block_takes() {
        assert_eq!(block_face("plain **a**"), BlockFace::Prose);
        assert_eq!(block_face("- a\n- b"), BlockFace::Prose);
        assert_eq!(block_face(""), BlockFace::Prose);
        assert_eq!(block_face("## a"), BlockFace::Heading(HeadingLevel::H2));
        assert_eq!(block_face("a\n==="), BlockFace::Heading(HeadingLevel::H1));
        for text in [
            "```\na\n```",
            "    a",
            "| a |\n|---|",
            "<div>\n</div>",
            "---",
            "- a\n\n  ```\n  b\n  ```",
        ] {
            assert_eq!(block_face(text), BlockFace::Source, "{text:?}");
        }
    }
}
