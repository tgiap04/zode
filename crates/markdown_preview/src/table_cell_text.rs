//! The two readings of a cell: as it stands in the source and as it is edited.

use std::ops::Range;

use markdown::parser::PARSE_OPTIONS;
use pulldown_cmark::{Event, Parser};

use crate::table_line::PADDING;

/// Where the `<br>`s of a cell's source are that break its line.
fn line_breaks(content: &str) -> Vec<Range<usize>> {
    // A letter in front keeps a tag at the start from being read as a block of HTML.
    let probe = format!("x{content}");
    Parser::new_ext(&probe, PARSE_OPTIONS)
        .into_offset_iter()
        .filter(|(event, range)| {
            matches!(event, Event::InlineHtml(_)) && probe.get(range.clone()) == Some("<br>")
        })
        .map(|(_, range)| range.start - 1..range.end - 1)
        .collect()
}

/// A cell's source as the text it is edited as: `<br>` breaks the line, `\|` is a pipe.
pub(crate) fn decode(content: &str) -> String {
    let mut lines = Vec::new();
    let mut start = 0;
    for tag in line_breaks(content) {
        lines.push(content.get(start..tag.start).unwrap_or_default());
        start = tag.end;
    }
    lines.push(content.get(start..).unwrap_or_default());
    lines.join("\n").replace("\\|", "|")
}

/// Where `offset` of the text [`decode`] gives for `content` is in `content` itself.
pub(crate) fn source_offset(content: &str, offset: usize) -> usize {
    let mut breaks = line_breaks(content).into_iter().peekable();
    let (mut source, mut decoded) = (0, 0);
    while decoded < offset {
        if let Some(tag) = breaks.next_if(|tag| tag.start == source) {
            source = tag.end;
            decoded += 1;
            continue;
        }
        let Some(rest) = content.get(source..) else {
            break;
        };
        if rest.starts_with("\\|") {
            source += 2;
            decoded += 1;
        } else if let Some(character) = rest.chars().next() {
            source += character.len_utf8();
            decoded += character.len_utf8();
        } else {
            break;
        }
    }
    source
}

/// The text of a cell as it goes into the source.
pub(crate) fn encode(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut content = String::with_capacity(text.len());
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        content.push_str(line);
        if lines.peek().is_some() {
            // A backslash right before the tag would turn it into text.
            if (line.len() - line.trim_end_matches('\\').len()) % 2 == 1 {
                content.push(' ');
            }
            content.push_str("<br>");
        }
    }
    content.replace('|', "\\|")
}

/// `content` with the padding `old` had, as wide as before where it fits.
pub(crate) fn padded(old: &str, content: &str) -> String {
    let blank = old.trim_matches(PADDING).is_empty();
    let lead_length = if blank {
        old.len().min(1)
    } else {
        old.len() - old.trim_start_matches(PADDING).len()
    };
    let lead = old.get(..lead_length).unwrap_or_default();
    let spaced = if blank {
        !old.is_empty()
    } else {
        old.ends_with(PADDING)
    };
    let used = lead.len() + content.chars().count();
    let trail = if spaced {
        old.chars().count().saturating_sub(used).max(1)
    } else {
        usize::from(content.ends_with('\\'))
    };
    format!("{lead}{content}{}", " ".repeat(trail))
}
