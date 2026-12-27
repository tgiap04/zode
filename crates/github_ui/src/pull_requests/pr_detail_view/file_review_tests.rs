//! Reading a pull request's diffs and reviewing it from its tab.

use std::rc::Rc;
use std::sync::Arc;

use github::{
    ChangedFile, DiffSide, FakeGithubBackend, FakeWrite, FileChange, GithubError,
    PullRequestDetails, PullRequestFile, ReviewEvent, ReviewLineComment, ViewedState,
};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use workspace::Workspace;

use super::file_diffs::DiffContent;
use super::{PullRequestDetailView, open_pull_request_detail};
use crate::github_view_session::{SessionAccount, SessionStamp, end_test_session, hold_session};
use crate::issues::issues_test_support::{init, repository, workspace_window};
use crate::pull_requests::pr_detail_view::PullRequestTab;
use crate::pull_requests::pull_request_tests::{details, open};

const LIB: &str = "src/lib.rs";
const PATCH: &str = "@@ -1,3 +1,4 @@\n fn main() {\n-    old();\n+    new();\n+    more();\n }\n@@ -20,2 +21,2 @@\n-a\n+b\n c";

fn changed(path: &str) -> ChangedFile {
    ChangedFile {
        path: path.to_string(),
        additions: 3,
        deletions: 2,
        change: FileChange::Modified,
        viewed: ViewedState::Unviewed,
    }
}

fn file(path: &str, patch: Option<&str>, changes: u64) -> PullRequestFile {
    PullRequestFile {
        path: path.to_string(),
        previous_path: None,
        change: FileChange::Modified,
        changes,
        patch: patch.map(str::to_string),
    }
}

/// Pull request 7, by `hubot`, changing `paths`.
fn pull_request_changing(paths: &[&str]) -> PullRequestDetails {
    let mut details = details(7);
    details.pull_request.author = Some("hubot".to_string());
    details.files = paths.iter().map(|path| changed(path)).collect();
    details.files_total = paths.len() as u64;
    details
}

fn head() -> String {
    details(7).pull_request.head_ref_oid
}

fn fake() -> FakeGithubBackend {
    FakeGithubBackend::new()
        .with_pull_request_details(&repository(), pull_request_changing(&[LIB]))
        .with_pull_request_file(&repository(), 7, file(LIB, Some(PATCH), 5))
}

async fn opened<'a>(
    fake: &Arc<FakeGithubBackend>,
    cx: &'a mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<PullRequestDetailView>,
    &'a mut VisualTestContext,
) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(&workspace, fake.clone(), 7, cx);
    show_tab(&view, PullRequestTab::Files, cx);
    (workspace, view, cx)
}

fn show_tab(view: &Entity<PullRequestDetailView>, tab: PullRequestTab, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.tab = tab;
        cx.notify();
    });
    draw(cx);
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn click(selector: &'static str, modifiers: Modifiers, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), modifiers);
    draw(cx);
}

fn is_drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn open_diff(view: &Entity<PullRequestDetailView>, path: &str, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.toggle_file_diff(path, cx));
    draw(cx);
}

fn comment_on(
    view: &Entity<PullRequestDetailView>,
    side: DiffSide,
    line: u64,
    extend: bool,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.comment_on_line(LIB, side, line, extend, window, cx)
    });
    draw(cx);
}

fn type_comment(view: &Entity<PullRequestDetailView>, text: &str, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        let editor = view
            .review
            .line_composer
            .as_ref()
            .expect("a comment box")
            .editor
            .clone();
        editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
    });
}

fn add_comment(view: &Entity<PullRequestDetailView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.add_line_comment(cx));
    draw(cx);
}

fn pend(view: &Entity<PullRequestDetailView>, line: u64, text: &str, cx: &mut VisualTestContext) {
    comment_on(view, DiffSide::Right, line, false, cx);
    type_comment(view, text, cx);
    add_comment(view, cx);
}

