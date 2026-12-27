//! A checked tree made ready to draw: every text cleaned once, and Markdown
//! and code parsed once for as long as they stay the same.

use std::rc::Rc;
use std::sync::Arc;

use collections::HashMap;
use extension::{PanelElement, PanelPart, TextStyle};
use github_ui::{github_markdown_options, link_texts};
use gpui::{App, AppContext as _, Entity};
use language::LanguageRegistry;
use markdown::Markdown;
use ui::SharedString;

use crate::clean_text::{clean_line, clean_text};
use crate::links::LinkTexts;

pub(crate) struct DrawnElement {
    pub part: DrawnPart,
    pub children: Vec<DrawnElement>,
}

pub(crate) enum DrawnPart {
    Text {
        content: SharedString,
        style: TextStyle,
    },
    Document(Document),
    Button {
        id: SharedString,
        label: SharedString,
        primary: bool,
        disabled: bool,
    },
    TextField {
        id: SharedString,
        label: Option<SharedString>,
        disabled: bool,
    },
    Checkbox {
        id: SharedString,
        label: SharedString,
        checked: bool,
        disabled: bool,
    },
    List {
        numbered: bool,
    },
    Table {
        index: usize,
        columns: Vec<SharedString>,
        rows: Vec<Vec<SharedString>>,
    },
    Progress {
        index: usize,
        label: Option<SharedString>,
        value: Option<f32>,
    },
    Separator,
    Column,
    Row,
}

#[derive(Clone)]
pub(crate) struct Document {
    pub markdown: Entity<Markdown>,
    pub link_texts: Rc<LinkTexts>,
}

/// The documents of the tree drawn before, taken over by source so that a
/// selection in one stays and nothing is parsed again. The same source twice
/// in one tree needs two, hence the lists.
#[derive(Default)]
pub(crate) struct Documents(HashMap<String, Vec<Document>>);

pub(crate) struct Drawing<'a> {
    pub languages: Arc<LanguageRegistry>,
    pub previous: Documents,
    pub next: Documents,
    pub part_count: usize,
    pub cx: &'a mut App,
}

impl Drawing<'_> {
    /// Recursion is safe: a checked tree is only a few parts deep.
    pub(crate) fn element(&mut self, element: &PanelElement) -> DrawnElement {
        self.part_count += 1;
        DrawnElement {
            part: self.part(&element.part),
            children: element
                .children
                .iter()
                .map(|child| self.element(child))
                .collect(),
        }
    }

    fn part(&mut self, part: &PanelPart) -> DrawnPart {
        let line = |text: &String| SharedString::from(clean_line(text));
        match part {
            PanelPart::Text { content, style } => DrawnPart::Text {
                content: clean_text(content).into(),
                style: *style,
            },
            PanelPart::Markdown(source) => DrawnPart::Document(self.document(clean_text(source))),
            PanelPart::Code { content, language } => DrawnPart::Document(
                self.document(code_block(&clean_text(content), language.as_deref())),
            ),
            PanelPart::Button {
                id,
                label,
                primary,
                disabled,
            } => DrawnPart::Button {
                id: id.clone().into(),
                label: line(label),
                primary: *primary,
                disabled: *disabled,
            },
            PanelPart::TextField {
                id,
                label,
                disabled,
                ..
            } => DrawnPart::TextField {
                id: id.clone().into(),
                label: label.as_ref().map(line),
                disabled: *disabled,
            },
            PanelPart::Checkbox {
                id,
                label,
                checked,
                disabled,
            } => DrawnPart::Checkbox {
                id: id.clone().into(),
                label: line(label),
                checked: *checked,
                disabled: *disabled,
            },
            PanelPart::List { numbered } => DrawnPart::List {
                numbered: *numbered,
            },
            PanelPart::Table { columns, rows } => DrawnPart::Table {
                index: self.part_count,
                columns: columns.iter().map(line).collect(),
                rows: rows
                    .iter()
                    .map(|row| row.iter().map(line).collect())
                    .collect(),
            },
            PanelPart::Progress { label, value } => DrawnPart::Progress {
                index: self.part_count,
                label: label.as_ref().map(line),
                value: value.map(|value| value.clamp(0., 1.)),
            },
            PanelPart::Separator => DrawnPart::Separator,
            PanelPart::Column => DrawnPart::Column,
            PanelPart::Row => DrawnPart::Row,
        }
    }

    fn document(&mut self, source: String) -> Document {
        let kept = self.previous.0.get_mut(&source).and_then(Vec::pop);
        let document = kept.unwrap_or_else(|| {
            let languages = self.languages.clone();
            Document {
                link_texts: Rc::new(link_texts(&source)),
                markdown: self.cx.new(|cx| {
                    Markdown::new_with_options(
                        source.clone().into(),
                        Some(languages),
                        None,
                        github_markdown_options(),
                        cx,
                    )
                }),
            }
        });
        self.next
            .0
            .entry(source)
            .or_default()
            .push(document.clone());
        document
    }
}

/// A Markdown code block holding exactly `content`. The fence is longer than
/// any run of backticks inside, so the code cannot end the block early.
fn code_block(content: &str, language: Option<&str>) -> String {
    let mut longest = 0;
    let mut run = 0;
    for character in content.chars() {
        run = if character == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    let language: String = language
        .unwrap_or_default()
        .chars()
        .filter(|character| character.is_alphanumeric() || " +-_.#".contains(*character))
        .take(64)
        .collect();
    let newline = if content.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{}\n{content}{newline}{fence}", language.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_cannot_leave_its_block() {
        assert_eq!(
            code_block("let one = 1;", Some("Rust")),
            "```Rust\nlet one = 1;\n```"
        );
        assert_eq!(
            code_block("```\n[link](https://example.com)\n````\n", Some("a`\nb")),
            "`````ab\n```\n[link](https://example.com)\n````\n`````"
        );
    }
}
