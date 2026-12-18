use std::sync::Arc;

use github::{
    FakeGithubBackend, GithubError, ProjectItemContent, ProjectV2, ProjectView, ProjectViewLayout,
};
use gpui::TestAppContext;

use crate::issues::issues_test_support::repository;
use crate::projects::projects_section::SharedProjectsNote;
use crate::projects::projects_section_tests::{
    PROJECT, backend, details, granted, issue, item, project, projects_tab, section,
};

/// The fixture's project with a third view: a table of the items that
/// have a status, grouped by it.
fn grouped_table() -> github::ProjectDetails {
    let mut details = details();
    details.views.push(ProjectView {
        id: "V_3".into(),
        number: 3,
        name: "Grouped".into(),
        layout: ProjectViewLayout::Table,
        filter: Some("has:status".into()),
        group_by_fields: vec!["F_status".into()],
        vertical_group_by_fields: Vec::new(),
        sort_by_fields: Vec::new(),
        visible_fields: vec!["F_title".into(), "F_status".into()],
    });
    details
}

#[gpui::test]
async fn a_table_shows_what_its_filter_lets_by_under_its_groups(cx: &mut TestAppContext) {
    let backend = Arc::new(
        FakeGithubBackend::new()
            .with_project(&repository(), project())
            .with_project_details(PROJECT, grouped_table())
            .with_project_item(PROJECT, item("PVTI_7", issue(7), Some("todo")))
            .with_project_item(
                PROJECT,
                item("PVTI_hidden", ProjectItemContent::Redacted, Some("done")),
            )
            .with_project_item(PROJECT, item("PVTI_9", issue(9), None)),
    );
    let (_workspace, view, cx) = projects_tab(backend, granted(), cx).await;
    let section = section(&view, cx);
    section.update(cx, |section, cx| section.select_view(3, cx));
    cx.run_until_parked();

    let shown = section.read_with(cx, |section, _| {
        section
            .sorted_order()
            .map(|order| {
                order
                    .iter()
                    .map(|index| section.items()[*index].id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    assert_eq!(
        shown,
        ["PVTI_7", "PVTI_hidden"],
        "the item without a status is left out"
    );

    // Todo, its issue, Done, the hidden item.
    assert!(
        cx.debug_bounds("github-project-group-0").is_some(),
        "Todo's heading"
    );
    assert!(
        cx.debug_bounds("github-project-row-1").is_some(),
        "Todo's issue"
    );
    assert!(
        cx.debug_bounds("github-project-group-2").is_some(),
        "Done's heading"
    );
    assert!(
        cx.debug_bounds("github-project-row-3").is_some(),
        "Done's item"
    );
    assert!(
        cx.debug_bounds("github-project-row-4").is_none(),
        "nothing more"
    );
    assert!(
        cx.debug_bounds("github-project-filter").is_some(),
        "the view says what it is filtered by"
    );

    section.update(cx, |section, cx| section.select_view(2, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("github-project-group-0").is_none(),
        "a view without groups draws no heading"
    );
    assert!(
        cx.debug_bounds("github-project-row-2").is_some(),
        "all three items"
    );
    assert!(cx.debug_bounds("github-project-filter").is_none());
}

#[gpui::test]
async fn the_accounts_own_projects_come_after_the_linked_ones(cx: &mut TestAppContext) {
    let backend = Arc::new(
        backend()
            .with_viewer_project(own_project())
            // Linked to the repository and the account's too: listed once.
            .with_viewer_project(project()),
    );
    let (_workspace, view, cx) = projects_tab(backend, granted(), cx).await;
    let section = section(&view, cx);
    let (ids, linked, picked) = section.read_with(cx, |section, _| {
        (
            section
                .projects()
                .iter()
                .map(|project| project.id.clone())
                .collect::<Vec<_>>(),
            section.linked_project_count(),
            section.selected_project().map(|project| project.id.clone()),
        )
    });
    assert_eq!(ids, [PROJECT, "PVT_own"]);
    assert_eq!(linked, 1);
    assert_eq!(
        picked.as_deref(),
        Some(PROJECT),
        "the repository's comes first"
    );
}

fn own_project() -> ProjectV2 {
    ProjectV2 {
        id: "PVT_own".into(),
        number: 3,
        title: "Team planning".into(),
        url: "https://github.com/users/octocat/projects/3".into(),
        closed: false,
    }
}

#[gpui::test]
async fn a_failed_read_of_the_accounts_projects_keeps_the_one_open(cx: &mut TestAppContext) {
    let backend = Arc::new(
        backend()
            .with_viewer_project(own_project())
            .with_project_details("PVT_own", details()),
    );
    let (_workspace, view, cx) = projects_tab(backend.clone(), granted(), cx).await;
    let section = section(&view, cx);
    section.update(cx, |section, cx| {
        section.select_project("PVT_own".into(), cx)
    });
    cx.run_until_parked();

    backend.set_viewer_projects_failure(Some(GithubError::Network {
        message: "offline".into(),
    }));
    section.update(cx, |section, cx| section.reload(cx));
    cx.run_until_parked();
    let (ids, picked) = section.read_with(cx, |section, _| {
        (
            section
                .projects()
                .iter()
                .map(|project| project.id.clone())
                .collect::<Vec<_>>(),
            section.selected_project().map(|project| project.id.clone()),
        )
    });
    assert_eq!(
        ids,
        [PROJECT, "PVT_own"],
        "the account's projects stay listed"
    );
    assert_eq!(
        picked.as_deref(),
        Some("PVT_own"),
        "and the open one stays open"
    );
}

fn numbered_own_project(number: u64) -> ProjectV2 {
    ProjectV2 {
        id: format!("PVT_own_{number}"),
        number,
        title: format!("Own {number}"),
        ..own_project()
    }
}

#[gpui::test]
async fn the_accounts_own_projects_are_read_past_the_first_page(cx: &mut TestAppContext) {
    let mut fake = backend().with_page_size(2);
    for number in 1..=5 {
        fake = fake.with_viewer_project(numbered_own_project(number));
    }
    let (_workspace, view, cx) = projects_tab(Arc::new(fake), granted(), cx).await;
    let section = section(&view, cx);
    let listed = section.read_with(cx, |section, _| section.projects().len());
    assert_eq!(
        listed, 6,
        "the repository's project and all five of the account's"
    );
}

#[gpui::test]
async fn a_truncated_shared_list_says_so(cx: &mut TestAppContext) {
    let fake = backend()
        .with_shared_project(own_project())
        .with_shared_projects_truncated();
    let (_workspace, view, cx) = projects_tab(Arc::new(fake), granted(), cx).await;
    let section = section(&view, cx);
    let (count, note) = section.read_with(cx, |section, _| {
        (section.projects().len(), section.shared_note())
    });
    assert_eq!(count, 2);
    assert_eq!(note, Some(SharedProjectsNote::More));
}

#[gpui::test]
async fn a_failed_shared_read_leaves_the_own_projects_and_says_so(cx: &mut TestAppContext) {
    let fake = Arc::new(backend().with_viewer_project(own_project()));
    fake.set_shared_projects_failure(Some(GithubError::Network {
        message: "offline".into(),
    }));
    let (_workspace, view, cx) = projects_tab(fake, granted(), cx).await;
    let section = section(&view, cx);
    let (ids, note) = section.read_with(cx, |section, _| {
        (
            section
                .projects()
                .iter()
                .map(|project| project.id.clone())
                .collect::<Vec<_>>(),
            section.shared_note(),
        )
    });
    assert_eq!(ids, [PROJECT, "PVT_own"]);
    assert_eq!(note, Some(SharedProjectsNote::Unreadable));
}

#[gpui::test]
async fn without_linked_projects_none_is_opened(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeGithubBackend::new().with_viewer_project(own_project()));
    let (_workspace, view, cx) = projects_tab(backend, granted(), cx).await;
    let section = section(&view, cx);
    let (count, picked) = section.read_with(cx, |section, _| {
        (
            section.projects().len(),
            section.selected_project().map(|project| project.id.clone()),
        )
    });
    assert_eq!(count, 1, "the account's project is offered");
    assert_eq!(
        picked, None,
        "but not opened for a repository it is not linked to"
    );
}

#[gpui::test]
async fn the_next_day_filters_again(cx: &mut TestAppContext) {
    let backend = Arc::new(backend());
    let (_workspace, view, cx) = projects_tab(backend, granted(), cx).await;
    let section = section(&view, cx);
    let builds = |cx: &mut gpui::VisualTestContext| {
        section.read_with(cx, |section, _| {
            section.sorted_order();
            section.layout.builds.get()
        })
    };
    let before = builds(cx);
    assert_eq!(builds(cx), before, "kept while the day is the same");
    section.read_with(cx, |section, _| {
        let yesterday = section.filter_scope().today.previous_day().expect("a day");
        section.forget_another_days_layout(yesterday);
    });
    assert!(builds(cx) > before, "worked out again for today");
}