fn write_summary(view: &Entity<PullRequestDetailView>, text: &str, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.open_review_form(window, cx);
        let editor = view
            .review
            .summary
            .as_ref()
            .expect("a summary box")
            .editor
            .clone();
        editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
    });
    draw(cx);
}

fn submit(view: &Entity<PullRequestDetailView>, event: ReviewEvent, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| view.submit_review(event, window, cx));
    draw(cx);
}

fn pending(view: &Entity<PullRequestDetailView>, cx: &VisualTestContext) -> Vec<(String, String)> {
    view.read_with(cx, |view, _| {
        view.review
            .comments
            .iter()
            .map(|comment| (comment.anchor.place(), comment.body.clone()))
            .collect()
    })
}

fn review_error(view: &Entity<PullRequestDetailView>, cx: &VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.review.error.clone())
}

fn summary_text(view: &Entity<PullRequestDetailView>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |view, cx| {
        view.review
            .summary
            .as_ref()
            .map(|summary| summary.editor.read(cx).text(cx))
            .unwrap_or_default()
    })
}

fn line_comment(line: u64, body: &str) -> ReviewLineComment {
    ReviewLineComment {
        path: LIB.to_string(),
        side: DiffSide::Right,
        line,
        start_line: None,
        body: body.to_string(),
    }
}

/// The reviews that reached GitHub.
fn submitted(fake: &FakeGithubBackend) -> Vec<github::NewReview> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::SubmitReview(_, 7, review) => Some(review),
            _ => None,
        })
        .collect()
}

fn loaded_texts(view: &Entity<PullRequestDetailView>, cx: &VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        match view.file_diffs.loaded.get(LIB).map(|diff| &diff.content) {
            Some(DiffContent::Rows(rows)) => rows.iter().map(|row| row.text.to_string()).collect(),
            _ => Vec::new(),
        }
    })
}

#[gpui::test]
async fn a_files_diff_is_read_when_its_row_is_opened(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    assert!(loaded_texts(&view, cx).is_empty(), "not read before asked");
    assert!(!is_drawn("github-diff-new-src/lib.rs-2", cx));

    click("github-pr-file-src/lib.rs", Modifiers::none(), cx);
    assert!(is_drawn("github-diff-new-src/lib.rs-2", cx));
    assert!(is_drawn("github-diff-old-src/lib.rs-2", cx));

    click("github-pr-file-src/lib.rs", Modifiers::none(), cx);
    assert!(!is_drawn("github-diff-new-src/lib.rs-2", cx));
}

#[gpui::test]
async fn a_file_on_a_later_page_is_found_and_one_without_a_diff_says_why(cx: &mut TestAppContext) {
    let fake = Arc::new(
        FakeGithubBackend::new()
            .with_page_size(1)
            .with_pull_request_details(
                &repository(),
                pull_request_changing(&["big.rs", "logo.png", "long.rs"]),
            )
            .with_pull_request_file(&repository(), 7, file("big.rs", None, 40_000))
            .with_pull_request_file(&repository(), 7, file("logo.png", None, 0))
            .with_pull_request_file(
                &repository(),
                7,
                file(
                    "long.rs",
                    Some(&format!("@@ -0,0 +1,2000 @@\n{}", "+x\n".repeat(2000))),
                    2000,
                ),
            ),
    );
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, "long.rs", cx);
    view.read_with(cx, |view, _| {
        let content = |path: &str| &view.file_diffs.loaded[path].content;
        assert!(matches!(content("big.rs"), DiffContent::LeftOut));
        assert!(matches!(content("logo.png"), DiffContent::NoText));
        assert!(matches!(content("long.rs"), DiffContent::TooLong));
    });
    assert!(is_drawn("github-diff-notice-long.rs", cx));
    open_diff(&view, "logo.png", cx);
    assert!(is_drawn("github-diff-notice-logo.png", cx));
}

