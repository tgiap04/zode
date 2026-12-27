//! The style sheets of an SVG, read with the parser that the renderer reads
//! them with. The renderer tries each rule on every element that it makes, and
//! copies the declarations of those that match.

use anyhow::{Result, bail};
use i18n::mark;
use roxmltree::Node;
use simplecss::{AttributeOperator, PseudoClass, StyleSheet};

use super::MAX_VALUE_LENGTH;
use super::expansion::{Cost, Expanded};

/// Bytes of the style sheets together.
const MAX_LENGTH: usize = 16 * 1024;

/// The rules read so far are sorted again after each style sheet.
const MAX_SHEETS: usize = 64;

/// Each selector of a rule takes a copy of its declarations.
const MAX_COPIED_DECLARATIONS: usize = 100_000;

/// Rules and declarations times the elements that they are tried on.
const MAX_MATCHING: u64 = 10_000_000;

/// A selector that names ancestors tries them in every combination.
const MAX_SELECTOR_STEPS: u64 = 20_000_000;

/// `None` for style sheets that cost too much to read.
pub(super) fn read<'a>(root: Node<'a, '_>) -> Result<Option<StyleSheet<'a>>> {
    let texts = root
        .descendants()
        .filter(|node| node.tag_name().name() == "style")
        .flat_map(|element| element.children())
        .filter(Node::is_text)
        .filter_map(|child| child.text());
    let mut sheets = Vec::new();
    let mut length = 0usize;
    for text in texts {
        length = length.saturating_add(text.len());
        if length > MAX_LENGTH || sheets.len() >= MAX_SHEETS {
            return Ok(None);
        }
        // The parser skips them in some places and trips over them in others.
        if text.contains("/*") {
            bail!(mark("its style sheet has comments"));
        }
        // A reference that a style sheet gives to elements is not seen on any of
        // them.
        if text.contains('[') || text.contains("url(") {
            bail!(mark("its style sheet refers to other elements"));
        }
        if text.contains("inherit") && text.contains("clip-path") {
            bail!(mark("its style sheet hands down a clip path"));
        }
        sheets.push(text);
    }

    let count = |character: char| -> usize {
        sheets
            .iter()
            .map(|text| text.matches(character).count())
            .sum()
    };
    let selectors = count(',').saturating_add(1);
    let declarations = count(':').saturating_add(1);
    if selectors.saturating_mul(declarations) > MAX_COPIED_DECLARATIONS {
        return Ok(None);
    }

    let mut style_sheet = StyleSheet::new();
    for text in sheets {
        style_sheet.parse_more(text);
    }
    for rule in &style_sheet.rules {
        // They look past everything that stands between two elements.
        let selector = rule.selector.to_string();
        if selector.contains('+') || selector.contains(":first-child") {
            bail!(mark("its style sheet selects elements by their neighbours"));
        }
        let is_long = |value: &str| value.len() > MAX_VALUE_LENGTH;
        if rule.declarations.iter().any(|found| is_long(found.value)) {
            return Ok(None);
        }
    }
    Ok(Some(style_sheet))
}

/// Adds what the rules give to every element that they reach. `false` where
/// finding that out already takes too long.
pub(super) fn apply(style_sheet: &StyleSheet, root: Node, expanded: &mut Expanded) -> bool {
    let declarations: usize = style_sheet
        .rules
        .iter()
        .map(|rule| rule.declarations.len().saturating_add(1))
        .sum();
    let steps_of_one_element = style_sheet
        .rules
        .iter()
        .map(|rule| (expanded.depth as u64).saturating_pow(ancestors_named(rule)))
        .fold(0u64, u64::saturating_add);
    if (declarations as u64).saturating_mul(expanded.nodes) > MAX_MATCHING
        || steps_of_one_element.saturating_mul(expanded.nodes) > MAX_SELECTOR_STEPS
    {
        return false;
    }

    let mut costs = Vec::new();
    for element in root.descendants().filter(Node::is_element) {
        let mut cost = Cost::default();
        for rule in &style_sheet.rules {
            if rule.selector.matches(&Styled(element)) {
                for declaration in &rule.declarations {
                    cost.add_declaration(declaration.name, declaration.value);
                }
            }
        }
        costs.push((element, cost));
    }
    for (element, cost) in costs {
        expanded.charge(element, &cost);
    }
    true
}

/// How many of its ancestors a selector looks for at any distance.
fn ancestors_named(rule: &simplecss::Rule) -> u32 {
    let selector = rule.selector.to_string();
    let mut named = 0u32;
    let mut is_child = true;
    for part in selector.split_ascii_whitespace() {
        if part == ">" {
            is_child = true;
        } else {
            if !is_child {
                named = named.saturating_add(1);
            }
            is_child = false;
        }
    }
    named
}

/// An element as the renderer shows it to the style sheets.
struct Styled<'a, 'input>(Node<'a, 'input>);

impl simplecss::Element for Styled<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(Styled)
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(Styled)
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        self.0.tag_name().name() == local_name
    }

    fn attribute_matches(&self, local_name: &str, operator: AttributeOperator) -> bool {
        self.0
            .attribute(local_name)
            .is_some_and(|value| operator.matches(value))
    }

    fn pseudo_class_matches(&self, class: PseudoClass) -> bool {
        class == PseudoClass::FirstChild && self.prev_sibling_element().is_none()
    }
}
