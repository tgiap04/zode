use github::{
    Label, ProjectField, ProjectFieldKind, ProjectFieldValue, ProjectItemContent, ProjectItemInfo,
    ProjectItemState, ProjectV2Item, ProjectValue,
};
use time::macros::date;

use crate::projects::project_filter::{FilterScope, ViewFilter, filtered, local_day};
use crate::projects::project_layout_tests::{details, hidden, issue, select};

fn scope() -> FilterScope {
    FilterScope {
        login: "octocat".into(),
        today: date!(2026 - 11 - 20),
        offset: time::UtcOffset::UTC,
    }
}

/// The fixture's project, with a text field, a date field and the
/// built-in Created field besides.
fn project() -> github::ProjectDetails {
    let mut details = details();
    details.fields.extend([
        ProjectField {
            id: "F_notes".into(),
            name: "Notes".into(),
            kind: ProjectFieldKind::Text,
        },
        ProjectField {
            id: "F_due".into(),
            name: "Due date".into(),
            kind: ProjectFieldKind::Date,
        },
        ProjectField {
            id: "F_created".into(),
            name: "Created".into(),
            kind: ProjectFieldKind::Created,
        },
    ]);
    details
}

fn value(field_id: &str, value: ProjectValue) -> ProjectFieldValue {
    ProjectFieldValue {
        field_id: field_id.into(),
        value,
    }
}

/// Which of `items` (by number, 1-based) the filter lets by.
fn shown(filter: &str, items: &[ProjectV2Item]) -> Vec<usize> {
    filtered(
        Some(filter),
        &project(),
        items,
        (0..items.len()).collect(),
        &scope(),
    )
    .into_iter()
    .map(|index| index + 1)
    .collect()
}

#[test]
fn a_select_matches_by_name_and_commas_mean_either() {
    let items = [
        issue(1, vec![select("F_status", "todo")]),
        issue(2, vec![select("F_status", "doing")]),
        issue(3, vec![]),
    ];
    assert_eq!(shown("status:Todo", &items), [1]);
    assert_eq!(shown("STATUS:todo,Doing", &items), [1, 2]);
    assert_eq!(shown("-status:Todo", &items), [2, 3]);
    assert_eq!(shown("no:status", &items), [3]);
    assert_eq!(shown("has:status", &items), [1, 2]);
    assert_eq!(shown("-no:status", &items), [1, 2]);
}