#[gpui::test]
async fn lines_of_a_diff_show_their_hidden_characters(cx: &mut TestAppContext) {
    let patch = "@@ -0,0 +1 @@\n+\tlet admin = \u{202E}false;";
    let fake = Arc::new(
        FakeGithubBackend::new()
            .with_pull_request_details(&repository(), pull_request_changing(&[LIB]))
            .with_pull_request_file(&repository(), 7, file(LIB, Some(patch), 1)),
    );
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    assert_eq!(loaded_texts(&view, cx)[1], "    let admin = <U+202E>false;");
}

#[gpui::test]
async fn clicked_lines_gather_comments_which_outlast_the_tab_strip(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);

    click("github-diff-new-src/lib.rs-2", Modifiers::none(), cx);
    type_comment(&view, "Why?", cx);
    click("github-diff-new-src/lib.rs-3", Modifiers::shift(), cx);
    add_comment(&view, cx);
    click("github-diff-old-src/lib.rs-2", Modifiers::none(), cx);
    type_comment(&view, "This mattered.", cx);
    add_comment(&view, cx);

    show_tab(&view, PullRequestTab::Conversation, cx);
    show_tab(&view, PullRequestTab::Files, cx);
    assert_eq!(
        pending(&view, cx),
        vec![
            ("src/lib.rs:2-3".to_string(), "Why?".to_string()),
            (
                "src/lib.rs:2 (before)".to_string(),
                "This mattered.".to_string()
            ),
        ]
    );
    assert!(fake.writes().is_empty(), "nothing is sent until submitted");
}

#[gpui::test]
async fn a_range_stays_on_one_side_and_in_one_hunk(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    comment_on(&view, DiffSide::Right, 3, false, cx);
    type_comment(&view, "kept", cx);
    let place = |view: &Entity<PullRequestDetailView>, cx: &VisualTestContext| {
        view.read_with(cx, |view, cx| {
            let open = view.review.line_composer.as_ref().expect("a comment box");
            (open.anchor.place(), open.editor.read(cx).text(cx))
        })
    };
    comment_on(&view, DiffSide::Right, 1, true, cx);
    assert_eq!(place(&view, cx), ("src/lib.rs:1-3".into(), "kept".into()));
    comment_on(&view, DiffSide::Right, 21, true, cx);
    assert_eq!(
        place(&view, cx),
        ("src/lib.rs:21".into(), "kept".into()),
        "another hunk starts over, with the text"
    );
    comment_on(&view, DiffSide::Left, 21, true, cx);
    assert_eq!(
        place(&view, cx),
        ("src/lib.rs:21 (before)".into(), "kept".into())
    );
    comment_on(&view, DiffSide::Right, 99, false, cx);
    assert_eq!(
        place(&view, cx).0,
        "src/lib.rs:21 (before)",
        "a line the diff does not have takes no comment"
    );
}

#[gpui::test]
async fn a_review_is_sent_once_for_the_shown_commit_with_its_comments(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    comment_on(&view, DiffSide::Right, 1, false, cx);
    comment_on(&view, DiffSide::Right, 3, true, cx);
    type_comment(&view, "Both of these.", cx);
    add_comment(&view, cx);
    write_summary(&view, "Please look.", cx);

    let release = fake.hold_next_review_write();
    submit(&view, ReviewEvent::RequestChanges, cx);
    submit(&view, ReviewEvent::RequestChanges, cx);
    release.send(()).expect("the write waits");
    draw(cx);

    assert_eq!(
        submitted(&fake),
        vec![github::NewReview {
            commit_id: head(),
            event: ReviewEvent::RequestChanges,
            body: "Please look.".to_string(),
            comments: vec![ReviewLineComment {
                start_line: Some(1),
                ..line_comment(3, "Both of these.")
            }],
        }]
    );
    assert!(pending(&view, cx).is_empty());
    assert_eq!(summary_text(&view, cx), "");
    view.read_with(cx, |view, _| assert!(view.review.sent));
}

