use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use github::{ProjectField, ProjectFieldKind, ProjectV2Item, ProjectValue};
use gpui::{
    AbsoluteLength, App, Context, Entity, IntoElement, MouseButton, MouseDownEvent, WeakEntity,
    Window, px,
};
use i18n::t;
use ui::{
    ColumnWidthConfig, ResizableColumnsState, Table, TableResizeBehavior, Tooltip, prelude::*,
};

use crate::avatar::render_people;
use crate::projects::board_card_render::{card_icon, item_people};
use crate::projects::field_editor::{FieldEditing, field_editing};
use crate::projects::field_editor_render::FieldEditorParts;
use crate::projects::project_layout::{CardIcon, cell_text, table_fields, value_of};
use crate::projects::projects_section::ProjectsSection;
use crate::projects::table_groups::TableLine;
use crate::untrusted_text::reveal_hidden_characters;

/// How a cell is drawn besides its text.
enum CellDisplay {
    Text,
    /// `(login, avatar URL)` of the assignees.
    People(Vec<(String, Option<String>)>),
    /// An icon and a count, the cell's text on hover.
    Count(CardIcon, String),
}

struct Cell {
    text: SharedString,
    display: CellDisplay,
    field_id: String,
    /// Clicking it edits it here; other cells open the item.
    editable: bool,
}

impl ProjectsSection {
    /// The view's visible fields as columns, rows in the view's sort order.
    /// Text, number, date, single-select and iteration cells are edited in
    /// place; a right click on a row opens its menu.
    pub(crate) fn render_table(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(details) = self.details() else {
            return div().into_any_element();
        };
        let fields = table_fields(self.view(), details);
        if fields.is_empty() {
            return Label::new(t("This view shows no fields."))
                .color(Color::Muted)
                .into_any_element();
        }
        let header = fields
            .iter()
            .map(|field| SharedString::from(reveal_hidden_characters(&field.name).into_owned()))
            .collect::<Vec<_>>();
        let Some(lines) = self.table_lines() else {
            return div().into_any_element();
        };
        let editing = self.field_edit().map(|edit| {
            (
                edit.item_id.clone(),
                edit.field_id.clone(),
                FieldEditorParts::of(edit),
            )
        });
        let column_widths = column_widths(&fields, window, cx);
        let handle = cx.entity().downgrade();
        let count = lines.len();
        let column_count = fields.len();
        let row_handle = handle.clone();
        let rows_lines = lines.clone();
        div()
            .size_full()
            .child(
                Table::new(fields.len())
                    .striped()
                    .width_config(ColumnWidthConfig::Resizable(column_widths))
                    .fill_last_column()
                    .interactable(&self.table_state)
                    .map_row(move |(position, row), _window, cx| {
                        // Only the rows on screen get here, so the item is
                        // looked up for those alone.
                        let index = match lines.get(position) {
                            Some(TableLine::Item(index)) => *index,
                            Some(TableLine::Group { .. }) => {
                                return row
                                    .debug_selector(move || {
                                        format!("github-project-group-{position}")
                                    })
                                    .bg(cx.theme().colors().surface_background)
                                    .into_any_element();
                            }
                            None => return row.into_any_element(),
                        };
                        let Some(item_id) = row_handle
                            .read_with(cx, |section, _| {
                                section.items().get(index).map(|item| item.id.clone())
                            })
                            .ok()
                            .flatten()
                        else {
                            return row.into_any_element();
                        };
                        let opener = row_handle.clone();
                        let menu = row_handle.clone();
                        row.debug_selector(move || format!("github-project-row-{position}"))
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                opener
                                    .update(cx, |section, cx| section.open_item(index, window, cx))
                                    .ok();
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                move |event: &MouseDownEvent, window, cx| {
                                    let position = event.position;
                                    menu.update(cx, |section, cx| {
                                        section.select_card(item_id.clone(), cx);
                                        section.deploy_card_menu(
                                            item_id.clone(),
                                            Some(position),
                                            window,
                                            cx,
                                        );
                                    })
                                    .ok();
                                    cx.stop_propagation();
                                },
                            )
                            .into_any_element()
                    })
                    .header(header)
                    // Cells are worked out for the rows on screen only, not
                    // for every item on each frame.
                    .uniform_list("github-project-table", count, move |range, _window, cx| {
                        let rows = visible_rows(&handle, &rows_lines, range, cx);
                        rows.iter()
                            .map(|row| {
                                let (position, item_id, cells) = match row {
                                    VisibleRow::Group { name, count } => {
                                        return render_group_heading(name, *count, column_count);
                                    }
                                    VisibleRow::Item {
                                        position,
                                        item_id,
                                        cells,
                                    } => (position, item_id, cells),
                                };
                                let (position, item_id) = (*position, item_id.as_str());
                                cells
                                    .iter()
                                    .enumerate()
                                    .map(|(column, cell)| {
                                        if let Some((_, _, parts)) = editing.as_ref().filter(
                                            |(edited_item, edited_field, _)| {
                                                edited_item == item_id
                                                    && *edited_field == cell.field_id
                                            },
                                        ) {
                                            return parts.render(handle.clone(), cx);
                                        }
                                        render_cell(
                                            cell,
                                            item_id,
                                            position,
                                            column,
                                            handle.clone(),
                                            cx,
                                        )
                                    })
                                    .collect()
                            })
                            .collect()
                    }),
            )
            .into_any_element()
    }
}

