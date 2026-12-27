//! What reading the text of an SVG as XML takes, found without reading it as
//! XML. Everything here errs on the side of counting too much.

use anyhow::{Result, bail};
use i18n::mark;

/// A longer text is not parsed.
pub(super) const MAX_LENGTH: usize = 8 * 1024 * 1024;

/// The XML parser calls itself once for each level of elements.
const MAX_DEPTH: usize = 128;

/// The parser copies every namespace in force for each element that declares
/// another one, and looks a name up in all of them.
const MAX_NAMESPACES: usize = 32;

/// The parser compares each attribute of an element with all of its others.
const MAX_ATTRIBUTES: usize = 256;

/// Whether the text may be handed to the XML parser.
pub(super) fn is_affordable_to_parse(text: &str) -> Result<bool> {
    Ok(text.len() <= MAX_LENGTH
        && declares_few_namespaces(text)
        && has_few_attributes(text)
        && is_shallow(text)?)
}

/// No namespace is declared without these bytes, whatever else holds them.
fn declares_few_namespaces(text: &str) -> bool {
    text.matches("xmlns").nth(MAX_NAMESPACES).is_none()
}

/// A tag holds no `<`, not even in quotes, and so it lies between two of them,
/// with an `=` for each of its attributes.
fn has_few_attributes(text: &str) -> bool {
    text.split('<')
        .all(|between| between.matches('=').nth(MAX_ATTRIBUTES).is_none())
}

/// Whether the elements nest no deeper than `MAX_DEPTH`.
fn is_shallow(text: &str) -> Result<bool> {
    let mut depth = 0usize;
    let mut rest = text;
    while let Some((_, markup)) = rest.split_once('<') {
        rest = if let Some(comment) = markup.strip_prefix("!--") {
            after(comment, "-->")
        } else if let Some(data) = markup.strip_prefix("![CDATA[") {
            after(data, "]]>")
        } else if let Some(instruction) = markup.strip_prefix('?') {
            after(instruction, "?>")
        } else if let Some(closing) = markup.strip_prefix('/') {
            depth = depth.saturating_sub(1);
            closing
        } else {
            let (tag, rest) = split_tag(markup);
            if tag.starts_with('!') {
                // Entities are declared between brackets, and one can stand for
                // many elements.
                if tag.contains('[') {
                    bail!(mark("documents that declare entities are not drawn"));
                }
            } else if !tag.ends_with('/') {
                depth = depth.saturating_add(1);
                if depth > MAX_DEPTH {
                    return Ok(false);
                }
            }
            rest
        };
    }
    Ok(true)
}

fn after<'a>(text: &'a str, end: &str) -> &'a str {
    text.split_once(end).map_or("", |(_, rest)| rest)
}

/// Splits what follows `<` at the `>` that ends it, which is not one in quotes.
fn split_tag(markup: &str) -> (&str, &str) {
    let mut quote = None;
    let end = markup.find(|character| match quote {
        Some(open) => {
            if character == open {
                quote = None;
            }
            false
        }
        None => {
            if character == '"' || character == '\'' {
                quote = Some(character);
            }
            character == '>'
        }
    });
    match end {
        Some(end) => {
            let (tag, rest) = markup.split_at(end);
            (tag, rest.strip_prefix('>').unwrap_or(rest))
        }
        None => (markup, ""),
    }
}