#[gpui::test]
async fn a_refused_review_keeps_what_was_written(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "Why?", cx);
    write_summary(&view, "Hm.", cx);
    fake.fail_next_review(GithubError::Rejected {
        message: "User can only have one pending review".to_string(),
    });
    submit(&view, ReviewEvent::Comment, cx);

    assert_eq!(pending(&view, cx).len(), 1);
    assert_eq!(summary_text(&view, cx), "Hm.");
    let error = review_error(&view, cx).expect("said why");
    assert!(error.contains("one pending review"), "{error}");

    submit(&view, ReviewEvent::Comment, cx);
    assert_eq!(submitted(&fake).len(), 2, "a refused one may be sent again");
    assert!(pending(&view, cx).is_empty());
}

#[gpui::test]
async fn after_an_unclear_failure_nothing_is_sent_until_the_user_has_looked(
    cx: &mut TestAppContext,
) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_summary(&view, "Good.", cx);
    fake.fail_next_review(GithubError::OutcomeUnknown {
        message: "no answer".to_string(),
    });
    submit(&view, ReviewEvent::Approve, cx);
    submit(&view, ReviewEvent::Approve, cx);
    assert_eq!(submitted(&fake).len(), 1);
    assert_eq!(summary_text(&view, cx), "Good.");
    assert!(is_drawn("github-review-unclear", cx));

    view.update(cx, |view, cx| view.allow_sending_again(cx));
    submit(&view, ReviewEvent::Approve, cx);
    assert_eq!(submitted(&fake).len(), 2);
}

#[gpui::test]
async fn a_review_found_on_github_after_all_is_cleared(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "Why?", cx);
    write_summary(&view, "Good.", cx);
    fake.fail_next_review(GithubError::UnexpectedResponse {
        message: "HTTP 502".to_string(),
    });
    submit(&view, ReviewEvent::Comment, cx);
    view.update_in(cx, |view, window, cx| view.discard_sent_review(window, cx));
    draw(cx);
    assert!(pending(&view, cx).is_empty());
    assert_eq!(summary_text(&view, cx), "");
    assert_eq!(submitted(&fake).len(), 1);
}

#[gpui::test]
async fn a_moved_head_is_said_before_anything_is_sent(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "Why?", cx);
    write_summary(&view, "Good.", cx);
    fake.push_to_pull_request(&repository(), 7, "def4567");

    submit(&view, ReviewEvent::Approve, cx);
    assert!(submitted(&fake).is_empty());
    assert!(is_drawn("github-review-moved", cx));
    assert_eq!(pending(&view, cx).len(), 1);
    assert_eq!(summary_text(&view, cx), "Good.");

    view.update_in(cx, |view, window, cx| view.send_review_anyway(window, cx));
    draw(cx);
    let sent = submitted(&fake);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].commit_id, head(), "for the commit that was shown");
    assert_eq!(sent[0].event, ReviewEvent::Approve);
}

#[gpui::test]
async fn a_warning_about_one_commit_never_sends_for_another(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_summary(&view, "Good.", cx);
    fake.push_to_pull_request(&repository(), 7, "def4567");
    submit(&view, ReviewEvent::Approve, cx);
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);

    view.update_in(cx, |view, window, cx| view.send_review_anyway(window, cx));
    draw(cx);
    assert!(submitted(&fake).is_empty());
    submit(&view, ReviewEvent::Approve, cx);
    assert_eq!(submitted(&fake)[0].commit_id, "def4567");
}

#[gpui::test]
async fn diffs_of_a_commit_that_is_not_shown_are_not_drawn(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    fake.push_to_pull_request(&repository(), 7, "def4567");
    open_diff(&view, LIB, cx);
    assert!(loaded_texts(&view, cx).is_empty());
    assert!(is_drawn("github-diff-moved", cx));

    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    assert!(!is_drawn("github-diff-moved", cx));
    assert!(is_drawn("github-diff-new-src/lib.rs-2", cx));
}

