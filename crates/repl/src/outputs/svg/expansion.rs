//! What the renderer would make of the elements of an SVG: `use` and the
//! references repeat parts of it any number of times.

use anyhow::{Result, bail};
use collections::{HashMap, hash_map::Entry};
use i18n::mark;
use roxmltree::{Node, NodeId};
use simplecss::DeclarationTokenizer;

use super::graph::{Edge, heights, referenced_first, times};
use super::references::references_of;

/// Elements the renderer may make. A scatter plot takes one for every point.
const MAX_NODES: u64 = 100_000;

/// Bytes of attributes and text of the elements it makes, which it copies for
/// each.
const MAX_COPIED_BYTES: u64 = 16 * 1024 * 1024;

/// Attributes of the elements it makes, each of which it keeps in a record of
/// its own.
const MAX_ATTRIBUTES: u64 = 2_000_000;

/// Characters of text times the elements that hold them: shaping compares the
/// one with the other.
const MAX_TEXT_SHAPING: u64 = 200_000;

/// Both the parser and the renderer call themselves once for each level.
const MAX_EXPANDED_DEPTH: usize = 128;

/// Gradients and stops times the elements that may be painted with them. An
/// element takes its paint from its parents, so any of them may be.
const MAX_PAINT_STEPS: u64 = 2_500_000;

/// The attributes that the renderer makes of a `font`.
const ATTRIBUTES_OF_FONT: u64 = 18;

/// The attributes that the renderer makes of a `marker`.
const ATTRIBUTES_OF_MARKER: u64 = 3;

/// What one element takes each time the renderer makes it.
#[derive(Default)]
pub(super) struct Cost {
    bytes: u64,
    attributes: u64,
    /// The longest list that the elements below it read again, each for itself.
    handed_down: u64,
}

impl Cost {
    fn add(&mut self, name: &str, value: &str) {
        let length = value.len() as u64;
        self.bytes = self.bytes.saturating_add(length);
        self.attributes = self.attributes.saturating_add(1);
        if matches!(name, "stroke-dasharray" | "font-family" | "font") {
            self.handed_down = self.handed_down.max(length);
        }
    }

    pub(super) fn add_declaration(&mut self, name: &str, value: &str) {
        self.add(name, value);
        self.attributes = self.attributes.saturating_add(match name {
            "font" => ATTRIBUTES_OF_FONT,
            "marker" => ATTRIBUTES_OF_MARKER,
            _ => 0,
        });
    }

    fn of(element: Node) -> Self {
        let mut cost = Self::default();
        for attribute in element.attributes() {
            let (name, value) = (attribute.name(), attribute.value());
            if name != "style" {
                cost.add(name, value);
                continue;
            }
            let bytes = cost.bytes;
            for declaration in DeclarationTokenizer::from(value) {
                cost.add_declaration(declaration.name, declaration.value);
            }
            // All of it is read, also what is no declaration.
            cost.bytes = bytes.saturating_add(value.len() as u64);
        }
        for text in element.children().filter(Node::is_text) {
            let length = text.text().map_or(0, str::len) as u64;
            cost.bytes = cost.bytes.saturating_add(length);
        }
        cost
    }
}

pub(super) struct Expanded {
    times: HashMap<NodeId, u64>,
    pub(super) nodes: u64,
    pub(super) depth: usize,
    copied: u64,
    attributes: u64,
    shaping: u64,
    handed_down: u64,
    paint_steps: u64,
}

impl Expanded {
    /// How many times an element is made.
    pub(super) fn times(&self, element: Node) -> u64 {
        self.times.get(&element.id()).copied().unwrap_or(0)
    }

    pub(super) fn charge(&mut self, element: Node, cost: &Cost) {
        let times = self.times(element);
        self.copied = self.copied.saturating_add(times.saturating_mul(cost.bytes));
        self.attributes = self
            .attributes
            .saturating_add(times.saturating_mul(cost.attributes));
        self.handed_down = self.handed_down.max(cost.handed_down);
    }

    pub(super) fn is_affordable(&self) -> bool {
        self.nodes <= MAX_NODES
            && self.copied <= MAX_COPIED_BYTES
            && self.attributes <= MAX_ATTRIBUTES
            && self.shaping <= MAX_TEXT_SHAPING
            && self.handed_down.saturating_mul(self.nodes) <= MAX_COPIED_BYTES
            && self.paint_steps.saturating_mul(self.nodes) <= MAX_PAINT_STEPS
    }
}