#[test]
fn quoted_values_and_names_with_spaces() {
    let in_review = |number: u64| {
        issue(
            number,
            vec![value(
                "F_status",
                ProjectValue::SingleSelect {
                    option_id: "doing".into(),
                    name: "In review".into(),
                },
            )],
        )
    };
    let items = [in_review(1), issue(2, vec![select("F_status", "todo")])];
    assert_eq!(shown(r#"status:"In review""#, &items), [1]);
    assert_eq!(shown(r#"-status:"in review""#, &items), [2]);

    let due = |number: u64| {
        issue(
            number,
            vec![value("F_due", ProjectValue::Date("2026-11-01".into()))],
        )
    };
    assert_eq!(
        shown(r#"due-date:2026-11-01 "issue 2""#, &[due(1), due(2)]),
        [2],
        "a field named with a space is written with a hyphen, quoted words look in the title"
    );
}

#[test]
fn people_labels_and_me() {
    let mut mine = issue(1, vec![]);
    mine.assignees = vec!["octocat".into()];
    mine.labels = vec![Label {
        name: "bug".into(),
        color: String::new(),
        description: None,
    }];
    let mut theirs = issue(2, vec![]);
    theirs.assignees = vec!["hubot".into()];
    let items = [mine, theirs, issue(3, vec![])];
    assert_eq!(shown("assignee:@me", &items), [1]);
    assert_eq!(shown("assignee:HUBOT", &items), [2]);
    assert_eq!(shown("no:assignee", &items), [3]);
    assert_eq!(shown("label:bug", &items), [1]);
    assert_eq!(shown("-label:bug", &items), [2, 3]);
}

#[test]
fn numbers_and_dates_compare() {
    let points = |number: u64, points: f64| {
        issue(
            number,
            vec![value("F_points", ProjectValue::Number(points))],
        )
    };
    let items = [
        points(1, 1.),
        points(2, 3.),
        points(3, 8.),
        issue(4, vec![]),
    ];
    assert_eq!(shown("points:3", &items), [2]);
    assert_eq!(shown("points:>3", &items), [3]);
    assert_eq!(shown("points:>=3", &items), [2, 3]);
    assert_eq!(shown("points:<3", &items), [1]);
    assert_eq!(shown("points:1..3", &items), [1, 2]);
    assert_eq!(shown("points:*..3", &items), [1, 2]);

    let due = |number: u64, day: &str| {
        issue(number, vec![value("F_due", ProjectValue::Date(day.into()))])
    };
    let items = [
        due(1, "2026-11-10"),
        due(2, "2026-11-20"),
        due(3, "2026-12-01"),
    ];
    assert_eq!(shown("due-date:@today", &items), [2]);
    assert_eq!(shown("due-date:<@today", &items), [1]);
    assert_eq!(shown("due-date:>=@today-10d", &items), [1, 2, 3]);
    assert_eq!(shown("due-date:>@today+1w", &items), [3]);
    assert_eq!(shown("due-date:2026-11-01..2026-11-15", &items), [1]);
}

#[test]
fn times_of_the_issue_compare_by_day() {
    let created = |number: u64, time: &str| {
        let mut item = issue(number, vec![]);
        item.info.created_at = Some(time.into());
        item
    };
    let items = [
        created(1, "2026-11-01T09:00:00Z"),
        created(2, "2026-11-19T23:00:00Z"),
    ];
    assert_eq!(shown("created:>=@today-7d", &items), [2]);
    assert_eq!(shown("created:<2026-11-02", &items), [1]);
}

#[test]
fn iterations_by_name_and_relative_to_today() {
    let sprint = |number: u64, id: &str, title: &str| {
        issue(
            number,
            vec![value(
                "F_sprint",
                ProjectValue::Iteration {
                    iteration_id: id.into(),
                    title: title.into(),
                    start_date: String::new(),
                },
            )],
        )
    };
    let items = [sprint(1, "s1", "Sprint 1"), sprint(2, "s2", "Sprint 2")];
    assert_eq!(shown(r#"sprint:"Sprint 1""#, &items), [1]);
    // Sprint 2 began on 2026-11-16, before the 20th.
    assert_eq!(shown("sprint:@current", &items), [2]);
    assert_eq!(shown("sprint:@previous", &items), [1]);
    assert_eq!(shown("sprint:@next", &items), Vec::<usize>::new());
}

#[test]
fn kinds_and_states() {
    let mut open = issue(1, vec![]);
    open.state = Some(ProjectItemState::Open);
    let mut closed = issue(2, vec![]);
    closed.state = Some(ProjectItemState::NotPlanned);
    let mut merged = issue(3, vec![]);
    merged.content = ProjectItemContent::PullRequest {
        number: 3,
        title: "PR".into(),
        repository: "octo/repo".into(),
    };
    merged.state = Some(ProjectItemState::Merged);
    let mut draft = issue(4, vec![]);
    draft.content = ProjectItemContent::DraftIssue {
        title: "Idea".into(),
    };
    let items = [open, closed, merged, draft];
    assert_eq!(shown("is:open", &items), [1, 4]);
    assert_eq!(shown("is:closed", &items), [2]);
    assert_eq!(shown("is:merged", &items), [3]);
    assert_eq!(shown("is:pr", &items), [3]);
    assert_eq!(shown("is:issue", &items), [1, 2]);
    assert_eq!(shown("is:draft", &items), [4]);
    assert_eq!(
        shown("-is:closed is:issue", &items),
        [1],
        "terms all have to hold"
    );
}

#[test]
fn the_issues_own_fields() {
    let mut first = issue(1, vec![]);
    first.info = ProjectItemInfo {
        reviewers: vec!["hubot".into()],
        parent: Some(("octo/repo#9".into(), "Epic".into())),
        issue_type: Some("Bug".into()),
        ..Default::default()
    };
    let mut second = issue(2, vec![]);
    second.content = ProjectItemContent::Issue {
        number: 2,
        title: "Elsewhere".into(),
        repository: "octo/other".into(),
    };
    let items = [first, second];
    assert_eq!(shown("reviewers:hubot", &items), [1]);
    assert_eq!(shown("parent-issue:octo/repo#9", &items), [1]);
    assert_eq!(shown("type:bug", &items), [1]);
    assert_eq!(shown("repo:octo/other", &items), [2]);
    assert_eq!(shown("no:type", &items), [2]);
}

#[test]
fn words_look_in_the_title_and_text_fields_hold_words() {
    let mut item = issue(
        1,
        vec![value(
            "F_notes",
            ProjectValue::Text("Blocked on API".into()),
        )],
    );
    item.content = ProjectItemContent::Issue {
        number: 1,
        title: "Fix login".into(),
        repository: "octo/repo".into(),
    };
    let items = [item, issue(2, vec![])];
    assert_eq!(shown("login", &items), [1]);
    assert_eq!(shown("-login", &items), [2]);
    assert_eq!(shown("notes:api", &items), [1]);
}

#[test]
fn what_cannot_be_applied_lets_everything_by_and_is_named() {
    let items = [issue(1, vec![select("F_status", "todo")]), issue(2, vec![])];
    let filter = ViewFilter::parse("milestone-due:soon status:Todo", &project());
    assert_eq!(filter.ignored, ["milestone-due:soon"]);
    assert_eq!(shown("milestone-due:soon status:Todo", &items), [1]);
    assert_eq!(shown("", &items), [1, 2], "an empty filter lets all by");
}

#[test]
fn a_hidden_item_is_never_filtered_out() {
    let items = [issue(1, vec![select("F_status", "todo")]), hidden(vec![])];
    assert_eq!(shown("status:Done", &items), [2]);
    assert_eq!(shown("assignee:@me", &items), [2]);
}

#[test]
fn odd_offsets_after_today_are_no_day_rather_than_a_crash() {
    let items = [issue(
        1,
        vec![value("F_due", ProjectValue::Date("2026-11-20".into()))],
    )];
    for filter in [
        "due-date:<@todayé",
        "due-date:>@today+99999999999999999y",
        "due-date:>@today+1000000000000000d",
        "due-date:>@today-",
        "due-date:>@today+d",
        "due-date:>@today*3d",
        "due-date:@today--9223372036854775808d",
        "due-date:@today--9223372036854775807m",
        "due-date:@today--9223372036854775807w",
        "due-date:<@today--5d",
    ] {
        assert_eq!(
            ViewFilter::parse(filter, &project()).ignored.len(),
            1,
            "{filter}"
        );
        assert_eq!(shown(filter, &items), [1], "{filter} hides nothing");
    }
}

#[test]
fn months_and_years_move_by_the_calendar() {
    let due = |number: u64, day: &str| {
        issue(number, vec![value("F_due", ProjectValue::Date(day.into()))])
    };
    let items = [
        due(1, "2026-10-20"),
        due(2, "2025-11-20"),
        due(3, "2026-10-21"),
    ];
    assert_eq!(shown("due-date:@today-1m", &items), [1]);
    assert_eq!(shown("due-date:@today-1y", &items), [2]);
}

#[test]
fn a_completed_iteration_is_never_current() {
    let mut details = project();
    if let Some(field) = details
        .fields
        .iter_mut()
        .find(|field| field.id == "F_sprint")
        && let ProjectFieldKind::Iteration(iterations) = &mut field.kind
    {
        for iteration in iterations.iter_mut() {
            iteration.completed = true;
        }
    }
    let item = issue(
        1,
        vec![value(
            "F_sprint",
            ProjectValue::Iteration {
                iteration_id: "s2".into(),
                title: "Sprint 2".into(),
                start_date: String::new(),
            },
        )],
    );
    let matches =
        |filter: &str| ViewFilter::parse(filter, &details).matches(&details, &item, &scope());
    assert!(!matches("sprint:@current"), "Sprint 2 has ended");
    assert!(
        matches("sprint:@previous"),
        "and is the last one before today"
    );
}

#[test]
fn what_this_app_cannot_apply_is_named_and_hides_nothing() {
    let items = [issue(1, vec![select("F_status", "todo")]), issue(2, vec![])];
    for filter in [
        "-is:archived",
        "status:",
        "label:,",
        "sprint:<@current",
        "sprint:@current+1",
        "-no:status,priority",
        r#"status:"Todo"#,
        "points:abc",
        "due-date:>@today*2",
        "due-date:2024-05-011",
    ] {
        let parsed = ViewFilter::parse(filter, &project());
        assert_eq!(parsed.ignored.len(), 1, "{filter} is named");
        assert_eq!(shown(filter, &items), [1, 2], "{filter} hides nothing");
    }
}

#[test]
fn an_unknown_state_is_not_ruled_out_either_way() {
    let unknown = issue(1, vec![]);
    let items = [unknown];
    assert_eq!(shown("is:closed", &items), [1]);
    assert_eq!(shown("-is:closed", &items), [1]);
}

#[test]
fn a_pull_request_of_unknown_state_is_not_ruled_out_as_a_draft() {
    let mut unknown = issue(1, vec![]);
    unknown.content = ProjectItemContent::PullRequest {
        number: 1,
        title: "PR".into(),
        repository: "octo/repo".into(),
    };
    let mut ready = unknown.clone();
    ready.id = "PVTI_2".into();
    ready.content = ProjectItemContent::PullRequest {
        number: 2,
        title: "PR".into(),
        repository: "octo/repo".into(),
    };
    ready.state = Some(ProjectItemState::Open);
    let plain_issue = issue(3, vec![]);
    let items = [unknown, ready, plain_issue];
    assert_eq!(
        shown("is:draft", &items),
        [1],
        "unknown stays; known not draft goes; an issue is never one"
    );
    assert_eq!(shown("-is:draft", &items), [1, 2, 3]);
}

#[test]
fn the_scope_reads_the_local_offset_where_time_refuses_to() {
    // Tests run on several threads, where `time` gives no offset on Unix.
    let expected = chrono::Local::now().offset().local_minus_utc();
    assert_eq!(
        FilterScope::now("octocat".into()).offset.whole_seconds(),
        expected
    );
}

#[test]
fn quotes_keep_colons_and_commas() {
    let mut item = issue(1, vec![]);
    item.content = ProjectItemContent::Issue {
        number: 1,
        title: "fix: crash on start".into(),
        repository: "octo/repo".into(),
    };
    let blocked = issue(
        2,
        vec![value(
            "F_status",
            ProjectValue::SingleSelect {
                option_id: "doing".into(),
                name: "Blocked, waiting".into(),
            },
        )],
    );
    let items = [item, blocked];
    assert_eq!(shown(r#""fix: crash""#, &items), [1]);
    assert_eq!(shown(r#"status:"Blocked, waiting""#, &items), [2]);
    assert_eq!(
        shown(r#""status":"Blocked, waiting""#, &items),
        [2],
        "a quoted name too"
    );
}

#[test]
fn a_field_of_the_projects_own_wins_over_githubs() {
    let mut details = project();
    details.fields.push(ProjectField {
        id: "F_type".into(),
        name: "Type".into(),
        kind: ProjectFieldKind::Text,
    });
    let item = issue(1, vec![value("F_type", ProjectValue::Text("Bug".into()))]);
    assert!(ViewFilter::parse("type:bug", &details).matches(&details, &item, &scope()));
}

#[test]
fn a_time_is_read_on_the_users_day() {
    let mut item = issue(1, vec![]);
    item.info.created_at = Some("2026-11-19T23:30:00Z".into());
    let details = project();
    let east = FilterScope {
        offset: time::UtcOffset::from_hms(7, 0, 0).expect("an offset"),
        ..scope()
    };
    assert!(ViewFilter::parse("created:2026-11-20", &details).matches(&details, &item, &east));
    assert!(ViewFilter::parse("created:2026-11-19", &details).matches(&details, &item, &scope()));
}

#[test]
fn an_empty_quote_is_no_term_and_title_looks_for_words() {
    let items = [issue(1, vec![]), issue(2, vec![])];
    assert_eq!(shown(r#"-"""#, &items), [1, 2]);
    assert_eq!(
        shown("title:sue", &items),
        [1, 2],
        "a title holds the words anywhere"
    );
    assert_eq!(shown("title:\"sue 2\"", &items), [2]);
    let mut mine = issue(3, vec![]);
    mine.assignees = vec!["octocat".into()];
    assert_eq!(shown("assignee:@Me", &[mine]), [1]);
}

#[test]
fn a_time_outside_the_calendar_is_no_day() {
    let offset = time::UtcOffset::from_hms(5, 0, 0).expect("an offset");
    // Whether year 10000 exists depends on the `large-dates` feature, which a
    // whole-workspace build turns on: either there is no day, or it is the right one.
    let day = local_day("9999-12-31T23:59:59Z", offset).map(|day| (day.year(), day.ordinal()));
    assert!(
        matches!(day, None | Some((10000, 1))),
        "unexpected day {day:?}"
    );
}
