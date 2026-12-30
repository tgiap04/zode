use std::sync::Arc;

use github::{
    ChangedFile, Comment, FakeGithubBackend, FakeWrite, FileChange, GithubError, ReactionContent,
    ReactionCount, Reactions, ReviewThread, ViewedState, fake_review_thread,
    fake_review_thread_comment,
};
use gpui::{Context, Entity, Modifiers, TestAppContext, VisualTestContext, Window};
use workspace::Workspace;

use super::PullRequestDetailView;
use super::review_threads_render::thread_place;
use crate::github_view_session::{
    SessionAccount, SessionStamp, end_test_session, hold_session, release_session,
};
use crate::issues::issues_test_support::{init, repository, workspace_window};
use crate::pull_requests::open_pull_request_detail;
use crate::pull_requests::pull_request_tests::{close_the_tab_after, details, notice, open, said};

const HEART: ReactionContent = ReactionContent::Heart;

fn comment(id: u64) -> Comment {
    Comment {
        id,
        node_id: format!("IC_{id}"),
        author: Some("hubot".to_string()),
        author_avatar_url: None,
        author_is_bot: false,
        body: format!("Comment {id}"),
        html_url: format!("https://github.com/octo/repo/pull/7#issuecomment-{id}"),
        created_at: "2026-11-01T00:00:00Z".to_string(),
        updated_at: "2026-11-01T00:00:00Z".to_string(),
    }
}

fn thread(id: &str) -> ReviewThread {
    let comment = fake_review_thread_comment(&format!("{id}_first"), "Why is this here?");
    fake_review_thread(id, "src/lib.rs", vec![comment])
}

fn thread_from(id: &str, newest_reply: &str, is_resolved: bool) -> ReviewThread {
    let mut thread = thread(id);
    thread.latest_comment_at = Some(newest_reply.to_string());
    thread.is_resolved = is_resolved;
    thread
}

fn hearts(count: u64, viewer_reacted: bool) -> Vec<ReactionCount> {
    vec![ReactionCount {
        content: HEART,
        count,
        viewer_reacted,
    }]
}

fn hearts_by_others(count: u64) -> Reactions {
    Reactions {
        viewer_can_react: true,
        counts: hearts(count, false),
    }
}

fn refusal() -> GithubError {
    GithubError::Forbidden {
        message: "Resource not accessible".to_string(),
    }
}

/// Pull request 7 with one comment, `IC_1`, two hearts on it, and `threads`.
fn fake_with(threads: Vec<ReviewThread>) -> FakeGithubBackend {
    let fake = FakeGithubBackend::new()
        .with_pull_request_details(&repository(), details(7))
        .with_comment(&repository(), 7, comment(1))
        .with_reactions("IC_1", hearts_by_others(2));
    threads.into_iter().fold(fake, |fake, thread| {
        fake.with_review_thread(&repository(), 7, thread)
    })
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
    (workspace, view, cx)
}

fn shown_reactions(
    view: &Entity<PullRequestDetailView>,
    subject_id: &str,
    cx: &VisualTestContext,
) -> Vec<ReactionCount> {
    view.read_with(cx, |view, _| {
        view.reactions
            .shown(subject_id)
            .expect("the reactions were read")
            .counts
    })
}

fn reaction_error(
    view: &Entity<PullRequestDetailView>,
    subject_id: &str,
    cx: &VisualTestContext,
) -> Option<String> {
    view.read_with(cx, |view, _| {
        view.reactions.error(subject_id).map(str::to_string)
    })
}

fn toggle_heart(
    view: &Entity<PullRequestDetailView>,
    subject_id: &str,
    cx: &mut VisualTestContext,
) {
    view.update(cx, |view, cx| view.toggle_reaction(subject_id, HEART, cx));
}

/// Each thread shown: its id, and whether it is folded to one line.
fn shown_threads(
    view: &Entity<PullRequestDetailView>,
    cx: &VisualTestContext,
) -> Vec<(String, bool)> {
    view.read_with(cx, |view, _| {
        view.review_threads
            .shown
            .iter()
            .map(|shown| {
                (
                    shown.thread.id.clone(),
                    view.review_threads.is_folded(&shown.thread),
                )
            })
            .collect()
    })
}

fn thread_error(
    view: &Entity<PullRequestDetailView>,
    thread_id: &str,
    cx: &VisualTestContext,
) -> Option<String> {
    view.read_with(cx, |view, _| {
        view.review_threads
            .controls
            .get(thread_id)
            .and_then(|controls| controls.error.clone())
    })
}