#[gpui::test]
async fn diffs_against_another_base_are_not_kept(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    assert!(!loaded_texts(&view, cx).is_empty());
    let reads = |cx: &VisualTestContext| view.read_with(cx, |view, _| Rc::downgrade(&rows(view)));
    let before = reads(cx);
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    assert!(before.upgrade().is_some(), "the same base, the same diff");

    fake.retarget_pull_request(&repository(), 7, "release");
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    assert!(before.upgrade().is_none(), "read again for the new base");
    assert!(!loaded_texts(&view, cx).is_empty());
}

#[gpui::test]
async fn a_base_changed_since_it_was_shown_is_said(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    fake.retarget_pull_request(&repository(), 7, "release");
    open_diff(&view, LIB, cx);
    assert!(loaded_texts(&view, cx).is_empty());
    assert!(is_drawn("github-diff-moved", cx));
}

fn rows(view: &PullRequestDetailView) -> Rc<[super::file_diffs::DiffRow]> {
    match view.file_diffs.loaded.get(LIB).map(|diff| &diff.content) {
        Some(DiffContent::Rows(rows)) => rows.clone(),
        _ => panic!("the diff is there"),
    }
}

#[gpui::test]
async fn only_rows_in_view_are_drawn_and_the_comment_box_stays(cx: &mut TestAppContext) {
    let lines = (1..=1000)
        .map(|line| format!("\n+line {line}"))
        .collect::<String>();
    let patch = format!("@@ -0,0 +1,1000 @@{lines}");
    let fake = Arc::new(
        FakeGithubBackend::new()
            .with_pull_request_details(&repository(), pull_request_changing(&[LIB]))
            .with_pull_request_file(&repository(), 7, file(LIB, Some(&patch), 1000)),
    );
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    assert!(is_drawn("github-diff-new-src/lib.rs-1", cx));
    assert!(!is_drawn("github-diff-new-src/lib.rs-900", cx));

    click("github-diff-new-src/lib.rs-3", Modifiers::default(), cx);
    click("github-diff-new-src/lib.rs-5", Modifiers::shift(), cx);
    cx.simulate_input("too long");
    let place = view.read_with(cx, |view, cx| {
        let open = view.review.line_composer.as_ref().expect("a comment box");
        (open.anchor.place(), open.editor.read(cx).text(cx))
    });
    assert_eq!(
        place,
        ("src/lib.rs:3-5".to_string(), "too long".to_string())
    );
    comment_on(&view, DiffSide::Right, 900, false, cx);
    assert!(
        is_drawn("github-diff-new-src/lib.rs-900", cx),
        "the row with the box is there to be typed in"
    );
}

#[gpui::test]
async fn a_comment_being_changed_stays_on_its_line(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "first", cx);
    let id = view.read_with(cx, |view, _| view.review.comments[0].id);
    view.update_in(cx, |view, window, cx| {
        view.edit_pending_comment(id, window, cx)
    });
    type_comment(&view, "first, better", cx);

    comment_on(&view, DiffSide::Right, 3, false, cx);
    assert!(
        review_error(&view, cx).is_some_and(|error| error.contains("Save or cancel")),
        "the user is asked to finish first"
    );
    add_comment(&view, cx);
    let changed = ("src/lib.rs:2".to_string(), "first, better".to_string());
    assert_eq!(pending(&view, cx), std::slice::from_ref(&changed));

    pend(&view, 3, "second", cx);
    assert_eq!(
        pending(&view, cx),
        [changed, ("src/lib.rs:3".to_string(), "second".to_string())]
    );
}

