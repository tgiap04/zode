//! Markdown typed in Zode to Jira's document format (ADF), and the test of
//! whether a description can be edited without losing anything.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde_json::{Map, Value, json};

use crate::adf::{adf_to_markdown, children, node_type};

/// The document Jira is sent for `markdown`. HTML stays literal text.
pub(crate) fn markdown_to_adf(markdown: &str) -> Value {
    let mut builder = Builder {
        open: vec![Node::new("doc")],
        marks: Vec::new(),
        image: None,
    };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for event in Parser::new_ext(markdown, options) {
        builder.event(event);
    }
    let content = builder.finish();
    json!({ "type": "doc", "version": 1, "content": content })
}

/// The Markdown an editor may start from: only when turning it back gives
/// `document` again.
pub(crate) fn editable_markdown(document: &Value) -> Option<String> {
    if document.is_null() {
        return Some(String::new());
    }
    let markdown = adf_to_markdown(document);
    (normalized(&markdown_to_adf(&markdown)) == normalized(document)).then_some(markdown)
}

/// `document` without what carries no formatting: editor-assigned ids, empty
/// attribute and mark lists, the order of marks and how text runs are split.
fn normalized(node: &Value) -> Value {
    let Some(object) = node.as_object() else {
        return node.clone();
    };
    let mut result = Map::new();
    for (name, value) in object {
        match name.as_str() {
            "attrs" => {
                if let Some(attributes) = value.as_object() {
                    let kept = attributes
                        .iter()
                        .filter(|(name, value)| name.as_str() != "localId" && !value.is_null())
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect::<Map<_, _>>();
                    if !kept.is_empty() {
                        result.insert(name.clone(), Value::Object(kept));
                    }
                }
            }
            "marks" => {
                let mut marks = value
                    .as_array()
                    .map(|marks| marks.iter().map(normalized).collect::<Vec<_>>())
                    .unwrap_or_default();
                marks.sort_by_key(|mark| node_type(mark).to_string());
                if !marks.is_empty() {
                    result.insert(name.clone(), Value::Array(marks));
                }
            }
            "content" => {}
            "version" if node_type(node) == "doc" => {}
            _ => {
                result.insert(name.clone(), value.clone());
            }
        }
    }
    let content = merge_text(children(node).iter().map(normalized).collect());
    if !content.is_empty() {
        result.insert("content".to_string(), Value::Array(content));
    }
    Value::Object(result)
}

/// Joins neighbouring text nodes that are marked alike.
fn merge_text(nodes: Vec<Value>) -> Vec<Value> {
    let mut merged: Vec<Value> = Vec::with_capacity(nodes.len());
    for node in nodes {
        if let Some(previous) = merged.last_mut()
            && node_type(previous) == "text"
            && node_type(&node) == "text"
            && previous.get("marks") == node.get("marks")
            && let (Some(first), Some(second)) = (
                previous.get("text").and_then(Value::as_str),
                node.get("text").and_then(Value::as_str),
            )
        {
            let joined = format!("{first}{second}");
            if let Some(text) = previous.get_mut("text") {
                *text = Value::String(joined);
            }
            continue;
        }
        merged.push(node);
    }
    merged
}

struct Node {
    kind: &'static str,
    attributes: Map<String, Value>,
    content: Vec<Value>,
    /// Opened for loose text inside a list item or cell, which Markdown writes
    /// without a paragraph and ADF does not allow without one.
    implicit: bool,
}

impl Node {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            attributes: Map::new(),
            content: Vec::new(),
            implicit: false,
        }
    }

    fn with(mut self, name: &str, value: Value) -> Self {
        self.attributes.insert(name.to_string(), value);
        self
    }

    fn into_value(self) -> Value {
        let mut node = Map::new();
        node.insert("type".to_string(), Value::from(self.kind));
        if !self.attributes.is_empty() {
            node.insert("attrs".to_string(), Value::Object(self.attributes));
        }
        if self.kind != "rule" && self.kind != "hardBreak" {
            node.insert(
                "content".to_string(),
                Value::Array(merge_text(self.content)),
            );
        }
        Value::Object(node)
    }
}

struct Builder {
    /// The document, then each block still open inside it.
    open: Vec<Node>,
    marks: Vec<Value>,
    /// Where the image being read is, until its description wrote something.
    image: Option<String>,
}