fn write_reply(
    view: &Entity<PullRequestDetailView>,
    thread_id: &str,
    text: &str,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.start_reply(thread_id, window, cx);
        let editor = view.review_threads.controls[thread_id]
            .reply
            .as_ref()
            .expect("a reply box")
            .editor
            .clone();
        editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
    });
}

fn send_reply(view: &Entity<PullRequestDetailView>, thread_id: &str, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.send_reply(thread_id, window, cx)
    });
}

/// What is typed in the thread's reply box, and whether the box is open.
fn reply_box(
    view: &Entity<PullRequestDetailView>,
    thread_id: &str,
    cx: &VisualTestContext,
) -> (String, bool) {
    view.read_with(cx, |view, cx| {
        let reply = view.review_threads.controls[thread_id]
            .reply
            .as_ref()
            .expect("a reply box");
        (reply.editor.read(cx).text(cx), reply.open)
    })
}

fn comments_of(
    view: &Entity<PullRequestDetailView>,
    thread_id: &str,
    cx: &VisualTestContext,
) -> Vec<String> {
    view.read_with(cx, |view, _| {
        let shown = view
            .review_threads
            .shown
            .iter()
            .find(|shown| shown.thread.id == thread_id)
            .expect("the thread is shown");
        assert_eq!(
            shown.bodies.len(),
            shown.thread.comments.len(),
            "every comment has its text drawn"
        );
        shown
            .thread
            .comments
            .iter()
            .map(|comment| comment.body.clone())
            .collect()
    })
}

#[test]
fn a_threads_place_shows_hidden_characters_and_does_without_a_line() {
    let mut thread = thread("PRRT_1");
    assert_eq!(thread_place(&thread), "src/lib.rs:10");
    thread.line = None;
    assert_eq!(thread_place(&thread), "src/lib.rs");
    thread.path = "src/\u{202E}sr.lib".to_string();
    assert_eq!(thread_place(&thread), "src/<U+202E>sr.lib");
}

#[gpui::test]
async fn unresolved_threads_come_first_then_the_newest_reply(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![
        thread_from("old_resolved", "2026-11-01T00:00:00Z", true),
        thread_from("old", "2026-11-02T00:00:00Z", false),
        thread_from("new_resolved", "2026-11-09T00:00:00Z", true),
        thread_from("new", "2026-11-03T00:00:00Z", false),
    ]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    let shown = |id: &str, folded| (id.to_string(), folded);
    assert_eq!(
        shown_threads(&view, cx),
        vec![
            shown("new", false),
            shown("old", false),
            shown("new_resolved", true),
            shown("old_resolved", true),
        ]
    );
    view.update(cx, |view, cx| view.toggle_review_thread("new_resolved", cx));
    assert_eq!(
        comments_of(&view, "new_resolved", cx),
        vec!["Why is this here?"]
    );
    assert!(
        shown_threads(&view, cx).contains(&shown("new_resolved", false)),
        "opened to be read"
    );
}

#[gpui::test]
async fn threads_past_the_first_pages_wait_for_a_click(cx: &mut TestAppContext) {
    let threads = (0..5).map(|index| thread(&format!("PRRT_{index}")));
    let fake = Arc::new(fake_with(threads.collect()).with_page_size(1));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    let more = |cx: &VisualTestContext| {
        view.read_with(cx, |view, _| view.review_threads.next_cursor.is_some())
    };
    assert_eq!(shown_threads(&view, cx).len(), 4);
    assert!(more(cx), "the tab says some are left out");
    view.update(cx, |view, cx| view.load_more_review_threads(cx));
    cx.run_until_parked();
    assert_eq!(shown_threads(&view, cx).len(), 5);
    assert!(!more(cx));
}

#[gpui::test]
async fn a_failed_read_keeps_the_threads_and_says_why(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    fake.set_failure(Some(refusal()));
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    assert_eq!(shown_threads(&view, cx).len(), 1);
    assert_eq!(
        view.read_with(cx, |view, _| view.review_threads.error.clone()),
        Some(refusal())
    );
}