#[gpui::test]
async fn a_draft_outlasts_a_change_of_the_sign_in(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "On this line.", cx);
    comment_on(&view, DiffSide::Right, 3, false, cx);
    type_comment(&view, "half", cx);
    write_summary(&view, "Good.", cx);
    view.update_in(cx, |view, window, cx| {
        let editor = view.comment_editor(window, cx);
        editor.update(cx, |editor, cx| editor.set_text("Thanks!", window, cx));
    });

    let account = SessionAccount {
        login: "hubot".into(),
        token: None,
    };
    let session = SessionStamp::new(view.entity_id(), account);
    cx.update(|_, cx| {
        end_test_session(cx);
        hold_session(view.entity_id(), session.clone(), cx);
    });
    let key = view.read_with(cx, |view, _| view.key.clone());
    let again = workspace.update_in(cx, |workspace, window, cx| {
        open_pull_request_detail(workspace, fake.clone(), session, key, window, cx)
    });
    draw(cx);
    assert_ne!(again, view, "the old tab holds the old sign-in");
    assert_eq!(
        pending(&again, cx),
        [("src/lib.rs:2".to_string(), "On this line.".to_string())]
    );
    assert_eq!(summary_text(&again, cx), "Good.");
    again.read_with(cx, |view, cx| {
        let open = view.review.line_composer.as_ref().expect("the box");
        assert_eq!(open.anchor.place(), "src/lib.rs:3");
        assert_eq!(open.editor.read(cx).text(cx), "half");
        let comment = view.comment_editor.as_ref().expect("the comment box");
        assert_eq!(comment.read(cx).text(cx), "Thanks!");
    });

    add_comment(&again, cx);
    submit(&again, ReviewEvent::Comment, cx);
    assert_eq!(submitted(&fake)[0].comments.len(), 2);
}

#[gpui::test]
async fn comments_of_an_older_commit_are_kept_and_not_mixed_with_new_ones(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "On the old code.", cx);
    fake.push_to_pull_request(&repository(), 7, "def4567");
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);

    comment_on(&view, DiffSide::Right, 3, false, cx);
    view.read_with(cx, |view, _| assert!(view.review.line_composer.is_none()));
    assert!(review_error(&view, cx).is_some());
    assert_eq!(pending(&view, cx).len(), 1);

    write_summary(&view, "Old.", cx);
    submit(&view, ReviewEvent::Comment, cx);
    assert!(submitted(&fake).is_empty(), "the move is said first");
    view.update_in(cx, |view, window, cx| view.send_review_anyway(window, cx));
    draw(cx);
    assert_eq!(submitted(&fake)[0].commit_id, head());
}

#[gpui::test]
async fn an_unfinished_line_comment_is_not_left_behind(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    comment_on(&view, DiffSide::Right, 2, false, cx);
    type_comment(&view, "half", cx);
    write_summary(&view, "Good.", cx);
    submit(&view, ReviewEvent::Approve, cx);
    assert!(submitted(&fake).is_empty());
    assert!(review_error(&view, cx).is_some());
}

#[gpui::test]
async fn editing_a_pending_comment_replaces_it_and_removing_drops_it(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "first", cx);
    pend(&view, 3, "second", cx);
    let ids = view.read_with(cx, |view, _| {
        view.review
            .comments
            .iter()
            .map(|comment| comment.id)
            .collect::<Vec<_>>()
    });
    view.update_in(cx, |view, window, cx| {
        view.edit_pending_comment(ids[0], window, cx)
    });
    type_comment(&view, "first, better", cx);
    add_comment(&view, cx);
    view.update(cx, |view, cx| view.remove_pending_comment(ids[1], cx));
    assert_eq!(
        pending(&view, cx),
        vec![("src/lib.rs:2".to_string(), "first, better".to_string())]
    );
}

