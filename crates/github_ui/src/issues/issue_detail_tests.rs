use std::sync::Arc;

use github::{
    Comment, FakeGithubBackend, GithubBackend, IssueState, RepositoryId, StateReason, fake_issue,
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use workspace::Workspace;

use crate::detail_ui::Tone;
use crate::github_view::DetailKey;
use crate::github_view_session::test_session;
use crate::issues::issue_detail_render::{comment_badges, issue_tone, opened_summary};
use crate::issues::issues_test_support::{detail_tabs, init, repository, workspace_window};
use crate::issues::{IssueDetailView, open_issue_detail};

fn comment(id: u64) -> Comment {
    Comment {
        id,
        node_id: format!("IC_{id}"),
        author: Some("hubot".to_string()),
        author_avatar_url: None,
        author_is_bot: false,
        body: format!("comment {id}"),
        html_url: format!("https://github.com/octo/repo/issues/1#issuecomment-{id}"),
        created_at: "2026-11-01T00:00:00Z".to_string(),
        updated_at: "2026-11-01T00:00:00Z".to_string(),
    }
}

fn open(
    workspace: &Entity<Workspace>,
    backend: Arc<dyn GithubBackend>,
    key: DetailKey,
    cx: &mut VisualTestContext,
) -> Entity<IssueDetailView> {
    let view = workspace.update_in(cx, |workspace, window, cx| {
        open_issue_detail(workspace, backend, test_session(), key, window, cx)
    });
    cx.run_until_parked();
    view
}

fn key(number: u64) -> DetailKey {
    DetailKey {
        repository: repository(),
        number,
    }
}

/// In a side panel the comment box's tools and buttons stay inside it.
#[gpui::test]
async fn the_comment_box_fits_a_side_panel(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let backend: Arc<dyn GithubBackend> =
        Arc::new(FakeGithubBackend::new().with_issue(&repository(), fake_issue(1, "Here")));
    open(&workspace, backend, key(1), cx);
    cx.simulate_resize(gpui::size(gpui::px(360.), gpui::px(900.)));
    // No refresh of our own: the frame the resize draws measures the width
    // and has to ask for the frame laid out by it.
    cx.run_until_parked();

    for selector in [
        "github-composer-buttons",
        "github-composer-toolbar",
        "github-composer-format-buttons",
    ] {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        assert!(
            bounds.right() <= gpui::px(360.5),
            "{selector} {bounds:?} runs past a 360px panel"
        );
    }
}

#[gpui::test]
async fn one_tab_per_repository_and_number(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let other = RepositoryId::new("octo", "other").expect("valid");
    let backend: Arc<dyn GithubBackend> = Arc::new(
        FakeGithubBackend::new()
            .with_issue(&repository(), fake_issue(1, "Here"))
            .with_issue(&other, fake_issue(1, "There")),
    );
    let first = open(&workspace, backend.clone(), key(1), cx);
    let again = open(&workspace, backend.clone(), key(1), cx);
    assert_eq!(first.entity_id(), again.entity_id());
    let elsewhere = DetailKey {
        repository: other,
        number: 1,
    };
    open(&workspace, backend, elsewhere, cx);
    assert_eq!(detail_tabs(&workspace, cx).len(), 2);
    first.read_with(cx, |view, _| {
        assert_eq!(view.issue().map(|issue| issue.title.as_str()), Some("Here"));
    });
}

#[gpui::test]
async fn a_long_body_is_shown_whole(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let body = (1..=200)
        .map(|line| format!("Paragraph {line}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let issue = github::Issue {
        body: Some(body),
        ..fake_issue(1, "Long")
    };
    let backend: Arc<dyn GithubBackend> =
        Arc::new(FakeGithubBackend::new().with_issue(&repository(), issue));
    open(&workspace, backend, key(1), cx);
    cx.run_until_parked();

    let viewport = cx.update(|window, _| window.viewport_size());
    let card = cx
        .debug_bounds("github-body-card")
        .expect("the body card is drawn");
    assert!(
        card.size.height > viewport.height,
        "the card holds all 200 paragraphs, not the {:?} the column has room for: {:?}",
        viewport.height,
        card.size.height
    );
}

#[gpui::test]
async fn comments_past_a_hundred_are_read_a_page_at_a_time(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = (1..=120).fold(
        FakeGithubBackend::new()
            .with_page_size(50)
            .with_issue(&repository(), fake_issue(1, "Busy")),
        |fake, id| fake.with_comment(&repository(), 1, comment(id)),
    );
    let view = open(&workspace, Arc::new(fake), key(1), cx);
    for expected in [50, 100, 120] {
        let (count, last, more) = view.read_with(cx, |view, _| {
            (
                view.comments().count(),
                view.comments().last().map(|comment| comment.id),
                view.has_more_comments(),
            )
        });
        assert_eq!(count, expected);
        assert_eq!(last, Some(expected as u64));
        assert_eq!(more, expected < 120);
        view.update(cx, |view, cx| view.load_more_comments(cx));
        cx.run_until_parked();
    }
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
async fn open_on_github_and_copy_link_use_the_issue_address(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = FakeGithubBackend::new().with_issue(&repository(), fake_issue(9, "Nine"));
    let view = open(&workspace, Arc::new(fake), key(9), cx);
    view.update(cx, |view, cx| {
        view.copy_link(cx);
        view.open_on_github(cx);
    });
    let page = "https://github.com/octo/repo/issues/9";
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(page)
    );
    assert_eq!(cx.opened_url().as_deref(), Some(page));
}

#[gpui::test]
async fn reload_reads_the_issue_again(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(FakeGithubBackend::new().with_issue(&repository(), fake_issue(1, "Old")));
    let view = open(&workspace, fake.clone(), key(1), cx);
    futures::executor::block_on(fake.update_issue(
        &repository(),
        1,
        github::IssueUpdate {
            title: Some("New".to_string()),
            ..Default::default()
        },
    ))
    .expect("updated");
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.issue().map(|issue| issue.title.as_str()), Some("New"));
    });
}