#[gpui::test]
async fn a_reply_is_sent_once_and_shown_in_its_thread(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1"), thread("PRRT_2")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_2", "  \n", cx);
    send_reply(&view, "PRRT_2", cx);
    write_reply(&view, "PRRT_2", "Fixed", cx);
    let release = fake.hold_next_review_write();
    send_reply(&view, "PRRT_2", cx);
    send_reply(&view, "PRRT_2", cx);
    cx.run_until_parked();
    assert_eq!(
        reply_box(&view, "PRRT_2", cx),
        ("Fixed".to_string(), true),
        "kept until GitHub has it"
    );
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    assert_eq!(
        fake.writes(),
        vec![FakeWrite::ReplyToReviewThread(
            "PRRT_2".to_string(),
            "Fixed".to_string()
        )]
    );
    assert_eq!(
        comments_of(&view, "PRRT_2", cx),
        vec!["Why is this here?", "Fixed"]
    );
    assert_eq!(comments_of(&view, "PRRT_1", cx).len(), 1);
    assert_eq!(reply_box(&view, "PRRT_2", cx), (String::new(), false));
    assert_eq!(
        shown_threads(&view, cx)[0].0,
        "PRRT_2",
        "the newest reply comes first"
    );
}

#[gpui::test]
async fn what_is_typed_while_a_reply_is_on_its_way_is_kept(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "Fixed", cx);
    let release = fake.hold_next_review_write();
    send_reply(&view, "PRRT_1", cx);
    cx.run_until_parked();
    write_reply(&view, "PRRT_1", "Fixed. And another thing", cx);
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    assert_eq!(comments_of(&view, "PRRT_1", cx).len(), 2);
    assert_eq!(
        reply_box(&view, "PRRT_1", cx),
        ("Fixed. And another thing".to_string(), true)
    );
}

#[gpui::test]
async fn a_reply_that_fails_keeps_its_text(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "A long answer", cx);
    fake.set_failure(Some(refusal()));
    send_reply(&view, "PRRT_1", cx);
    cx.run_until_parked();
    let kept = ("A long answer".to_string(), true);
    assert_eq!(reply_box(&view, "PRRT_1", cx), kept);
    assert_eq!(comments_of(&view, "PRRT_1", cx).len(), 1);
    let error = thread_error(&view, "PRRT_1", cx).expect("the reason is shown");
    assert!(error.contains("Resource not accessible"), "{error}");
    fake.set_failure(None);
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    assert_eq!(
        reply_box(&view, "PRRT_1", cx),
        kept,
        "a reload keeps it too"
    );
    send_reply(&view, "PRRT_1", cx);
    cx.run_until_parked();
    assert_eq!(comments_of(&view, "PRRT_1", cx).len(), 2);
    assert_eq!(thread_error(&view, "PRRT_1", cx), None);
}

#[gpui::test]
async fn a_read_begun_before_a_reply_does_not_take_it_away(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "Fixed", cx);
    let release = fake.hold_next_review_thread_list();
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    send_reply(&view, "PRRT_1", cx);
    cx.run_until_parked();
    release.send(()).ok();
    cx.run_until_parked();
    assert_eq!(
        comments_of(&view, "PRRT_1", cx),
        vec!["Why is this here?", "Fixed"]
    );
}

#[gpui::test]
async fn a_read_that_brings_the_reply_before_its_answer_shows_it_once(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "Fixed", cx);
    let release = fake.hold_next_review_write();
    send_reply(&view, "PRRT_1", cx);
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    let expected = vec!["Why is this here?", "Fixed"];
    assert_eq!(comments_of(&view, "PRRT_1", cx), expected);
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    assert_eq!(comments_of(&view, "PRRT_1", cx), expected);
}

#[gpui::test]
async fn resolving_takes_one_write_folds_the_thread_and_can_be_undone(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![
        thread_from("PRRT_1", "2026-11-09T00:00:00Z", false),
        thread_from("PRRT_2", "2026-11-02T00:00:00Z", false),
    ]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    let set_resolved = |resolved: bool, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.set_review_thread_resolved("PRRT_1", resolved, cx)
        });
    };
    let release = fake.hold_next_review_write();
    set_resolved(true, cx);
    set_resolved(true, cx);
    cx.run_until_parked();
    assert!(!shown_threads(&view, cx)[0].1, "not before GitHub answered");
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    let shown = |id: &str, folded| (id.to_string(), folded);
    assert_eq!(
        shown_threads(&view, cx),
        vec![shown("PRRT_2", false), shown("PRRT_1", true)]
    );
    set_resolved(false, cx);
    cx.run_until_parked();
    assert_eq!(
        shown_threads(&view, cx),
        vec![shown("PRRT_1", false), shown("PRRT_2", false)]
    );
    assert_eq!(
        fake.writes(),
        vec![
            FakeWrite::SetReviewThreadResolved("PRRT_1".to_string(), true),
            FakeWrite::SetReviewThreadResolved("PRRT_1".to_string(), false),
        ]
    );
}

