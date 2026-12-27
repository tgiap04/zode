//! Jira's document format (ADF) to Markdown.
//!
//! Text nodes are literal text, so whatever Markdown would read in them is
//! escaped. A node this does not know is shown as its text, or named, never
//! left out.

use serde_json::Value;

const MAX_TABLE_CELLS: usize = 20_000;

/// The Markdown that shows `document`.
pub(crate) fn adf_to_markdown(document: &Value) -> String {
    block(document)
}

/// Text that is not a document (Jira Server's) as Markdown that shows it as
/// typed, line for line.
pub(crate) fn plain_text_to_markdown(text: &str) -> String {
    text.replace("\r\n", "\n")
        .split("\n\n")
        .map(|part| {
            let lines = part
                .trim_matches('\n')
                .split('\n')
                .map(escape)
                .collect::<Vec<_>>()
                .join("\\\n");
            paragraph_of(&lines)
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(crate) fn node_type(node: &Value) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn children(node: &Value) -> &[Value] {
    node.get("content")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn attribute<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    node.get("attrs")?.get(name)?.as_str()
}

fn is_inline(node: &Value) -> bool {
    matches!(
        node_type(node),
        "text"
            | "hardBreak"
            | "mention"
            | "emoji"
            | "date"
            | "status"
            | "inlineCard"
            | "mediaInline"
            | "placeholder"
            | "inlineExtension"
    )
}

fn blocks(nodes: &[Value]) -> String {
    nodes
        .iter()
        .map(block)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn block(node: &Value) -> String {
    match node_type(node) {
        "doc" => blocks(children(node)),
        "paragraph" => paragraph(children(node)),
        "heading" => {
            let level = node
                .get("attrs")
                .and_then(|attrs| attrs.get("level"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 6);
            format!("{} {}", "#".repeat(level as usize), inline(children(node)))
        }
        "bulletList" | "taskList" | "decisionList" => list(node, None),
        "orderedList" => {
            let start = node
                .get("attrs")
                .and_then(|attrs| attrs.get("order"))
                .and_then(Value::as_u64)
                .unwrap_or(1);
            list(node, Some(start))
        }
        "codeBlock" => code_block(node),
        "blockquote" => quoted(&blocks(children(node))),
        "panel" => {
            let kind = attribute(node, "panelType").unwrap_or("note");
            quoted(&format!(
                "**{}**\n\n{}",
                escape(kind),
                blocks(children(node))
            ))
        }
        "expand" | "nestedExpand" => {
            let title = attribute(node, "title").unwrap_or_default().trim();
            let body = blocks(children(node));
            if title.is_empty() {
                body
            } else {
                format!("**{}**\n\n{body}", escape(title))
            }
        }
        "rule" => "---".to_string(),
        "table" => table(node),
        "mediaSingle" | "mediaGroup" => blocks(children(node)),
        "media" => media(node),
        "blockCard" | "embedCard" => inline(std::slice::from_ref(node)),
        _ if is_inline(node) => paragraph(std::slice::from_ref(node)),
        other => {
            let inner = children(node);
            if !inner.is_empty() {
                if inner.iter().all(is_inline) {
                    return paragraph(inner);
                }
                return blocks(inner);
            }
            match ["text", "title", "url"]
                .iter()
                .find_map(|name| attribute(node, name))
            {
                Some(text) => paragraph_of(&escape(text)),
                None => unsupported(other),
            }
        }
    }
}

fn unsupported(kind: &str) -> String {
    format!("\\[unsupported content: {}\\]", escape(kind))
}

fn paragraph(nodes: &[Value]) -> String {
    paragraph_of(&inline(nodes))
}

/// Escapes what would make a line start a block: a heading, quote or list.
fn paragraph_of(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let line = line.trim_start();
            if line.starts_with(['#', '>', '-', '+', '=']) {
                return format!("\\{line}");
            }
            let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            match line.get(digits..) {
                Some(rest) if digits > 0 && rest.starts_with(['.', ')']) => {
                    format!("{}\\{rest}", &line[..digits])
                }
                _ => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn inline(nodes: &[Value]) -> String {
    let mut markdown = String::new();
    for node in nodes {
        match node_type(node) {
            "text" => push_text(&mut markdown, node),
            "hardBreak" => markdown.push_str("\\\n"),
            "mention" | "status" | "placeholder" => markdown.push_str(&escape(
                attribute(node, "text")
                    .or_else(|| attribute(node, "id"))
                    .unwrap_or_default(),
            )),
            "emoji" => markdown.push_str(&escape(
                attribute(node, "text")
                    .or_else(|| attribute(node, "shortName"))
                    .unwrap_or_default(),
            )),
            "date" => markdown.push_str(&date(node)),
            "inlineCard" | "blockCard" | "embedCard" => match attribute(node, "url") {
                Some(url) => markdown.push_str(url),
                None => markdown.push_str(&unsupported(node_type(node))),
            },
            "mediaInline" | "media" => markdown.push_str(&media(node)),
            other => {
                if !children(node).is_empty() {
                    markdown.push_str(&inline(children(node)));
                } else if let Some(text) = ["text", "title", "url"]
                    .iter()
                    .find_map(|name| attribute(node, name))
                {
                    markdown.push_str(&escape(text));
                } else {
                    markdown.push_str(&unsupported(other));
                }
            }
        }
    }
    markdown
}

fn push_text(markdown: &mut String, node: &Value) {
    let Some(text) = node.get("text").and_then(Value::as_str) else {
        return;
    };
    let marks = node
        .get("marks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let has = |kind: &str| marks.iter().any(|mark| node_type(mark) == kind);
    // Emphasis does not open or close next to a space.
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len().max(start);
    let (before, rest) = text.split_at(start);
    let (middle, after) = rest.split_at(end - start);
    markdown.push_str(before);
    if !middle.is_empty() {
        let mut styled = if has("code") {
            code_span(middle)
        } else {
            escape(middle)
        };
        if has("strike") {
            styled = format!("~~{styled}~~");
        }
        if has("em") {
            styled = format!("*{styled}*");
        }
        if has("strong") {
            styled = format!("**{styled}**");
        }
        let href = marks
            .iter()
            .find(|mark| node_type(mark) == "link")
            .and_then(|mark| attribute(mark, "href"));
        if let Some(href) = href {
            styled = format!("[{styled}]({})", link_destination(href));
        }
        markdown.push_str(&styled);
    }
    markdown.push_str(after);
}

/// Text that Markdown reads back as itself. A bare web address is left as it
/// is, so it stays one address.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        if word.starts_with("https://") || word.starts_with("http://") {
            escaped.push_str(word);
            continue;
        }
        for character in word.chars() {
            if matches!(
                character,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '~' | '&'
            ) {
                escaped.push('\\');
            }
            escaped.push(character);
        }
    }
    escaped
}

/// A fence longer than any run of backticks inside.
fn fence(text: &str, shortest: usize) -> String {
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        run = if character == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat((longest + 1).max(shortest))
}

fn code_span(text: &str) -> String {
    let fence = fence(text, 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn link_destination(href: &str) -> String {
    let href = href
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace(['\n', '\r'], "");
    if href.contains([' ', '(', ')']) {
        format!("<{href}>")
    } else {
        href
    }
}

fn date(node: &Value) -> String {
    let timestamp = attribute(node, "timestamp").unwrap_or_default();
    timestamp
        .parse()
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map_or_else(
            || escape(timestamp),
            |date| date.format("%Y-%m-%d").to_string(),
        )
}

/// Attachments are not fetched: they are named, and a file kept elsewhere is
/// a link.
fn media(node: &Value) -> String {
    let name = attribute(node, "alt")
        .or_else(|| attribute(node, "name"))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("unnamed");
    match attribute(node, "url") {
        Some(url) => format!("[attachment: {}]({})", escape(name), link_destination(url)),
        None => format!("\\[attachment: {}\\]", escape(name)),
    }
}

fn list(node: &Value, start: Option<u64>) -> String {
    children(node)
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let marker = match start {
                Some(start) => format!("{}. ", start.saturating_add(index as u64)),
                None => "- ".to_string(),
            };
            let state = match attribute(item, "state") {
                Some("DONE" | "DECIDED") => "\\[x\\] ",
                Some("TODO") => "\\[ \\] ",
                _ => "",
            };
            let inner = children(item);
            let body = if inner.iter().all(is_inline) {
                inline(inner)
            } else if node_type(item) == "taskList" {
                block(item)
            } else {
                blocks(inner)
            };
            let indented = body.replace('\n', &format!("\n{}", " ".repeat(marker.len())));
            // An indented blank line stays blank.
            let indented = indented
                .split('\n')
                .map(|line| if line.trim().is_empty() { "" } else { line })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{marker}{state}{indented}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn code_block(node: &Value) -> String {
    let text = children(node)
        .iter()
        .filter_map(|child| child.get("text").and_then(Value::as_str))
        .collect::<String>();
    let fence = fence(&text, 3);
    let language = attribute(node, "language")
        .unwrap_or_default()
        .replace(['\n', '\r', '`'], "");
    format!("{fence}{language}\n{text}\n{fence}")
}

fn quoted(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A Markdown table has a header row and one line per cell, so merged cells
/// and block content are flattened into the cell's text.
fn table(node: &Value) -> String {
    let rows = children(node)
        .iter()
        .map(|row| {
            children(row)
                .iter()
                .map(|cell| {
                    let text = blocks(children(cell))
                        .replace("\\\n", " ")
                        .replace('\n', " ")
                        .replace('|', "\\|");
                    (node_type(cell) == "tableHeader", text)
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return String::new();
    }
    // Short rows are filled up to the widest one, so a small answer could ask
    // for a table far larger than itself.
    if columns.saturating_mul(rows.len()) > MAX_TABLE_CELLS {
        return "*(A table too large to show was left out.)*".to_string();
    }
    let line = |cells: Vec<&str>| {
        let mut cells = cells;
        cells.resize(columns, "");
        format!("| {} |", cells.join(" | "))
    };
    let has_header = rows
        .first()
        .is_some_and(|row| row.iter().all(|(header, _)| *header));
    let mut lines = Vec::with_capacity(rows.len() + 2);
    let mut rows = rows.iter();
    if has_header && let Some(header) = rows.next() {
        lines.push(line(header.iter().map(|(_, text)| text.as_str()).collect()));
    } else {
        lines.push(line(Vec::new()));
    }
    lines.push(line(vec!["---"; columns]));
    lines.extend(rows.map(|row| line(row.iter().map(|(_, text)| text.as_str()).collect())));
    lines.join("\n")
}
