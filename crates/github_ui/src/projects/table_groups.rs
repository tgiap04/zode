//! A table view grouped by a field: a heading with a count before each
//! group's rows, the way github.com draws it.

use std::collections::{BTreeMap, HashSet};

use github::{ProjectDetails, ProjectFieldKind, ProjectV2Item, ProjectValue, ProjectView};

use crate::projects::project_layout::{cell_text, value_of};
use i18n::tr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableLine {
    Group {
        name: String,
        count: usize,
    },
    /// An index into the items.
    Item(usize),
}

/// `order`'s items as table lines: as they are when the view groups by
/// nothing, else under a heading per group. Items with no value come first
/// under "No <field>"; a single select's options and an iteration field's
/// open iterations each get a heading even while empty, as on github.com.
pub fn table_lines(
    view: Option<&ProjectView>,
    details: &ProjectDetails,
    items: &[ProjectV2Item],
    order: &[usize],
) -> Vec<TableLine> {
    let field = view
        .into_iter()
        .flat_map(|view| view.group_by_fields.iter())
        .find_map(|field_id| details.field(field_id));
    let Some(field) = field else {
        return order.iter().copied().map(TableLine::Item).collect();
    };
    // `(key, name)` of each group in the order it is drawn; key "" is
    // the group of items without a value.
    let mut groups: Vec<(String, String)> =
        vec![(String::new(), tr!("No {field}", field = field.name))];
    match &field.kind {
        ProjectFieldKind::SingleSelect(options) => groups.extend(
            options
                .iter()
                .map(|option| (option.id.clone(), option.name.clone())),
        ),
        ProjectFieldKind::Iteration(iterations) => groups.extend(
            iterations
                .iter()
                .filter(|iteration| !iteration.completed)
                .map(|iteration| (iteration.id.clone(), iteration.title.clone())),
        ),
        _ => {}
    }
    // A deleted option or iteration counts as no value, as on a board.
    let fixed = groups.len();
    let mut known = groups
        .iter()
        .map(|(key, _)| key.clone())
        .collect::<HashSet<_>>();
    let mut members: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for index in order {
        let Some(item) = items.get(*index) else {
            continue;
        };
        let key = match (&field.kind, value_of(item, &field.id)) {
            (
                ProjectFieldKind::SingleSelect(_),
                Some(ProjectValue::SingleSelect { option_id, .. }),
            ) => Some(option_id.clone()).filter(|id| known.contains(id)),
            (
                ProjectFieldKind::Iteration(iterations),
                Some(ProjectValue::Iteration {
                    iteration_id,
                    title,
                    ..
                }),
            ) => {
                // A finished iteration is a group only while it holds items.
                let in_field = iterations
                    .iter()
                    .any(|iteration| &iteration.id == iteration_id);
                if in_field && known.insert(iteration_id.clone()) {
                    groups.push((iteration_id.clone(), title.clone()));
                }
                Some(iteration_id.clone()).filter(|id| known.contains(id))
            }
            (ProjectFieldKind::SingleSelect(_) | ProjectFieldKind::Iteration(_), _) => None,
            _ => {
                let text = cell_text(field, item);
                if !text.is_empty() && known.insert(text.clone()) {
                    groups.push((text.clone(), text.clone()));
                }
                Some(text)
            }
        }
        .unwrap_or_default();
        members.entry(key).or_default().push(*index);
    }
    // Groups found among the values, rather than the field's own options,
    // read best in order: numbers by size, the rest by name.
    if let Some(found) = groups.get_mut(fixed..) {
        if let ProjectFieldKind::Iteration(iterations) = &field.kind {
            // Finished iterations, oldest first.
            let start = |key: &str| {
                iterations
                    .iter()
                    .find(|iteration| iteration.id == key)
                    .map(|iteration| iteration.start_date.clone())
                    .unwrap_or_default()
            };
            found.sort_by_key(|(key, _)| start(key));
        } else if field.kind == ProjectFieldKind::Number {
            found.sort_by(|(left, _), (right, _)| {
                let number = |text: &str| text.parse::<f64>().unwrap_or(f64::MAX);
                number(left).total_cmp(&number(right))
            });
        } else {
            found.sort_by_key(|(_, name)| name.to_lowercase());
        }
    }
    let mut lines = Vec::with_capacity(order.len() + groups.len());
    for (position, (key, name)) in groups.into_iter().enumerate() {
        let rows = members.remove(&key).unwrap_or_default();
        // An empty "No <field>" says nothing; the field's own empty groups do.
        if position == 0 && rows.is_empty() {
            continue;
        }
        lines.push(TableLine::Group {
            name,
            count: rows.len(),
        });
        lines.extend(rows.into_iter().map(TableLine::Item));
    }
    lines
}
