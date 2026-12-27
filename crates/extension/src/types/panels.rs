use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;

/// The most parts a tree may have. Each cell of a table counts as one.
pub const MAX_PARTS: usize = 2_000;
/// How deep parts may sit inside each other, the root included.
pub const MAX_DEPTH: usize = 16;
/// The most text one part may hold.
pub const MAX_PART_TEXT_BYTES: usize = 64 * 1024;
/// The most text a whole tree may hold.
pub const MAX_TREE_TEXT_BYTES: usize = 512 * 1024;
/// The longest ID of a part that sends events.
pub const MAX_PART_ID_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    Normal,
    Muted,
    Heading,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PanelPart {
    Text {
        content: String,
        style: TextStyle,
    },
    Markdown(String),
    Code {
        content: String,
        language: Option<String>,
    },
    Button {
        id: String,
        label: String,
        primary: bool,
        disabled: bool,
    },
    TextField {
        id: String,
        label: Option<String>,
        value: String,
        placeholder: String,
        disabled: bool,
    },
    Checkbox {
        id: String,
        label: String,
        checked: bool,
        disabled: bool,
    },
    List {
        numbered: bool,
    },
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Progress {
        label: Option<String>,
        value: Option<f32>,
    },
    Separator,
    Column,
    Row,
}

impl PanelPart {
    /// The ID its events carry, for a part that sends them.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Button { id, .. } | Self::TextField { id, .. } | Self::Checkbox { id, .. } => {
                Some(id)
            }
            _ => None,
        }
    }

    fn may_have_children(&self) -> bool {
        matches!(self, Self::List { .. } | Self::Column | Self::Row)
    }

    /// How many parts this one counts as. Its texts are drawn one by one, so a
    /// table costs what its cells do.
    fn weight(&self) -> usize {
        match self {
            Self::Table { columns, rows } => rows
                .iter()
                .fold(columns.len(), |cells, row| cells.saturating_add(row.len()))
                .max(1),
            _ => 1,
        }
    }

    fn text_bytes(&self) -> usize {
        let optional = |text: &Option<String>| text.as_ref().map_or(0, String::len);
        match self {
            Self::Text { content, .. } | Self::Markdown(content) => content.len(),
            Self::Code { content, language } => content.len() + optional(language),
            Self::Button { id, label, .. } | Self::Checkbox { id, label, .. } => {
                id.len() + label.len()
            }
            Self::TextField {
                id,
                label,
                value,
                placeholder,
                ..
            } => id.len() + optional(label) + value.len() + placeholder.len(),
            Self::Table { columns, rows } => columns
                .iter()
                .chain(rows.iter().flatten())
                .map(String::len)
                .sum(),
            Self::Progress { label, .. } => optional(label),
            Self::List { .. } | Self::Separator | Self::Column | Self::Row => 0,
        }
    }
}

/// A part as an extension sends it, with the positions of its children.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelNode {
    pub part: PanelPart,
    pub children: Vec<u32>,
}

/// A part with the parts inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelElement {
    pub part: PanelPart,
    pub children: Vec<PanelElement>,
}

/// What a panel or a file view shows, known to be a tree and to be within
/// every bound.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelTree {
    root: PanelElement,
}