#[test]
fn the_header_says_when_it_was_opened_and_how_many_comments_it_has() {
    let now = time::macros::datetime!(2026-11-03 00:00:00 UTC);
    assert_eq!(
        opened_summary("2026-11-01T00:00:00Z", 1, now),
        "opened 2 days ago · 1 comment"
    );
    assert_eq!(
        opened_summary("2026-11-01T00:00:00Z", 0, now),
        "opened 2 days ago · 0 comments"
    );
    assert_eq!(
        opened_summary("not a time", 3, now),
        "opened not a time · 3 comments"
    );
}

#[test]
fn an_issue_is_tinted_by_how_it_stands() {
    let mut issue = fake_issue(1, "A");
    assert_eq!(issue_tone(&issue), Tone::Success);
    issue.state = IssueState::Closed;
    issue.state_reason = Some(StateReason::Completed);
    assert_eq!(issue_tone(&issue), Tone::Merged);
    issue.state_reason = Some(StateReason::NotPlanned);
    assert_eq!(issue_tone(&issue), Tone::Muted);
    issue.state_reason = Some(StateReason::Duplicate);
    assert_eq!(issue_tone(&issue), Tone::Muted);
}

#[test]
fn a_comment_by_the_issues_author_or_a_bot_wears_a_badge() {
    let issue = fake_issue(1, "A");
    let mut by_author = comment(1);
    by_author.author = issue.author.clone();
    assert_eq!(comment_badges(&issue, &by_author), vec!["Author"]);
    assert_eq!(comment_badges(&issue, &comment(2)), Vec::<&str>::new());
    let mut bot = comment(3);
    bot.author_is_bot = true;
    assert_eq!(comment_badges(&issue, &bot), vec!["bot"]);
    let mut nobody = comment(4);
    nobody.author = None;
    let mut ownerless = fake_issue(2, "B");
    ownerless.author = None;
    assert_eq!(
        comment_badges(&ownerless, &nobody),
        Vec::<&str>::new(),
        "two deleted accounts are not the same person"
    );
}
