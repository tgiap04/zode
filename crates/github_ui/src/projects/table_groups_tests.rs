use github::{ProjectFieldValue, ProjectValue, ProjectViewLayout};

use crate::projects::project_layout_tests::{details, issue, select, view};
use crate::projects::table_groups::{TableLine, table_lines};

fn group(name: &str, count: usize) -> TableLine {
    TableLine::Group {
        name: name.into(),
        count,
    }
}

#[test]
fn without_a_group_by_field_the_rows_stay_as_they_are() {
    let items = [issue(1, vec![]), issue(2, vec![])];
    let view = view(ProjectViewLayout::Table);
    assert_eq!(
        table_lines(Some(&view), &details(), &items, &[1, 0]),
        [TableLine::Item(1), TableLine::Item(0)]
    );
}

#[test]
fn a_select_groups_under_every_option_with_empty_values_first() {
    let items = [
        issue(1, vec![select("F_status", "done")]),
        issue(2, vec![]),
        issue(3, vec![select("F_status", "todo")]),
        issue(4, vec![select("F_status", "done")]),
    ];
    let mut view = view(ProjectViewLayout::Table);
    view.group_by_fields = vec!["F_status".into()];
    assert_eq!(
        table_lines(Some(&view), &details(), &items, &[0, 1, 2, 3]),
        [
            group("No Status", 1),
            TableLine::Item(1),
            group("Todo", 1),
            TableLine::Item(2),
            group("Doing", 0),
            group("Done", 2),
            TableLine::Item(0),
            TableLine::Item(3),
        ],
        "an empty option keeps its heading, rows keep the view's order"
    );

    let all_set = [issue(1, vec![select("F_status", "todo")])];
    assert_eq!(
        table_lines(Some(&view), &details(), &all_set, &[0])[0],
        group("Todo", 1),
        "no \"No Status\" heading when every item has a status"
    );
}

#[test]
fn other_fields_group_by_value_in_order_of_name() {
    let points = |number: u64, points: f64| {
        issue(
            number,
            vec![ProjectFieldValue {
                field_id: "F_points".into(),
                value: ProjectValue::Number(points),
            }],
        )
    };
    let items = [points(1, 5.), points(2, 3.), points(3, 5.)];
    let mut view = view(ProjectViewLayout::Table);
    view.group_by_fields = vec!["F_points".into()];
    assert_eq!(
        table_lines(Some(&view), &details(), &items, &[0, 1, 2]),
        [
            group("3", 1),
            TableLine::Item(1),
            group("5", 2),
            TableLine::Item(0),
            TableLine::Item(2),
        ]
    );
}

#[test]
fn a_finished_iteration_is_a_group_only_while_it_holds_items() {
    let sprint = |number: u64, id: &str, title: &str| {
        issue(
            number,
            vec![ProjectFieldValue {
                field_id: "F_sprint".into(),
                value: ProjectValue::Iteration {
                    iteration_id: id.into(),
                    title: title.into(),
                    start_date: String::new(),
                },
            }],
        )
    };
    let mut view = view(ProjectViewLayout::Table);
    view.group_by_fields = vec!["F_sprint".into()];
    assert_eq!(
        table_lines(
            Some(&view),
            &details(),
            &[sprint(1, "s2", "Sprint 2")],
            &[0]
        ),
        [group("Sprint 2", 1), TableLine::Item(0)]
    );
    assert_eq!(
        table_lines(
            Some(&view),
            &details(),
            &[sprint(1, "s1", "Sprint 1")],
            &[0]
        ),
        [
            group("Sprint 2", 0),
            group("Sprint 1", 1),
            TableLine::Item(0)
        ]
    );
}

#[test]
fn numbers_group_by_size_and_a_deleted_option_by_no_value() {
    let points = |number: u64, points: f64| {
        issue(
            number,
            vec![ProjectFieldValue {
                field_id: "F_points".into(),
                value: ProjectValue::Number(points),
            }],
        )
    };
    let mut view = view(ProjectViewLayout::Table);
    view.group_by_fields = vec!["F_points".into()];
    let lines = table_lines(
        Some(&view),
        &details(),
        &[points(1, 10.), points(2, 9.)],
        &[0, 1],
    );
    assert_eq!(
        lines,
        [
            group("9", 1),
            TableLine::Item(1),
            group("10", 1),
            TableLine::Item(0)
        ]
    );

    view.group_by_fields = vec!["F_status".into()];
    let lines = table_lines(
        Some(&view),
        &details(),
        &[issue(1, vec![select("F_status", "gone")])],
        &[0],
    );
    assert_eq!(lines[..2], [group("No Status", 1), TableLine::Item(0)]);
}
