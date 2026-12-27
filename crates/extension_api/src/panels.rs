//! Building what a panel or a file view shows.
//!
//! A tree is made of [`Element`]s. Zode draws each in its own style:
//!
//! ```
//! use zed_extension_api::panels::{Button, Element, TextField};
//!
//! let element = Element::column([
//!     Element::heading("Notes"),
//!     Element::text("Nothing here yet."),
//!     Element::row([
//!         TextField::new("title").placeholder("New note").into(),
//!         Button::new("add", "Add").primary().into(),
//!     ]),
//! ]);
//! ```

use crate::wit::zed::extension::panels as wit_panels;

pub(crate) use wit_panels::Tree;
pub use wit_panels::{
    Button, ButtonStyle, Checkbox, CheckboxChange, Event, TextChange, TextField, TextStyle,
    request_redraw,
};
use wit_panels::{Code, ListStyle, Node, Part, Progress, Table, Text};

/// A part of a panel or a file view, with the parts inside it.
#[derive(Debug, Clone)]
pub struct Element {
    part: Part,
    children: Vec<Element>,
}

impl Element {
    fn leaf(part: Part) -> Self {
        Self {
            part,
            children: Vec::new(),
        }
    }

    fn parent(part: Part, children: impl IntoIterator<Item = Element>) -> Self {
        Self {
            part,
            children: children.into_iter().collect(),
        }
    }

    /// Children one below the other.
    pub fn column(children: impl IntoIterator<Item = Element>) -> Self {
        Self::parent(Part::Column, children)
    }

    /// Children side by side, wrapping when there is no room.
    pub fn row(children: impl IntoIterator<Item = Element>) -> Self {
        Self::parent(Part::Row, children)
    }

    /// Children one below the other, each after a bullet.
    pub fn list(children: impl IntoIterator<Item = Element>) -> Self {
        Self::parent(Part::List(ListStyle::Bulleted), children)
    }

    /// Children one below the other, each after its number.
    pub fn numbered_list(children: impl IntoIterator<Item = Element>) -> Self {
        Self::parent(Part::List(ListStyle::Numbered), children)
    }

    /// Plain text, drawn as written.
    pub fn text(content: impl Into<String>) -> Self {
        Self::styled_text(content, TextStyle::Normal)
    }

    /// The title of what follows.
    pub fn heading(content: impl Into<String>) -> Self {
        Self::styled_text(content, TextStyle::Heading)
    }

    /// Plain text in the given style.
    pub fn styled_text(content: impl Into<String>, style: TextStyle) -> Self {
        Self::leaf(Part::Text(Text {
            content: content.into(),
            style,
        }))
    }

    /// Markdown, without HTML and without images.
    pub fn markdown(source: impl Into<String>) -> Self {
        Self::leaf(Part::Markdown(source.into()))
    }

    /// A block of code, highlighted as `language` when Zode knows it.
    pub fn code(content: impl Into<String>, language: Option<&str>) -> Self {
        Self::leaf(Part::Code(Code {
            content: content.into(),
            language: language.map(str::to_string),
        }))
    }

    /// A table. Every row needs as many cells as there are columns.
    pub fn table<Column, Row, Cell>(
        columns: impl IntoIterator<Item = Column>,
        rows: impl IntoIterator<Item = Row>,
    ) -> Self
    where
        Column: Into<String>,
        Row: IntoIterator<Item = Cell>,
        Cell: Into<String>,
    {
        Self::leaf(Part::Table(Table {
            columns: columns.into_iter().map(Into::into).collect(),
            rows: rows
                .into_iter()
                .map(|row| row.into_iter().map(Into::into).collect())
                .collect(),
        }))
    }

    /// How far along something is, between 0 and 1. `None` when not known.
    pub fn progress(label: Option<&str>, value: Option<f32>) -> Self {
        Self::leaf(Part::Progress(Progress {
            label: label.map(str::to_string),
            value,
        }))
    }

    /// A line between what is above and what is below.
    pub fn separator() -> Self {
        Self::leaf(Part::Separator)
    }

    /// Lays the tree out as the list of nodes Zode takes, every node after
    /// its parent.
    pub(crate) fn into_tree(self) -> Tree {
        let mut nodes = vec![Node {
            part: self.part,
            children: Vec::new(),
        }];
        let mut waiting = std::collections::VecDeque::from([(0, self.children)]);
        while let Some((parent, children)) = waiting.pop_front() {
            for child in children {
                let index = nodes.len();
                nodes[parent].children.push(index as u32);
                nodes.push(Node {
                    part: child.part,
                    children: Vec::new(),
                });
                waiting.push_back((index, child.children));
            }
        }
        Tree { nodes }
    }
}

impl From<Button> for Element {
    fn from(button: Button) -> Self {
        Self::leaf(Part::Button(button))
    }
}

impl From<TextField> for Element {
    fn from(field: TextField) -> Self {
        Self::leaf(Part::TextField(field))
    }
}

impl From<Checkbox> for Element {
    fn from(checkbox: Checkbox) -> Self {
        Self::leaf(Part::Checkbox(checkbox))
    }
}

impl Button {
    /// A button whose presses arrive as [`Event::Pressed`] with `id`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            style: ButtonStyle::Normal,
            disabled: false,
        }
    }

    /// Makes the button stand out as the main thing to do.
    pub fn primary(mut self) -> Self {
        self.style = ButtonStyle::Primary;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl TextField {
    /// An empty field, named `id` in events.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: None,
            value: String::new(),
            placeholder: String::new(),
            disabled: false,
        }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Checkbox {
    /// A checkbox whose presses arrive as [`Event::Toggled`] with `id`.
    pub fn new(id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            checked,
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_is_laid_out_with_every_node_after_its_parent() {
        let tree = Element::column([
            Element::row([Element::text("a"), Element::text("b")]),
            Element::separator(),
            Element::list([Element::text("c")]),
        ])
        .into_tree();

        let children: Vec<Vec<u32>> = tree
            .nodes
            .iter()
            .map(|node| node.children.clone())
            .collect();
        assert_eq!(
            children,
            [
                vec![1, 2, 3],
                vec![4, 5],
                vec![],
                vec![6],
                vec![],
                vec![],
                vec![]
            ]
        );
        let texts: Vec<&str> = tree
            .nodes
            .iter()
            .filter_map(|node| match &node.part {
                Part::Text(text) => Some(text.content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["a", "b", "c"]);
    }
}
