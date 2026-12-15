//! The GitHub view drawn as narrow as a side panel, with the long strings real
//! repositories have. Each test measures what the user has to be able to read.

use std::sync::Arc;

use github::{
    ChecksState, FakeGithubBackend, GithubBackend, Label, OAuthScopes, ReviewDecision, fake_issue,
    fake_pull_request,
};
use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext, px, size};

use crate::github_view::GithubSection;
use crate::issues::IssueList;
use crate::issues::issues_test_support::{context, init, repository, signed_in_github_tab};
use crate::pull_requests::PullRequestList;

const PANEL_WIDTH: f32 = 360.;
const LONG_TITLE: &str =
    "Crash when the language server restarts while a very long diagnostic is shown";

fn long_label(name: &str) -> Label {
    Label {
        name: name.to_string(),
        color: "d73a4a".to_string(),
        description: None,
    }
}

/// The frame that measures the width must ask for the one laid out by it.
fn draw_at(width: f32, cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(width), px(700.)));
    // No refresh of our own: the frame the resize draws measures the width
    // and has to ask for the frame laid out by it.
    cx.run_until_parked();
}

fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// The title has room to be read, the row's cells sit side by side without
/// covering each other, and the last one ends inside the row, where the well
/// would otherwise cut it off.
fn assert_readable_inside(
    cells: &[(&str, Bounds<Pixels>)],
    row: Bounds<Pixels>,
    window_width: f32,
) {
    let (_, title) = cells[0];
    assert!(
        title.size.width >= px(120.),
        "the title has {title:?} in a {window_width}px panel"
    );
    for pair in cells.windows(2) {
        let ((left_name, left), (right_name, right)) = (pair[0], pair[1]);
        assert!(
            left.right() <= right.left() + px(0.5),
            "{left_name} {left:?} runs into {right_name} {right:?} in a {window_width}px panel"
        );
    }
    let (last_name, last) = cells[cells.len() - 1];
    assert!(
        last.right() <= row.right() + px(0.5) && row.right() <= px(window_width) + px(0.5),
        "{last_name} {last:?} runs past its row {row:?} in a {window_width}px panel"
    );
}

#[gpui::test]
async fn an_issue_row_keeps_its_title_in_a_side_panel(cx: &mut TestAppContext) {
    init(cx);
    let mut issue = fake_issue(1, LONG_TITLE);
    issue.labels = vec![
        long_label("area/language-server-protocol"),
        long_label("priority/needs-triage-this-week"),
        long_label("bug"),
    ];
    issue.assignees = vec![
        "a-rather-long-github-login".to_string(),
        "hubot".to_string(),
    ];
    issue.comment_count = 12;
    issue.author = Some("another-quite-long-login".to_string());
    issue.issue_type = Some("Bug".to_string());
    let backend: Arc<dyn GithubBackend> =
        Arc::new(FakeGithubBackend::new().with_issue(&repository(), issue));
    let (_list, cx) = cx.add_window_view(|_window, cx| {
        let mut list = IssueList::new(context(backend));
        list.reload(cx);
        list
    });
    cx.run_until_parked();
    draw_at(PANEL_WIDTH, cx);

    let cells = [
        ("title", bounds("github-issue-title-0", cx)),
        ("date", bounds("github-issue-date-0", cx)),
    ];
    assert_readable_inside(&cells, bounds("github-issue-row-0", cx), PANEL_WIDTH);
}

#[gpui::test]
async fn a_pull_request_row_keeps_its_title_in_a_side_panel(cx: &mut TestAppContext) {
    init(cx);
    let mut pull_request = fake_pull_request(7, LONG_TITLE);
    pull_request.head_ref_name = "feature/a-very-long-branch-name-without-any-spaces".to_string();
    pull_request.checks = Some(ChecksState::Running);
    pull_request.review_decision = Some(ReviewDecision::ChangesRequested);
    pull_request.author = Some("another-quite-long-login".to_string());
    let backend: Arc<dyn GithubBackend> =
        Arc::new(FakeGithubBackend::new().with_pull_request(&repository(), pull_request));
    let (_list, cx) = cx.add_window_view(|_window, cx| {
        let mut list = PullRequestList::new(context(backend));
        list.reload(cx);
        list
    });
    cx.run_until_parked();
    draw_at(PANEL_WIDTH, cx);

    let cells = [
        ("title", bounds("github-pr-title-7", cx)),
        ("state", bounds("github-pr-state-7", cx)),
        ("date", bounds("github-pr-date-7", cx)),
    ];
    assert_readable_inside(&cells, bounds("github-pr-row-7", cx), PANEL_WIDTH);
}

