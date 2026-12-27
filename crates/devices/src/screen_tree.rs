//! `uiautomator dump` as a tree an agent can read, with a reference for every
//! element it can tap. Every string in the dump is the app's own, so none of it
//! can start a line or grow without bound.

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Context as _, bail};
use roxmltree::{Document, Node, ParsingOptions};

/// The parser descends once per level, so a deeper tree would end the process.
const MAX_DEPTH: usize = 200;
const MAX_NODES: u32 = 100_000;
const MAX_ELEMENTS: usize = 400;
const MAX_TEXT_CHARS: usize = 100;
const MAX_NAME_CHARS: usize = 80;

#[derive(Debug)]
pub struct ScreenTree {
    pub text: String,
    /// The middle of each element, in the device's pixels, by its reference.
    pub refs: HashMap<String, (u32, u32)>,
}

pub fn parse_screen_tree(xml: &str) -> anyhow::Result<ScreenTree> {
    let xml = xml.trim();
    if !(xml.ends_with("</hierarchy>") || xml.ends_with("<hierarchy />")) {
        bail!("the dump of the screen is cut off or empty; try again");
    }
    if nesting_depth(xml) > MAX_DEPTH {
        bail!("the screen nests too deeply to be read; use device_screenshot");
    }
    let options = ParsingOptions {
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options)
        .context("the dump of the screen could not be read")?;
    let mut tree = ScreenTree {
        text: String::new(),
        refs: HashMap::new(),
    };
    let mut omitted = 0;
    let mut waiting = vec![(document.root_element(), 0)];
    while let Some((node, depth)) = waiting.pop() {
        let mut child_depth = depth;
        if let Some(element) = Element::of(node) {
            if tree.refs.len() < MAX_ELEMENTS {
                element.write(depth, &mut tree);
                child_depth += 1;
            } else {
                omitted += 1;
            }
        }
        let children: Vec<Node> = node.children().filter(Node::is_element).collect();
        waiting.extend(children.into_iter().rev().map(|child| (child, child_depth)));
    }
    if omitted > 0 {
        writeln!(tree.text, "… {omitted} more elements are not listed.")?;
    }
    if tree.refs.is_empty() {
        tree.text = "Nothing on the screen can be read; use device_screenshot.".to_string();
    }
    Ok(tree)
}

/// How deep the tags of `xml` go. A `>` inside a quoted value ends no tag.
fn nesting_depth(xml: &str) -> usize {
    let (mut depth, mut deepest) = (0usize, 0usize);
    let mut characters = xml.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '<' {
            continue;
        }
        let closing = characters.peek() == Some(&'/');
        let declaration = matches!(characters.peek(), Some('?' | '!'));
        let mut quote = None;
        let mut last = '<';
        for character in characters.by_ref() {
            match quote {
                Some(open) if character == open => quote = None,
                Some(_) => {}
                None if character == '>' => break,
                None if matches!(character, '"' | '\'') => quote = Some(character),
                None => {}
            }
            last = character;
        }
        if closing {
            depth = depth.saturating_sub(1);
        } else if !declaration && last != '/' {
            depth += 1;
            deepest = deepest.max(depth);
        }
    }
    deepest
}

struct Element {
    class: String,
    text: String,
    description: String,
    id: String,
    flags: Vec<&'static str>,
    middle: (u32, u32),
}

impl Element {
    /// `None` for what has nothing to say and nothing to tap, and for what
    /// takes no room on the screen.
    fn of(node: Node) -> Option<Self> {
        if !node.has_tag_name("node") {
            return None;
        }
        let is = |name: &str| node.attribute(name) == Some("true");
        let value = |name: &str| node.attribute(name).unwrap_or_default();
        let password = is("password");
        let text = if password {
            String::new()
        } else {
            clipped(value("text"), MAX_TEXT_CHARS)
        };
        let description = clipped(value("content-desc"), MAX_TEXT_CHARS);
        let resource = value("resource-id");
        let id = name_of(resource.rsplit('/').next().unwrap_or_default());
        let mut flags = Vec::new();
        for (attribute, flag) in [
            ("clickable", "clickable"),
            ("long-clickable", "long-clickable"),
            ("scrollable", "scrollable"),
            ("focused", "focused"),
            ("selected", "selected"),
            ("password", "password"),
        ] {
            if is(attribute) {
                flags.push(flag);
            }
        }
        if is("checkable") {
            flags.push(if is("checked") {
                "checked"
            } else {
                "unchecked"
            });
        }
        if text.is_empty() && description.is_empty() && id.is_empty() && flags.is_empty() {
            return None;
        }
        if node.attribute("enabled") == Some("false") {
            flags.push("disabled");
        }
        let class = name_of(value("class").rsplit('.').next().unwrap_or_default());
        Some(Self {
            class: if class.is_empty() {
                "View".to_string()
            } else {
                class
            },
            text,
            description,
            id,
            flags,
            middle: middle_of(value("bounds"))?,
        })
    }

    fn write(&self, depth: usize, tree: &mut ScreenTree) {
        let reference = format!("e{}", tree.refs.len() + 1);
        let line = &mut tree.text;
        line.push_str(&"  ".repeat(depth.min(20)));
        line.push_str("- ");
        line.push_str(&self.class);
        // Quoted with escapes, so the app's text stays on its own line.
        if !self.text.is_empty() {
            line.push_str(&format!(" {:?}", self.text));
        }
        if !self.description.is_empty() {
            line.push_str(&format!(" desc={:?}", self.description));
        }
        if !self.id.is_empty() {
            line.push_str(" id=");
            line.push_str(&self.id);
        }
        for flag in &self.flags {
            line.push(' ');
            line.push_str(flag);
        }
        let (x, y) = self.middle;
        line.push_str(&format!(" [ref={reference} at {x},{y}]\n"));
        tree.refs.insert(reference, self.middle);
    }
}

fn clipped(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// A class or resource name, which is printed bare.
fn name_of(name: &str) -> String {
    name.chars()
        .filter(|character| {
            character.is_alphanumeric() || matches!(character, '.' | '_' | '-' | '$')
        })
        .take(MAX_NAME_CHARS)
        .collect()
}

/// The middle of `[left,top][right,bottom]`, when that box has any size.
fn middle_of(bounds: &str) -> Option<(u32, u32)> {
    let mut numbers = bounds
        .split(['[', ']', ','])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<i64>().ok());
    let (left, top, right, bottom) = (
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
    );
    if right <= left || bottom <= top {
        return None;
    }
    let middle = |low: i64, high: i64| u32::try_from(low.saturating_add(high) / 2).ok();
    Some((middle(left, right)?, middle(top, bottom)?))
}