#[gpui::test]
async fn a_refused_resolve_leaves_the_thread_open_and_says_why(cx: &mut TestAppContext) {
    let mut not_mine = thread("PRRT_2");
    not_mine.viewer_can_resolve = false;
    let fake = Arc::new(fake_with(vec![thread("PRRT_1"), not_mine]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    fake.set_failure(Some(refusal()));
    view.update(cx, |view, cx| {
        view.set_review_thread_resolved("PRRT_1", true, cx)
    });
    cx.run_until_parked();
    assert!(!shown_threads(&view, cx)[0].1);
    let error = thread_error(&view, "PRRT_1", cx).expect("the reason is shown");
    assert!(error.contains("Resource not accessible"), "{error}");
    fake.set_failure(None);
    view.update(cx, |view, cx| {
        view.set_review_thread_resolved("PRRT_2", true, cx)
    });
    cx.run_until_parked();
    assert_eq!(fake.writes(), Vec::new(), "the viewer may not resolve it");
}

#[gpui::test]
async fn a_reaction_shows_at_once_and_two_clicks_send_one(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    let release = fake.hold_next_review_write();
    toggle_heart(&view, "IC_1", cx);
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(3, true));
    toggle_heart(&view, "IC_1", cx);
    cx.run_until_parked();
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(3, true));
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(3, true));
    toggle_heart(&view, "IC_1", cx);
    cx.run_until_parked();
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(2, false));
    for subject_id in ["PR_7", "PRRT_1_first"] {
        toggle_heart(&view, subject_id, cx);
        cx.run_until_parked();
        assert_eq!(shown_reactions(&view, subject_id, cx), hearts(1, true));
    }
    let added = |id: &str| FakeWrite::AddReaction(id.to_string(), HEART);
    assert_eq!(
        fake.writes(),
        vec![
            added("IC_1"),
            FakeWrite::RemoveReaction("IC_1".to_string(), HEART),
            added("PR_7"),
            added("PRRT_1_first"),
        ]
    );
}

#[gpui::test]
async fn a_refused_reaction_is_taken_back_and_says_why(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(Vec::new()));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    let release = fake.hold_next_review_write();
    fake.set_failure(Some(refusal()));
    toggle_heart(&view, "IC_1", cx);
    fake.set_failure(None);
    // Another one on the same comment is not part of what is taken back.
    view.update(cx, |view, cx| {
        view.toggle_reaction("IC_1", ReactionContent::Eyes, cx)
    });
    cx.run_until_parked();
    assert_eq!(shown_reactions(&view, "IC_1", cx)[0], hearts(3, true)[0]);
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    let mut expected = hearts(2, false);
    expected.push(ReactionCount {
        content: ReactionContent::Eyes,
        count: 1,
        viewer_reacted: true,
    });
    assert_eq!(shown_reactions(&view, "IC_1", cx), expected);
    let error = reaction_error(&view, "IC_1", cx).expect("the reason is shown");
    assert!(error.contains("Resource not accessible"), "{error}");
    toggle_heart(&view, "IC_1", cx);
    cx.run_until_parked();
    assert_eq!(shown_reactions(&view, "IC_1", cx)[0], hearts(3, true)[0]);
    assert_eq!(reaction_error(&view, "IC_1", cx), None);
}

#[gpui::test]
async fn a_read_begun_before_a_reaction_does_not_take_it_away(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(Vec::new()));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    let release = fake.hold_next_pull_request_details();
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    toggle_heart(&view, "PR_7", cx);
    cx.run_until_parked();
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    assert_eq!(shown_reactions(&view, "PR_7", cx), hearts(1, true));
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    assert_eq!(
        shown_reactions(&view, "PR_7", cx),
        hearts(1, true),
        "a later read has it once, not twice"
    );
}

#[gpui::test]
async fn nothing_is_written_once_the_session_ended(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "Internal note", cx);
    cx.update(|_, cx| end_test_session(cx));
    send_reply(&view, "PRRT_1", cx);
    let error = thread_error(&view, "PRRT_1", cx).expect("the reason is shown");
    assert!(error.contains("reopen"), "{error}");
    view.update(cx, |view, cx| {
        view.set_review_thread_resolved("PRRT_1", true, cx)
    });
    toggle_heart(&view, "IC_1", cx);
    cx.run_until_parked();
    assert_eq!(fake.writes(), Vec::new());
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(2, false));
    let error = reaction_error(&view, "IC_1", cx).expect("the reason is shown");
    assert!(error.contains("reopen"), "{error}");
    assert_eq!(
        reply_box(&view, "PRRT_1", cx),
        ("Internal note".to_string(), true)
    );
}