/// `None` where it would make too much.
pub(super) fn expand(root: Node) -> Result<Option<Expanded>> {
    let elements: Vec<Node> = root.descendants().filter(Node::is_element).collect();
    let edges = edges(&elements)?;
    let order = referenced_first(&edges)?;
    let depth = heights(&edges, &order).first().copied().unwrap_or(0);
    if depth > MAX_EXPANDED_DEPTH {
        return Ok(None);
    }

    let times = times(&edges, &order);
    let mut expanded = Expanded {
        nodes: times.iter().copied().fold(0, u64::saturating_add),
        times: elements.iter().map(Node::id).zip(times).collect(),
        depth,
        copied: 0,
        attributes: 0,
        shaping: 0,
        handed_down: 0,
        paint_steps: longest_paint(&elements, &edges, &order),
    };
    for &element in &elements {
        expanded.charge(element, &Cost::of(element));
        if element.tag_name().name() == "text" {
            let shaping = expanded.times(element).saturating_mul(shaping_of(element));
            expanded.shaping = expanded.shaping.saturating_add(shaping);
        }
    }
    Ok(expanded.is_affordable().then_some(expanded))
}

/// What each element makes the renderer make or read: its children, and what it
/// refers to.
fn edges(elements: &[Node]) -> Result<Vec<Vec<Edge>>> {
    let index_of: HashMap<NodeId, usize> = elements
        .iter()
        .enumerate()
        .map(|(index, element)| (element.id(), index))
        .collect();
    let mut named = HashMap::default();
    for (index, element) in elements.iter().enumerate() {
        for attribute in element.attributes().filter(|found| found.name() == "id") {
            match named.entry(attribute.value()) {
                Entry::Vacant(entry) => entry.insert(index),
                // Which of the two is meant differs from one reference to another.
                Entry::Occupied(_) => bail!(mark("two of its elements have one id")),
            };
        }
    }

    elements
        .iter()
        .map(|&element| {
            let mut edges: Vec<Edge> = element
                .children()
                .filter_map(|child| index_of.get(&child.id()).copied())
                .map(Edge::Makes)
                .collect();
            let is_use = element.tag_name().name() == "use";
            for id in references_of(element)? {
                let Some(&target) = named.get(id) else {
                    continue;
                };
                // A gradient is read where it is used, and not made again.
                let is_read = !is_use && elements.get(target).copied().is_some_and(is_gradient);
                edges.push(if is_read {
                    Edge::Reads(target)
                } else {
                    Edge::Makes(target)
                });
            }
            Ok(edges)
        })
        .collect()
}

fn is_gradient(element: Node) -> bool {
    matches!(
        element.tag_name().name(),
        "linearGradient" | "radialGradient"
    )
}

/// The gradients and stops that the renderer goes through for one paint, at the
/// most: each gradient leads to the next one until it finds what it looks for.
fn longest_paint(elements: &[Node], edges: &[Vec<Edge>], order: &[usize]) -> u64 {
    let mut steps = vec![0u64; elements.len()];
    for &index in order {
        let Some(element) = elements.get(index).copied().filter(|&it| is_gradient(it)) else {
            continue;
        };
        let own = element.children().filter(Node::is_element).count() as u64;
        let further = edges
            .get(index)
            .into_iter()
            .flatten()
            .filter_map(|edge| steps.get(edge.target()))
            .copied()
            .fold(0u64, u64::saturating_add);
        if let Some(steps) = steps.get_mut(index) {
            *steps = own.saturating_add(further).saturating_add(1);
        }
    }
    steps.into_iter().max().unwrap_or(0)
}

fn shaping_of(text: Node) -> u64 {
    let mut characters = 0u64;
    let mut elements = 1u64;
    for node in text.descendants() {
        if node.is_element() {
            elements = elements.saturating_add(1);
        } else if node.is_text() {
            let length = node.text().map_or(0, |text| text.chars().count()) as u64;
            characters = characters.saturating_add(length);
        }
    }
    characters.saturating_mul(elements)
}
