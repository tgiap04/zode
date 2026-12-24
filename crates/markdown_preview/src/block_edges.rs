//! What the Markdown around and inside a block allows at its edges: which block is next door,
//! and whether text may be joined onto it or a new block started after it.

use std::ops::Range;

use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};

use crate::block_editing::{block_range_for_source_index, root_block_starts};
use crate::markup::{BlockFace, block_face};

pub(crate) fn block_above(document: &str, block: &Range<usize>) -> Option<Range<usize>> {
    let start = root_block_starts(document)
        .into_iter()
        .take_while(|start| *start < block.start)
        .last()?;
    block_range_for_source_index(document, start)
}

pub(crate) fn block_below(document: &str, block: &Range<usize>) -> Option<Range<usize>> {
    let start = root_block_starts(document)
        .into_iter()
        .find(|start| *start >= block.end && *start > block.start)?;
    block_range_for_source_index(document, start)
}

/// The offset in `text` of the `column`th character of the line starting at `line_start`, held to
/// the end of that line.
pub(crate) fn offset_at_column(text: &str, line_start: usize, column: usize) -> usize {
    let line = text
        .get(line_start..)
        .and_then(|rest| rest.lines().next())
        .unwrap_or_default();
    line_start
        + line
            .char_indices()
            .nth(column)
            .map_or(line.len(), |(index, _)| index)
}

pub(crate) fn last_line_start(text: &str) -> usize {
    text.rfind('\n').map_or(0, |line_break| line_break + 1)
}

/// Whether the text of `current` may go onto the last line of `above` and still read as both did.
pub(crate) fn can_join(above: &str, current: &str) -> bool {
    let paragraph = matches!(
        Parser::new_ext(current, PARSE_OPTIONS).next(),
        Some(Event::Start(Tag::Paragraph))
    );
    let last_line = above
        .get(last_line_start(above)..)
        .unwrap_or_default()
        .trim();
    // A link definition reads as nothing, so no parsed part reaches the end of a block closing
    // with one.
    let ends_in_text = Parser::new_ext(above, PARSE_OPTIONS)
        .into_offset_iter()
        .any(|(_, range)| range.end >= above.trim_end().len());
    // Text added to the line underlining a heading, or after what closes one, would undo it.
    let underline = above.contains('\n')
        && !last_line.is_empty()
        && (last_line.bytes().all(|byte| byte == b'=')
            || last_line.bytes().all(|byte| byte == b'-'));
    let closed_heading = last_line.starts_with('#') && last_line.ends_with(['#', '}']);
    // Text after `[!NOTE]` on its own line turns the callout back into a plain quote.
    let ends_in_a_callout_marker = Parser::new_ext(above, PARSE_OPTIONS)
        .into_offset_iter()
        .any(|(event, range)| {
            matches!(event, Event::Start(Tag::BlockQuote(Some(_))))
                && range.start >= last_line_start(above)
        });
    paragraph
        && !ends_in_a_callout_marker
        && ends_in_text
        && block_face(above) != BlockFace::Source
        && !underline
        && !closed_heading
}

/// Whether `line` looks like nothing but the mark of a list item.
fn is_bare_marker(line: &str) -> bool {
    let line = line.trim_start_matches([' ', '\t', '>']).trim_end();
    let item = line
        .strip_prefix(['-', '*', '+'])
        .or_else(|| {
            line.trim_start_matches(|character: char| character.is_ascii_digit())
                .strip_prefix(['.', ')'])
                .filter(|_| line.starts_with(|character: char| character.is_ascii_digit()))
        })
        .map(str::trim);
    matches!(item, Some("" | "[ ]" | "[x]" | "[X]"))
}

/// Whether the last line of `block` holds no text: an empty line of a quote or a list, or a list
/// item the parser reads as empty. A line that carries on the paragraph above can look like either,
/// `1984.` for one, so the characters alone do not tell.
fn ends_in_an_empty_line(block: &str) -> bool {
    let start = last_line_start(block);
    let last_line = block.get(start..).unwrap_or_default();
    let mut opens_an_item = false;
    for (event, range) in Parser::new_ext(block, PARSE_OPTIONS).into_offset_iter() {
        match event {
            // An empty line of code is part of the code.
            Event::Start(Tag::CodeBlock(_)) if range.end > start => return false,
            Event::Start(Tag::Item) => opens_an_item |= range.start >= start,
            _ => {}
        }
    }
    let blank = last_line
        .trim_start_matches([' ', '\t', '>'])
        .trim_end()
        .is_empty();
    blank || (opens_an_item && is_bare_marker(last_line))
}

/// How much of `block` stays behind when Enter at its end leaves it, or `None` when Enter there
/// only breaks the line: a list, a quote or a fence that is still going.
pub(crate) fn length_when_left(block: &str) -> Option<usize> {
    let last_line = block.get(last_line_start(block)..)?;
    match Parser::new_ext(block, PARSE_OPTIONS).next()? {
        Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Table(_)) | Event::Rule => {
            Some(block.len())
        }
        Event::Start(Tag::List(_) | Tag::BlockQuote(_)) => ends_in_an_empty_line(block)
            .then(|| block.get(..last_line_start(block)))
            .flatten()
            .map(|kept| kept.trim_end().len())
            .filter(|length| *length > 0),
        Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) => {
            let fence = last_line.trim();
            let closed = block.contains('\n')
                && fence.len() >= 3
                && (fence.bytes().all(|byte| byte == b'`')
                    || fence.bytes().all(|byte| byte == b'~'));
            closed.then_some(block.len())
        }
        _ => None,
    }
}