#[gpui::test]
async fn comments_are_shown_without_reactions_that_cannot_be_read(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(Vec::new()));
    fake.set_reactions_failure(Some(refusal()));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    view.read_with(cx, |view, _| {
        assert_eq!(view.comments().count(), 1);
        assert_eq!(view.reactions.shown("IC_1"), None);
        assert!(view.reactions.read_error().is_some());
    });
    toggle_heart(&view, "IC_1", cx);
    fake.set_reactions_failure(None);
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    assert_eq!(fake.writes(), Vec::new(), "nothing to toggle yet");
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(2, false));
    assert!(view.read_with(cx, |view, _| view.reactions.read_error().is_none()));
}

#[gpui::test]
async fn a_locked_conversation_takes_no_reaction(cx: &mut TestAppContext) {
    let locked = Reactions {
        viewer_can_react: false,
        counts: hearts(2, false),
    };
    let fake = Arc::new(fake_with(Vec::new()).with_reactions("IC_1", locked));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    toggle_heart(&view, "IC_1", cx);
    cx.run_until_parked();
    assert_eq!(fake.writes(), Vec::new());
    assert_eq!(shown_reactions(&view, "IC_1", cx), hearts(2, false));
}

#[gpui::test]
async fn a_click_on_a_reaction_toggles_it(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(Vec::new()));
    let (_workspace, _view, cx) = opened(&fake, cx).await;
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let pill = cx
        .debug_bounds("github-reaction-IC_1-HEART")
        .expect("the heart is drawn");
    cx.simulate_click(pill.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        fake.writes(),
        vec![FakeWrite::AddReaction("IC_1".to_string(), HEART)]
    );
}

#[gpui::test]
async fn every_kind_of_thread_draws(cx: &mut TestAppContext) {
    let mut outdated = thread("outdated");
    outdated.line = None;
    outdated.is_outdated = true;
    outdated.comments_total = 40;
    if let Some(comment) = outdated.comments.first_mut() {
        comment.author = None;
        comment.author_is_bot = true;
        comment.is_pending = true;
        comment.reactions = hearts_by_others(3);
    }
    let mut read_only = thread("read_only");
    read_only.viewer_can_reply = false;
    read_only.viewer_can_resolve = false;
    let fake = Arc::new(fake_with(vec![
        outdated,
        read_only,
        thread_from("resolved", "2026-11-01T00:00:00Z", true),
    ]));
    let (_workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "outdated", "Draft", cx);
    cx.run_until_parked();
    let height = |selector: &'static str, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector)
            .map(|bounds| f32::from(bounds.size.height))
            .expect("the thread is drawn")
    };
    let folded = height("github-review-thread-resolved", cx);
    assert!(folded < 48., "folded to one line: {folded}");
    assert!(height("github-review-thread-outdated", cx) > folded);
    view.update(cx, |view, cx| view.toggle_review_thread("resolved", cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(height("github-review-thread-resolved", cx) > folded);
}

/// Does `write` in `view`'s tab and, in the same turn, opens its pull request
/// again under another sign-in, as "Reopen" does once the first one is over.
fn reopen_under_a_new_sign_in_after(
    workspace: &Entity<Workspace>,
    view: &Entity<PullRequestDetailView>,
    fake: &Arc<FakeGithubBackend>,
    cx: &mut VisualTestContext,
    write: impl FnOnce(&mut PullRequestDetailView, &mut Window, &mut Context<PullRequestDetailView>),
) -> Entity<PullRequestDetailView> {
    let again = workspace.update_in(cx, |workspace, window, cx| {
        view.update(cx, |view, cx| write(view, window, cx));
        let account = SessionAccount {
            login: "hubot".into(),
            token: None,
        };
        let session = SessionStamp::new(view.entity_id(), account);
        end_test_session(cx);
        hold_session(view.entity_id(), session.clone(), cx);
        let key = view.read(cx).key.clone();
        open_pull_request_detail(workspace, fake.clone(), session, key, window, cx)
    });
    cx.run_until_parked();
    again
}

/// A reply that does not get through once the sign-in ended is still in its
/// box, in the old tab and then in the one that replaces it.
#[gpui::test]
async fn a_tab_whose_reply_is_on_its_way_is_not_replaced(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "A long answer", cx);
    fake.set_failure(Some(refusal()));
    let release = fake.hold_next_review_write();
    send_reply(&view, "PRRT_1", cx);
    fake.set_failure(None);
    cx.run_until_parked();

    let kept = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
    assert_eq!(kept, view, "the reply is still on its way");
    release.send(()).expect("still waiting");
    cx.run_until_parked();
    assert!(thread_error(&view, "PRRT_1", cx).is_some());

    let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
    assert_ne!(again, view, "nothing is on its way any more");
    assert_eq!(
        reply_box(&again, "PRRT_1", cx),
        ("A long answer".to_string(), true)
    );
}