impl PanelTree {
    /// Checks what an extension sent. Nothing about `nodes` is trusted: they
    /// may point nowhere, at each other in a circle, or twice at the same one.
    pub fn from_nodes(nodes: Vec<PanelNode>) -> Result<Self> {
        ensure!(!nodes.is_empty(), "the tree is empty");
        ensure!(
            nodes.len() <= MAX_PARTS,
            "the tree has {} parts, and at most {MAX_PARTS} are drawn",
            nodes.len()
        );
        let weight = nodes
            .iter()
            .fold(0usize, |sum, node| sum.saturating_add(node.part.weight()));
        ensure!(
            weight <= MAX_PARTS,
            "the tree has {weight} parts with the cells of its tables, and at most {MAX_PARTS} are drawn"
        );

        let mut ids = HashSet::default();
        let mut text_bytes = 0;
        for (index, node) in nodes.iter().enumerate() {
            check_part(index, &node.part)?;
            text_bytes += node.part.text_bytes();
            if let Some(id) = node.part.id() {
                ensure!(ids.insert(id), "two parts have the ID {id:?}");
            }
            ensure!(
                node.children.is_empty() || node.part.may_have_children(),
                "part {index} has children, which its kind cannot have"
            );
        }
        ensure!(
            text_bytes <= MAX_TREE_TEXT_BYTES,
            "the tree holds {text_bytes} bytes of text, and at most {MAX_TREE_TEXT_BYTES} are drawn"
        );
        let order = parents_before_children(&nodes)?;
        let root = assemble(nodes, order).context("the tree is empty")?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &PanelElement {
        &self.root
    }
}

fn check_part(index: usize, part: &PanelPart) -> Result<()> {
    let text_bytes = part.text_bytes();
    ensure!(
        text_bytes <= MAX_PART_TEXT_BYTES || matches!(part, PanelPart::Table { .. }),
        "part {index} holds {text_bytes} bytes of text, and at most {MAX_PART_TEXT_BYTES} are drawn"
    );
    if let Some(id) = part.id() {
        ensure!(!id.is_empty(), "part {index} has an empty ID");
        ensure!(
            id.len() <= MAX_PART_ID_BYTES,
            "the ID of part {index} is longer than {MAX_PART_ID_BYTES} bytes"
        );
    }
    match part {
        PanelPart::Table { columns, rows } => {
            ensure!(
                !columns.is_empty(),
                "the table in part {index} has no columns"
            );
            for (row_index, row) in rows.iter().enumerate() {
                ensure!(
                    row.len() == columns.len(),
                    "row {row_index} of the table in part {index} has {} cells for {} columns",
                    row.len(),
                    columns.len()
                );
            }
        }
        PanelPart::Progress {
            value: Some(value), ..
        } => ensure!(
            value.is_finite(),
            "the progress in part {index} is not a number"
        ),
        _ => {}
    }
    Ok(())
}

/// The nodes in an order where each comes after its parent, having checked
/// that every one is reached from the first exactly once.
fn parents_before_children(nodes: &[PanelNode]) -> Result<Vec<usize>> {
    let mut seen = vec![false; nodes.len()];
    let mut order = Vec::with_capacity(nodes.len());
    let mut waiting = vec![(0usize, 1usize)];
    if let Some(root) = seen.first_mut() {
        *root = true;
    }
    while let Some((index, depth)) = waiting.pop() {
        ensure!(
            depth <= MAX_DEPTH,
            "parts sit more than {MAX_DEPTH} deep inside each other"
        );
        order.push(index);
        let Some(node) = nodes.get(index) else {
            bail!("part {index} does not exist");
        };
        for child in &node.children {
            let child = *child as usize;
            let Some(seen) = seen.get_mut(child) else {
                bail!("part {index} has a child, {child}, that does not exist");
            };
            ensure!(!*seen, "part {child} is in the tree more than once");
            *seen = true;
            waiting.push((child, depth + 1));
        }
    }
    if let Some(index) = seen.iter().position(|seen| !seen) {
        bail!("part {index} is not in the tree");
    }
    Ok(order)
}

/// Builds the elements from the leaves up, so no depth of input can exhaust
/// the stack. `order` lists every node once, each after its parent.
fn assemble(nodes: Vec<PanelNode>, order: Vec<usize>) -> Option<PanelElement> {
    let mut nodes: Vec<Option<PanelNode>> = nodes.into_iter().map(Some).collect();
    let mut built: Vec<Option<PanelElement>> = nodes.iter().map(|_| None).collect();
    for index in order.into_iter().rev() {
        let Some(node) = nodes.get_mut(index).and_then(Option::take) else {
            continue;
        };
        let children = node
            .children
            .iter()
            .filter_map(|child| built.get_mut(*child as usize)?.take())
            .collect();
        if let Some(slot) = built.get_mut(index) {
            *slot = Some(PanelElement {
                part: node.part,
                children,
            });
        }
    }
    built.into_iter().next().flatten()
}

/// Something the user did in a panel or a file view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelEvent {
    Pressed { id: String },
    Changed { id: String, value: String },
    Submitted { id: String, value: String },
    Toggled { id: String, checked: bool },
    Refresh,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &str) -> PanelPart {
        PanelPart::Text {
            content: content.to_string(),
            style: TextStyle::Normal,
        }
    }

    fn button(id: &str) -> PanelPart {
        PanelPart::Button {
            id: id.to_string(),
            label: "Go".to_string(),
            primary: false,
            disabled: false,
        }
    }

    fn node(part: PanelPart, children: &[u32]) -> PanelNode {
        PanelNode {
            part,
            children: children.to_vec(),
        }
    }

    fn error(nodes: Vec<PanelNode>) -> String {
        PanelTree::from_nodes(nodes)
            .expect_err("the tree should be refused")
            .to_string()
    }

    /// A column over `count - 1` texts, so `count` parts in all.
    fn wide(count: usize) -> Vec<PanelNode> {
        let children: Vec<u32> = (1..count as u32).collect();
        let mut nodes = vec![node(PanelPart::Column, &children)];
        nodes.extend((1..count).map(|_| node(text("a"), &[])));
        nodes
    }

    /// Columns inside each other, `depth` in all.
    fn deep(depth: usize) -> Vec<PanelNode> {
        (0..depth)
            .map(|index| {
                if index + 1 == depth {
                    node(PanelPart::Column, &[])
                } else {
                    node(PanelPart::Column, &[index as u32 + 1])
                }
            })
            .collect()
    }

    fn table(columns: usize, rows: usize, cell: &str) -> PanelPart {
        PanelPart::Table {
            columns: vec![cell.to_string(); columns],
            rows: vec![vec![cell.to_string(); columns]; rows],
        }
    }

    #[test]
    fn a_tree_keeps_the_order_of_its_parts() {
        let tree = PanelTree::from_nodes(vec![
            node(PanelPart::Column, &[3, 1]),
            node(text("second"), &[]),
            node(text("inner"), &[]),
            node(PanelPart::Row, &[2]),
        ])
        .unwrap();
        assert_eq!(
            tree.root(),
            &PanelElement {
                part: PanelPart::Column,
                children: vec![
                    PanelElement {
                        part: PanelPart::Row,
                        children: vec![PanelElement {
                            part: text("inner"),
                            children: vec![],
                        }],
                    },
                    PanelElement {
                        part: text("second"),
                        children: vec![],
                    },
                ],
            }
        );
    }

    #[test]
    fn the_number_of_parts_is_bounded() {
        assert!(PanelTree::from_nodes(wide(MAX_PARTS)).is_ok());
        assert!(error(wide(MAX_PARTS + 1)).contains("parts"));
    }

    #[test]
    fn the_cells_of_a_table_count_as_parts() {
        // The header is a cell too, and one column moves the count by one.
        let rows = MAX_PARTS - 1;
        assert!(PanelTree::from_nodes(vec![node(table(1, rows, "a"), &[])]).is_ok());
        assert!(error(vec![node(table(1, rows + 1, "a"), &[])]).contains("cells"));
    }

    #[test]
    fn the_depth_is_bounded() {
        assert!(PanelTree::from_nodes(deep(MAX_DEPTH)).is_ok());
        assert!(error(deep(MAX_DEPTH + 1)).contains("deep"));
        assert!(error(deep(MAX_PARTS)).contains("deep"));
    }

    #[test]
    fn the_text_of_a_part_and_of_the_tree_is_bounded() {
        let longest = "a".repeat(MAX_PART_TEXT_BYTES);
        assert!(PanelTree::from_nodes(vec![node(text(&longest), &[])]).is_ok());
        assert!(error(vec![node(text(&format!("{longest}a")), &[])]).contains("bytes of text"));

        let full = MAX_TREE_TEXT_BYTES / MAX_PART_TEXT_BYTES;
        let filled = |count: usize, extra: &str| {
            let mut nodes = vec![node(
                PanelPart::Column,
                &(1..=count as u32 + 1).collect::<Vec<_>>(),
            )];
            nodes.extend((0..count).map(|_| node(PanelPart::Markdown(longest.clone()), &[])));
            nodes.push(node(text(extra), &[]));
            nodes
        };
        assert!(PanelTree::from_nodes(filled(full, "")).is_ok());
        assert!(error(filled(full, "a")).contains("the tree holds"));

        // One cell short of the count of parts, and still too much text.
        let cell = "a".repeat(MAX_TREE_TEXT_BYTES / 100 + 1);
        assert!(error(vec![node(table(10, 9, &cell), &[])]).contains("the tree holds"));
    }

    #[test]
    fn damaged_trees_are_refused() {
        assert!(error(vec![]).contains("empty"));
        assert!(error(vec![node(PanelPart::Column, &[1])]).contains("does not exist"));
        assert!(error(vec![node(PanelPart::Column, &[u32::MAX])]).contains("does not exist"));
        assert!(error(vec![node(PanelPart::Column, &[0])]).contains("more than once"));
        assert!(
            error(vec![
                node(PanelPart::Column, &[1]),
                node(PanelPart::Column, &[2]),
                node(PanelPart::Column, &[1]),
            ])
            .contains("more than once")
        );
        assert!(
            error(vec![node(PanelPart::Row, &[1, 1]), node(text("a"), &[])])
                .contains("more than once")
        );
        assert!(
            error(vec![node(PanelPart::Column, &[]), node(text("a"), &[])])
                .contains("not in the tree")
        );
        // A circle nothing leads to.
        assert!(
            error(vec![
                node(PanelPart::Column, &[]),
                node(PanelPart::Column, &[2]),
                node(PanelPart::Column, &[1]),
            ])
            .contains("not in the tree")
        );
        assert!(
            error(vec![node(text("a"), &[1]), node(text("b"), &[])])
                .contains("its kind cannot have")
        );
    }

    #[test]
    fn ids_are_present_short_and_unique() {
        let column = |parts: Vec<PanelPart>| {
            let mut nodes = vec![node(
                PanelPart::Column,
                &(1..=parts.len() as u32).collect::<Vec<_>>(),
            )];
            nodes.extend(parts.into_iter().map(|part| node(part, &[])));
            nodes
        };
        let checkbox = PanelPart::Checkbox {
            id: "same".to_string(),
            label: String::new(),
            checked: false,
            disabled: false,
        };
        assert!(PanelTree::from_nodes(column(vec![button("a"), button("b")])).is_ok());
        assert!(error(column(vec![button("same"), checkbox])).contains("two parts"));
        assert!(error(column(vec![button("")])).contains("empty ID"));
        let longest = "a".repeat(MAX_PART_ID_BYTES);
        assert!(PanelTree::from_nodes(column(vec![button(&longest)])).is_ok());
        assert!(error(column(vec![button(&format!("{longest}a"))])).contains("longer"));
    }

    #[test]
    fn tables_and_progress_make_sense() {
        let uneven = PanelPart::Table {
            columns: vec!["a".to_string(), "b".to_string()],
            rows: vec![vec!["1".to_string()]],
        };
        assert!(error(vec![node(uneven, &[])]).contains("1 cells for 2 columns"));
        assert!(error(vec![node(table(0, 0, ""), &[])]).contains("no columns"));
        // Rows of nothing would otherwise weigh nothing, however many there are.
        assert!(error(vec![node(table(0, MAX_PARTS * 10, ""), &[])]).contains("no columns"));
        for value in [f32::NAN, f32::INFINITY] {
            let progress = PanelPart::Progress {
                label: None,
                value: Some(value),
            };
            assert!(error(vec![node(progress, &[])]).contains("not a number"));
        }
    }
}