/// Inside the window, with a few pixels to spare for rounding.
fn assert_inside(selector: &'static str, window_width: f32, cx: &mut VisualTestContext) {
    let element = bounds(selector, cx);
    assert!(
        element.right() <= px(window_width) + px(0.5) && element.left() >= px(0.),
        "{selector} {element:?} runs past a {window_width}px panel"
    );
}

#[gpui::test]
async fn the_header_and_tabs_fit_a_side_panel(cx: &mut TestAppContext) {
    let backend: Arc<dyn GithubBackend> = Arc::new(FakeGithubBackend::new());
    let (_workspace, _view, cx) = signed_in_github_tab(
        backend,
        OAuthScopes::Granted(vec!["repo".to_string()]),
        GithubSection::PullRequests,
        cx,
    )
    .await;
    draw_at(PANEL_WIDTH, cx);

    for selector in [
        "github-header",
        "github-reload",
        "github-tab-row",
        "github-new-button",
    ] {
        assert_inside(selector, PANEL_WIDTH, cx);
    }
}

#[gpui::test]
async fn a_long_label_is_cut_short_in_its_chip(cx: &mut TestAppContext) {
    init(cx);
    let mut issue = fake_issue(1, "Short");
    issue.labels = vec![long_label(
        "a label someone wrote as a whole sentence about what the issue is about",
    )];
    let backend: Arc<dyn GithubBackend> =
        Arc::new(FakeGithubBackend::new().with_issue(&repository(), issue));
    let (_list, cx) = cx.add_window_view(|_window, cx| {
        let mut list = IssueList::new(context(backend));
        list.reload(cx);
        list
    });
    cx.run_until_parked();
    draw_at(1200., cx);

    let chip = bounds("github-label-chip", cx);
    assert!(chip.size.width <= px(180.5), "the chip is capped: {chip:?}");
}

#[gpui::test]
async fn the_selection_bar_fits_a_side_panel(cx: &mut TestAppContext) {
    init(cx);
    let backend: Arc<dyn GithubBackend> =
        Arc::new(FakeGithubBackend::new().with_issue(&repository(), fake_issue(1, LONG_TITLE)));
    let (list, cx) = cx.add_window_view(|_window, cx| {
        let mut list = IssueList::new(context(backend));
        list.reload(cx);
        list
    });
    cx.run_until_parked();
    list.update(cx, |list, cx| list.toggle_selected(1, cx));
    // The narrowest a docked panel goes.
    let width = 280.;
    draw_at(width, cx);

    assert_inside("github-issues-selection-bar", width, cx);
    assert_inside("github-issues-clear-selection-button", width, cx);
}

#[gpui::test]
async fn a_long_repository_name_fits_a_side_panel(cx: &mut TestAppContext) {
    let backend: Arc<dyn GithubBackend> = Arc::new(FakeGithubBackend::new());
    let (_workspace, view, cx) = signed_in_github_tab(
        backend,
        OAuthScopes::Granted(vec!["repo".to_string()]),
        GithubSection::Issues,
        cx,
    )
    .await;
    view.update(cx, |view, cx| {
        view.repositories = vec![github::DetectedRepository {
            repository: github::RepositoryId::new(
                "an-organization-with-a-long-name",
                "a-repository-whose-name-goes-on-and-on",
            )
            .expect("a valid repository"),
            remote: github::RemoteName::Origin,
        }];
        cx.notify();
    });
    draw_at(PANEL_WIDTH, cx);

    assert_inside("github-repository-0", PANEL_WIDTH, cx);
}