/// The reply goes through, and what was typed after it was sent is the start
/// of another.
#[gpui::test]
async fn what_is_typed_beside_a_reply_on_its_way_outlasts_the_tab(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
    let (workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "Fixed", cx);
    let release = fake.hold_next_review_write();
    send_reply(&view, "PRRT_1", cx);
    cx.run_until_parked();
    write_reply(&view, "PRRT_1", "Fixed. And another thing", cx);

    let kept = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
    assert_eq!(kept, view, "the reply is still on its way");
    release.send(()).expect("still waiting");
    cx.run_until_parked();

    let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
    assert_ne!(again, view);
    assert_eq!(
        reply_box(&again, "PRRT_1", cx),
        ("Fixed. And another thing".to_string(), true)
    );
    assert_eq!(comments_of(&again, "PRRT_1", cx).len(), 2);
}

#[gpui::test]
async fn reply_drafts_outlast_a_change_of_the_sign_in(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![
        thread("PRRT_1"),
        thread_from("PRRT_2", "2026-11-01T00:00:00Z", true),
    ]));
    let (workspace, view, cx) = opened(&fake, cx).await;
    write_reply(&view, "PRRT_1", "Half a reply", cx);
    view.update(cx, |view, cx| view.toggle_review_thread("PRRT_2", cx));
    write_reply(&view, "PRRT_2", "Put aside", cx);
    view.update(cx, |view, cx| view.close_reply("PRRT_2", cx));

    let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});

    assert_ne!(again, view, "nothing is on its way");
    assert_eq!(
        reply_box(&again, "PRRT_1", cx),
        ("Half a reply".to_string(), true)
    );
    assert_eq!(
        reply_box(&again, "PRRT_2", cx),
        ("Put aside".to_string(), false),
        "a closed box keeps its text for when it opens again"
    );
    let folded = shown_threads(&again, cx)
        .into_iter()
        .find(|(id, _)| id == "PRRT_2")
        .map(|(_, folded)| folded);
    assert_eq!(folded, Some(false), "the thread stays open over its draft");
    comments_of(&again, "PRRT_2", cx);
    send_reply(&again, "PRRT_1", cx);
    cx.run_until_parked();
    assert_eq!(
        fake.writes(),
        [FakeWrite::ReplyToReviewThread(
            "PRRT_1".to_string(),
            "Half a reply".to_string()
        )]
    );
}

/// Pull request 7 with a second comment, a thread and a changed file, so
/// that every kind of write is offered.
fn fake_with_every_write() -> FakeGithubBackend {
    let mut details = details(7);
    details.pull_request.is_draft = false;
    details.files = vec![ChangedFile {
        path: "src/lib.rs".to_string(),
        additions: 1,
        deletions: 0,
        change: FileChange::Modified,
        viewed: ViewedState::Unviewed,
    }];
    fake_with(vec![thread("PRRT_1")])
        .with_pull_request_details(&repository(), details)
        .with_comment(&repository(), 7, comment(2))
        .with_reactions("IC_2", hearts_by_others(1))
}

async fn a_tab_is_kept_while(
    cx: &mut TestAppContext,
    write: impl FnOnce(&mut PullRequestDetailView, &mut Window, &mut Context<PullRequestDetailView>),
) {
    let fake = Arc::new(fake_with_every_write());
    let (workspace, view, cx) = opened(&fake, cx).await;

    let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, write);
    assert_eq!(again, view, "the write is still on its way");
    assert_eq!(fake.writes().len(), 1, "{:?}", fake.writes());

    let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
    assert_ne!(again, view, "answered, nothing is waited for");
}

#[gpui::test]
async fn a_tab_whose_reaction_is_on_its_way_is_not_replaced(cx: &mut TestAppContext) {
    a_tab_is_kept_while(cx, |view, _, cx| view.toggle_reaction("IC_1", HEART, cx)).await;
}

#[gpui::test]
async fn a_tab_marking_a_file_viewed_is_not_replaced(cx: &mut TestAppContext) {
    a_tab_is_kept_while(cx, |view, _, cx| {
        view.set_file_viewed("src/lib.rs", true, cx)
    })
    .await;
}