impl Builder {
    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => self.text(&text),
            Event::Code(code) => {
                let mut marks = self
                    .marks
                    .iter()
                    .filter(|mark| node_type(mark) == "link")
                    .cloned()
                    .collect::<Vec<_>>();
                marks.push(json!({ "type": "code" }));
                self.inline(json!({ "type": "text", "text": &*code, "marks": marks }));
            }
            Event::SoftBreak | Event::HardBreak => self.inline(json!({ "type": "hardBreak" })),
            Event::Rule => self.block_leaf(Node::new("rule")),
            Event::FootnoteReference(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.text(&text)
            }
            Event::TaskListMarker(_) => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        if let Tag::Image { dest_url, .. } = &tag {
            self.image = Some(dest_url.to_string());
        }
        let node = match tag {
            Tag::Paragraph | Tag::HtmlBlock => Node::new("paragraph"),
            Tag::Heading { level, .. } => {
                Node::new("heading").with("level", Value::from(level as u8))
            }
            Tag::BlockQuote(_) => Node::new("blockquote"),
            Tag::CodeBlock(kind) => match kind {
                CodeBlockKind::Fenced(language) if !language.is_empty() => {
                    Node::new("codeBlock").with("language", Value::from(&*language))
                }
                _ => Node::new("codeBlock"),
            },
            Tag::List(Some(1)) => Node::new("orderedList"),
            Tag::List(Some(start)) => Node::new("orderedList").with("order", Value::from(start)),
            Tag::List(None) => Node::new("bulletList"),
            Tag::Item => Node::new("listItem"),
            Tag::Table(_) => Node::new("table"),
            // Marked so its cells know they are headers; dropped on close.
            Tag::TableHead => Node::new("tableRow").with("header", Value::Bool(true)),
            Tag::TableRow => Node::new("tableRow"),
            Tag::TableCell => {
                let in_header = self
                    .open
                    .last()
                    .is_some_and(|row| row.attributes.contains_key("header"));
                Node::new(if in_header {
                    "tableHeader"
                } else {
                    "tableCell"
                })
            }
            Tag::Emphasis => return self.marks.push(json!({ "type": "em" })),
            Tag::Strong => return self.marks.push(json!({ "type": "strong" })),
            Tag::Strikethrough => return self.marks.push(json!({ "type": "strike" })),
            // An image would have to be uploaded to Jira first, so it is sent
            // as a link to where it is.
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                return self
                    .marks
                    .push(json!({ "type": "link", "attrs": { "href": &*dest_url } }));
            }
            _ => return,
        };
        self.close_implicit();
        self.open.push(node);
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Emphasis => self.drop_mark("em"),
            TagEnd::Strong => self.drop_mark("strong"),
            TagEnd::Strikethrough => self.drop_mark("strike"),
            TagEnd::Image => {
                // An image without a description would leave nothing behind.
                if let Some(address) = self.image.take() {
                    self.text(&address);
                }
                self.drop_mark("link")
            }
            TagEnd::Link => self.drop_mark("link"),
            TagEnd::Paragraph
            | TagEnd::HtmlBlock
            | TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::Table
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::TableCell => {
                self.close_implicit();
                self.close();
            }
            _ => {}
        }
    }

    fn drop_mark(&mut self, kind: &str) {
        if let Some(index) = self.marks.iter().rposition(|mark| node_type(mark) == kind) {
            self.marks.remove(index);
        }
    }

    fn close(&mut self) {
        // The document itself is never closed.
        if self.open.len() < 2 {
            return;
        }
        let Some(mut node) = self.open.pop() else {
            return;
        };
        match node.kind {
            "tableRow" => {
                node.attributes.remove("header");
            }
            "codeBlock" => {
                let text = node
                    .content
                    .iter()
                    .filter_map(|child| child.get("text").and_then(Value::as_str))
                    .collect::<String>();
                let text = text.strip_suffix('\n').unwrap_or(&text);
                node.content = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![json!({ "type": "text", "text": text })]
                };
            }
            "paragraph" => {
                // An HTML block ends with its line break.
                while node
                    .content
                    .last()
                    .is_some_and(|last| node_type(last) == "hardBreak")
                {
                    node.content.pop();
                }
            }
            "tableHeader" | "tableCell" if node.content.is_empty() => {
                node.content
                    .push(json!({ "type": "paragraph", "content": [] }));
            }
            _ => {}
        }
        let value = node.into_value();
        if let Some(parent) = self.open.last_mut() {
            parent.content.push(value);
        }
    }

    fn close_implicit(&mut self) {
        if self.open.last().is_some_and(|node| node.implicit) {
            self.close();
        }
    }

    fn block_leaf(&mut self, node: Node) {
        self.close_implicit();
        let value = node.into_value();
        if let Some(parent) = self.open.last_mut() {
            parent.content.push(value);
        }
    }

    fn inline(&mut self, node: Value) {
        self.image = None;
        let needs_paragraph = self.open.last().is_some_and(|parent| {
            matches!(
                parent.kind,
                "doc" | "listItem" | "blockquote" | "tableHeader" | "tableCell"
            )
        });
        if needs_paragraph {
            let mut paragraph = Node::new("paragraph");
            paragraph.implicit = true;
            self.open.push(paragraph);
        }
        if let Some(parent) = self.open.last_mut() {
            parent.content.push(node);
        }
    }

    fn text(&mut self, text: &str) {
        let in_code = self
            .open
            .last()
            .is_some_and(|node| node.kind == "codeBlock");
        // HTML arrives with its line breaks; ADF text holds none.
        let mut lines = if in_code {
            vec![text]
        } else {
            text.split('\n').collect()
        }
        .into_iter()
        .peekable();
        while let Some(line) = lines.next() {
            if !line.is_empty() {
                let mut node = json!({ "type": "text", "text": line });
                if !self.marks.is_empty()
                    && !in_code
                    && let Some(object) = node.as_object_mut()
                {
                    object.insert("marks".to_string(), Value::Array(self.marks.clone()));
                }
                self.inline(node);
            }
            if lines.peek().is_some() {
                self.inline(json!({ "type": "hardBreak" }));
            }
        }
    }

    fn finish(mut self) -> Vec<Value> {
        while self.open.len() > 1 {
            self.close();
        }
        self.open
            .pop()
            .map(|document| document.content)
            .unwrap_or_default()
    }
}