/// The widths the user dragged the columns to, kept while the table is on
/// screen. Keyed by the fields shown, so a view with other columns starts
/// from its own widths rather than from a list of the wrong length.
fn column_widths(
    fields: &[&ProjectField],
    window: &mut Window,
    cx: &mut App,
) -> Entity<ResizableColumnsState> {
    let mut hasher = DefaultHasher::new();
    for field in fields {
        field.id.hash(&mut hasher);
    }
    let starting: Vec<f32> = fields.iter().map(|field| starting_width(field)).collect();
    window.use_keyed_state(
        ("github-project-table-widths", hasher.finish()),
        cx,
        move |_, _| {
            let count = starting.len();
            ResizableColumnsState::new(
                count,
                starting
                    .iter()
                    .map(|width| AbsoluteLength::Pixels(px(*width)))
                    .collect(),
                vec![TableResizeBehavior::MinSize(MIN_COLUMN_REMS); count],
            )
        },
    )
}

/// A dragged column stops here, so it can never vanish under the next one.
const MIN_COLUMN_REMS: f32 = 3.;

/// The width a column starts at: the title is what a row is read by, people
/// need room for a few avatars, and the rest hold a word or a date.
fn starting_width(field: &ProjectField) -> f32 {
    match field.kind {
        ProjectFieldKind::Title => 320.,
        ProjectFieldKind::Assignees | ProjectFieldKind::Labels => 180.,
        _ => 150.,
    }
}

enum VisibleRow {
    Group {
        name: SharedString,
        count: usize,
    },
    Item {
        position: usize,
        item_id: String,
        cells: Vec<Cell>,
    },
}

/// A group's name and count in the first cell, the rest left empty.
fn render_group_heading(name: &SharedString, count: usize, columns: usize) -> Vec<AnyElement> {
    let mut cells = vec![
        h_flex()
            .gap_2()
            .child(Label::new(name.clone()).size(LabelSize::Small).truncate())
            .child(
                Label::new(count.to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element(),
    ];
    cells.extend((1..columns).map(|_| div().into_any_element()));
    cells
}

/// The rows of `range`, read from the section as it is now.
fn visible_rows(
    section: &WeakEntity<ProjectsSection>,
    lines: &[TableLine],
    range: Range<usize>,
    cx: &App,
) -> Vec<VisibleRow> {
    let Some(section) = section.upgrade() else {
        return Vec::new();
    };
    let section = section.read(cx);
    let Some(details) = section.details() else {
        return Vec::new();
    };
    let fields = table_fields(section.view(), details);
    range
        .filter_map(|position| {
            let index = match lines.get(position)? {
                TableLine::Group { name, count } => {
                    return Some(VisibleRow::Group {
                        name: reveal_hidden_characters(name).into_owned().into(),
                        count: *count,
                    });
                }
                TableLine::Item(index) => *index,
            };
            let item = section.items().get(index)?;
            let hidden = item.content == github::ProjectItemContent::Redacted;
            let cells = fields
                .iter()
                .map(|field| Cell {
                    text: reveal_hidden_characters(&cell_text(field, item))
                        .into_owned()
                        .into(),
                    display: cell_display(field, item),
                    field_id: field.id.clone(),
                    editable: !hidden
                        && matches!(
                            field_editing(field),
                            FieldEditing::Typed | FieldEditing::Choice
                        ),
                })
                .collect();
            Some(VisibleRow::Item {
                position,
                item_id: item.id.clone(),
                cells,
            })
        })
        .collect()
}

fn cell_display(field: &ProjectField, item: &ProjectV2Item) -> CellDisplay {
    match (&field.kind, value_of(item, &field.id)) {
        (ProjectFieldKind::Assignees, _) if !item.assignees.is_empty() => {
            CellDisplay::People(item_people(item))
        }
        (ProjectFieldKind::LinkedPullRequests, Some(ProjectValue::PullRequests { total, .. })) => {
            CellDisplay::Count(CardIcon::PullRequest, total.to_string())
        }
        (ProjectFieldKind::SubIssuesProgress, _) if item.sub_issues.is_some() => {
            match cell_text(field, item) {
                text if text.is_empty() => CellDisplay::Text,
                text => CellDisplay::Count(CardIcon::SubIssues, text),
            }
        }
        _ => CellDisplay::Text,
    }
}

fn render_cell(
    cell: &Cell,
    item_id: &str,
    position: usize,
    column: usize,
    handle: gpui::WeakEntity<ProjectsSection>,
    cx: &App,
) -> AnyElement {
    let cell_id = ("github-project-cell", position * 1000 + column);
    match &cell.display {
        CellDisplay::People(people) => {
            return render_people(cell_id, people, px(200.), cx)
                .unwrap_or_else(|| div().into_any_element());
        }
        CellDisplay::Count(icon, count) => {
            let (icon, color) = card_icon(*icon, count);
            return h_flex()
                .id(cell_id)
                .gap_1()
                .tooltip(Tooltip::text(cell.text.clone()))
                .child(Icon::new(icon).size(IconSize::Small).color(color))
                .child(
                    Label::new(count.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        }
        CellDisplay::Text => {}
    }
    let label = Label::new(cell.text.clone())
        .size(LabelSize::Small)
        .truncate();
    if !cell.editable {
        return label.into_any_element();
    }
    let item_id = item_id.to_string();
    let field_id = cell.field_id.clone();
    div()
        .id(cell_id)
        .debug_selector(move || format!("github-project-cell-{position}-{column}"))
        .w_full()
        .min_h_4()
        .child(label)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            let position = event.position();
            handle
                .update(cx, |section, cx| {
                    section.edit_field_at(&item_id, &field_id, Some(position), window, cx)
                })
                .ok();
        })
        .into_any_element()
}