#[gpui::test]
async fn the_verdicts_need_what_they_say_they_need(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_summary(&view, "  ", cx);
    submit(&view, ReviewEvent::Comment, cx);
    assert!(review_error(&view, cx).is_some());
    submit(&view, ReviewEvent::RequestChanges, cx);
    assert!(review_error(&view, cx).is_some());
    assert!(submitted(&fake).is_empty());

    submit(&view, ReviewEvent::Approve, cx);
    assert_eq!(submitted(&fake)[0].body, "");

    open_diff(&view, LIB, cx);
    pend(&view, 2, "Why?", cx);
    submit(&view, ReviewEvent::RequestChanges, cx);
    assert_eq!(submitted(&fake).len(), 1, "comments are not a summary");
    submit(&view, ReviewEvent::Comment, cx);
    assert_eq!(submitted(&fake)[1].comments, vec![line_comment(2, "Why?")]);
}

#[gpui::test]
async fn your_own_pull_request_takes_only_a_comment(cx: &mut TestAppContext) {
    let mut own = pull_request_changing(&[LIB]);
    own.pull_request.author = Some("Octocat".to_string());
    let fake = Arc::new(FakeGithubBackend::new().with_pull_request_details(&repository(), own));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_summary(&view, "Mine.", cx);
    assert!(is_drawn("github-review-own", cx));
    for event in [ReviewEvent::Approve, ReviewEvent::RequestChanges] {
        submit(&view, event, cx);
        assert!(review_error(&view, cx).is_some());
    }
    assert!(submitted(&fake).is_empty());
    submit(&view, ReviewEvent::Comment, cx);
    assert_eq!(submitted(&fake).len(), 1);
}

#[gpui::test]
async fn an_ended_session_sends_nothing(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_summary(&view, "Good.", cx);
    cx.update(|_, cx| end_test_session(cx));
    submit(&view, ReviewEvent::Approve, cx);
    view.update(cx, |view, cx| view.set_file_viewed(LIB, true, cx));
    draw(cx);
    assert!(fake.writes().is_empty());
    assert_eq!(summary_text(&view, cx), "Good.");
}

#[gpui::test]
async fn a_file_is_marked_viewed_on_github_and_folds(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    let viewed = |view: &Entity<PullRequestDetailView>, cx: &VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.details.as_ref().expect("read").files[0].viewed
        })
    };
    click("github-pr-viewed-src/lib.rs", Modifiers::none(), cx);
    assert_eq!(viewed(&view, cx), ViewedState::Viewed);
    assert!(!is_drawn("github-diff-new-src/lib.rs-2", cx), "folded");
    assert_eq!(
        fake.writes(),
        vec![FakeWrite::SetFileViewed(
            "PR_7".to_string(),
            LIB.to_string(),
            true
        )]
    );

    fake.set_failure(Some(GithubError::Forbidden {
        message: "no".to_string(),
    }));
    click("github-pr-viewed-src/lib.rs", Modifiers::none(), cx);
    assert_eq!(viewed(&view, cx), ViewedState::Viewed, "unchanged");
    view.read_with(cx, |view, _| {
        assert!(view.file_diffs.mark_errors.contains_key(LIB))
    });
}

#[gpui::test]
async fn clearing_a_sent_draft_keeps_what_was_written_after_it(cx: &mut TestAppContext) {
    let fake = Arc::new(fake());
    let (_workspace, view, cx) = opened(&fake, cx).await;
    open_diff(&view, LIB, cx);
    pend(&view, 2, "Sent.", cx);
    write_summary(&view, "Sent summary.", cx);
    fake.fail_next_review(GithubError::OutcomeUnknown {
        message: "no answer".to_string(),
    });
    submit(&view, ReviewEvent::Comment, cx);
    pend(&view, 3, "Written after.", cx);
    write_summary(&view, "The next one.", cx);
    view.update_in(cx, |view, window, cx| view.discard_sent_review(window, cx));
    draw(cx);
    assert_eq!(
        pending(&view, cx),
        vec![("src/lib.rs:3".to_string(), "Written after.".to_string())]
    );
    assert_eq!(summary_text(&view, cx), "The next one.");
}