#[gpui::test]
async fn a_tab_resolving_a_thread_is_not_replaced(cx: &mut TestAppContext) {
    a_tab_is_kept_while(cx, |view, _, cx| {
        view.set_review_thread_resolved("PRRT_1", true, cx)
    })
    .await;
}

#[gpui::test]
async fn a_tab_changing_the_pull_requests_state_is_not_replaced(cx: &mut TestAppContext) {
    a_tab_is_kept_while(cx, |view, _, cx| view.convert_to_draft(cx)).await;
}

/// A refusal shown in the tab before it closed is not said again, but the
/// same words about a reaction still on its way are.
#[gpui::test]
async fn closing_the_tab_does_not_drop_a_reaction_on_its_way(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with_every_write());
    let (workspace, view, cx) = opened(&fake, cx).await;
    fake.set_failure(Some(refusal()));
    toggle_heart(&view, "IC_1", cx);
    cx.run_until_parked();
    assert!(reaction_error(&view, "IC_1", cx).is_some());
    let release = fake.hold_next_review_write();

    let closed = close_the_tab_after(&workspace, view, cx, |view, _, cx| {
        view.toggle_reaction("IC_2", HEART, cx)
    });
    fake.set_failure(None);
    cx.run_until_parked();
    assert!(
        closed.upgrade().is_some(),
        "the reaction is still on its way"
    );
    release.send(()).expect("still waiting");
    cx.run_until_parked();

    assert_eq!(
        said(&workspace, cx),
        [notice(format!(
            "octo/repo#7: Could not add the reaction: {}",
            refusal()
        ))]
    );
    assert!(closed.upgrade().is_none());
}

#[gpui::test]
async fn what_a_closed_tab_could_not_mark_viewed_is_said(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with_every_write());
    let (workspace, view, cx) = opened(&fake, cx).await;
    fake.set_failure(Some(refusal()));
    let release = fake.hold_next_review_write();

    let closed = close_the_tab_after(&workspace, view, cx, |view, _, cx| {
        view.set_file_viewed("src/lib.rs", true, cx)
    });
    cx.run_until_parked();
    assert!(closed.upgrade().is_some(), "the mark is still on its way");
    release.send(()).expect("still waiting");
    cx.run_until_parked();

    assert_eq!(
        said(&workspace, cx),
        [notice(format!(
            "octo/repo#7: Could not mark the file: {}",
            refusal()
        ))]
    );
    assert!(closed.upgrade().is_none());
}

fn lost_answer() -> GithubError {
    GithubError::OutcomeUnknown {
        message: "no answer".to_string(),
    }
}

/// Sent again from the new tab without a word, a reply GitHub may have all
/// the same would be posted twice.
#[gpui::test]
async fn a_reply_that_may_have_been_posted_says_so_in_the_new_tab_too(cx: &mut TestAppContext) {
    let fake = Arc::new(fake_with(vec![thread("PRRT_1"), thread("PRRT_2")]));
    let (workspace, view, cx) = opened(&fake, cx).await;
    for (thread_id, failure) in [("PRRT_1", lost_answer()), ("PRRT_2", refusal())] {
        write_reply(&view, thread_id, "A long answer", cx);
        fake.set_failure(Some(failure));
        send_reply(&view, thread_id, cx);
        cx.run_until_parked();
    }
    fake.set_failure(None);
    let warning = thread_error(&view, "PRRT_1", cx).expect("the reason is shown");
    assert!(warning.contains("may already have applied"), "{warning}");
    // Pressed again once signed out, the warning is off the screen but no
    // less true.
    cx.update(|_, cx| end_test_session(cx));
    send_reply(&view, "PRRT_1", cx);

    let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
    assert_ne!(again, view);
    assert_eq!(thread_error(&again, "PRRT_1", cx), Some(warning.clone()));
    assert_eq!(
        thread_error(&again, "PRRT_2", cx),
        None,
        "a refused reply was not posted"
    );

    cx.update(|_, cx| release_session(view.entity_id(), cx));
    let third = reopen_under_a_new_sign_in_after(&workspace, &again, &fake, cx, |_, _, _| {});
    assert_ne!(third, again);
    assert_eq!(thread_error(&third, "PRRT_1", cx), Some(warning));

    send_reply(&third, "PRRT_1", cx);
    cx.run_until_parked();
    assert_eq!(thread_error(&third, "PRRT_1", cx), None, "sent after all");
}

#[gpui::test]
async fn a_comment_that_may_have_been_posted_says_so_in_the_new_tab_too(cx: &mut TestAppContext) {
    for (failure, is_in_doubt) in [(lost_answer(), true), (refusal(), false)] {
        let fake = Arc::new(fake_with(Vec::new()));
        let (workspace, view, cx) = opened(&fake, cx).await;
        fake.set_failure(Some(failure));
        view.update_in(cx, |view, window, cx| {
            let editor = view.comment_editor(window, cx);
            editor.update(cx, |editor, cx| editor.set_text("On my way", window, cx));
            view.send_comment(window, cx);
        });
        cx.run_until_parked();
        fake.set_failure(None);
        let shown = view.read_with(cx, |view, _| view.comment_error().map(str::to_string));
        assert!(shown.is_some());

        let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
        assert_ne!(again, view);
        assert_eq!(
            again.read_with(cx, |view, _| view.comment_error().map(str::to_string)),
            shown.filter(|_| is_in_doubt)
        );
    }
}

/// How the second try of a send whose first answer was lost goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    Refused,
    SignedOut,
    Sent,
}

/// Only GitHub having the text settles whether the lost first try posted it.
#[gpui::test]
async fn a_replys_doubt_outlasts_a_retry_that_does_not_go_through(cx: &mut TestAppContext) {
    for retry in [Retry::Refused, Retry::SignedOut, Retry::Sent] {
        let fake = Arc::new(fake_with(vec![thread("PRRT_1")]));
        let (workspace, view, cx) = opened(&fake, cx).await;
        write_reply(&view, "PRRT_1", "A long answer", cx);
        fake.set_failure(Some(lost_answer()));
        send_reply(&view, "PRRT_1", cx);
        cx.run_until_parked();
        let warning = thread_error(&view, "PRRT_1", cx).expect("the reason is shown");
        fake.set_failure((retry == Retry::Refused).then(refusal));
        if retry == Retry::SignedOut {
            cx.update(|_, cx| end_test_session(cx));
        }
        send_reply(&view, "PRRT_1", cx);
        cx.run_until_parked();
        fake.set_failure(None);
        if retry == Retry::Sent {
            write_reply(&view, "PRRT_1", "Another thought", cx);
        }
        let shown = thread_error(&view, "PRRT_1", cx);

        let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
        assert_ne!(again, view);
        assert_eq!(
            thread_error(&again, "PRRT_1", cx),
            (retry != Retry::Sent).then(|| warning.clone()),
            "{retry:?}"
        );
        assert_says_both(retry, shown, &warning);
    }
}

#[gpui::test]
async fn a_comments_doubt_outlasts_a_retry_that_does_not_go_through(cx: &mut TestAppContext) {
    for retry in [Retry::Refused, Retry::SignedOut, Retry::Sent] {
        let fake = Arc::new(fake_with(Vec::new()));
        let (workspace, view, cx) = opened(&fake, cx).await;
        let comment_error = |view: &Entity<PullRequestDetailView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.comment_error().map(str::to_string))
        };
        let type_comment = |text: &str, cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                let editor = view.comment_editor(window, cx);
                editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
            });
        };
        let send = |cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| view.send_comment(window, cx));
            cx.run_until_parked();
        };
        type_comment("On my way", cx);
        fake.set_failure(Some(lost_answer()));
        send(cx);
        let warning = comment_error(&view, cx).expect("the reason is shown");
        fake.set_failure((retry == Retry::Refused).then(refusal));
        if retry == Retry::SignedOut {
            cx.update(|_, cx| end_test_session(cx));
        }
        send(cx);
        fake.set_failure(None);
        if retry == Retry::Sent {
            type_comment("Another thought", cx);
        }
        let shown = comment_error(&view, cx);

        let again = reopen_under_a_new_sign_in_after(&workspace, &view, &fake, cx, |_, _, _| {});
        assert_ne!(again, view);
        assert_eq!(
            comment_error(&again, cx),
            (retry != Retry::Sent).then(|| warning.clone()),
            "{retry:?}"
        );
        assert_says_both(retry, shown, &warning);
    }
}

/// The tab the retry was made in says why it failed and, beside that, that
/// the text may be there already.
fn assert_says_both(retry: Retry, shown: Option<String>, warning: &str) {
    let reason = match retry {
        Retry::Refused => "Resource not accessible",
        Retry::SignedOut => "reopen",
        Retry::Sent => return assert_eq!(shown, None),
    };
    let shown = shown.expect("the reason is shown");
    assert!(shown.contains(reason), "{shown}");
    assert!(shown.contains(warning), "{shown}");
}
