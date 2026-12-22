use std::sync::PoisonError;

use futures::executor::block_on;
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::backend::GithubBackend;
use crate::error::GithubError;
use crate::fake_backend::{FakeGithubBackend, FakeWrite, fake_pull_request};
use crate::fake_reviews::{fake_review_thread, fake_review_thread_comment};
use crate::graphql_reviews::{parse_reactions, parse_review_thread};
use crate::model::RepositoryId;
use crate::pull_request_tests::recording_backend;
use crate::pull_requests::NewPullRequest;
use crate::reviews::{ReactionContent, ReactionCount, Reactions};

fn repository() -> RepositoryId {
    RepositoryId::new("octo", "repo").expect("a valid repository")
}

fn comment_json(id: &str, author: Value) -> Value {
    json!({
        "id": id, "author": author, "body": "Why?", "createdAt": "2026-11-01T00:00:00Z",
        "state": "SUBMITTED", "viewerCanReact": true,
        "reactionGroups": [
            {"content": "EYES", "viewerHasReacted": false, "reactors": {"totalCount": 0}},
            {"content": "HEART", "viewerHasReacted": true, "reactors": {"totalCount": 2}},
            {"content": "THUMBS_UP", "viewerHasReacted": false, "reactors": {"totalCount": 1}},
            {"content": "NEW_ONE", "viewerHasReacted": false, "reactors": {"totalCount": 9}}
        ]
    })
}

fn thread_json(line: Value, comments: Value) -> Value {
    json!({
        "id": "PRRT_1", "path": "src/lib.rs", "line": line, "isOutdated": false,
        "isResolved": false, "viewerCanReply": true, "viewerCanResolve": true,
        "viewerCanUnresolve": false,
        "comments": comments,
        "latestComment": {"nodes": [{"createdAt": "2026-11-09T00:00:00Z"}]}
    })
}

#[test]
fn a_thread_reads_its_place_its_comments_and_what_the_viewer_may_do() {
    let author =
        json!({"__typename": "Bot", "login": "reviewer", "avatarUrl": "https://a.example/1"});
    let comments = json!({"totalCount": 42, "nodes": [comment_json("PRRC_1", author)]});
    let thread = parse_review_thread(&thread_json(json!(12), comments)).expect("parses");
    assert_eq!(thread.path, "src/lib.rs");
    assert_eq!(thread.line, Some(12));
    assert!(thread.viewer_can_reply && thread.viewer_can_resolve);
    assert!(!thread.viewer_can_unresolve);
    assert_eq!(thread.comments_total, 42, "those left out are counted");
    assert_eq!(
        thread.latest_comment_at.as_deref(),
        Some("2026-11-09T00:00:00Z"),
        "the newest reply counts even when it is not on the first page"
    );
    let comment = &thread.comments[0];
    assert_eq!(comment.author.as_deref(), Some("reviewer"));
    assert!(comment.author_is_bot);
    assert!(!comment.is_pending);
    assert_eq!(
        comment.reactions.counts,
        vec![
            ReactionCount {
                content: ReactionContent::ThumbsUp,
                count: 1,
                viewer_reacted: false
            },
            ReactionCount {
                content: ReactionContent::Heart,
                count: 2,
                viewer_reacted: true
            },
        ],
        "in GitHub's order, without the empty and the unknown ones"
    );
}

#[test]
fn a_thread_without_a_line_an_author_or_reactions_still_reads() {
    let mut comment = comment_json("PRRC_1", Value::Null);
    comment["reactionGroups"] = Value::Null;
    comment["state"] = json!("PENDING");
    let mut thread = thread_json(
        Value::Null,
        json!({"totalCount": 1, "nodes": [null, comment]}),
    );
    thread["isOutdated"] = json!(true);
    thread["latestComment"] = Value::Null;
    let thread = parse_review_thread(&thread).expect("parses");
    assert_eq!(thread.line, None);
    assert!(thread.is_outdated);
    assert_eq!(thread.comments.len(), 1);
    assert_eq!(thread.comments[0].author, None);
    assert_eq!(thread.comments[0].author_avatar_url, None);
    assert!(thread.comments[0].is_pending);
    assert_eq!(thread.comments[0].reactions.counts, Vec::new());
    assert_eq!(
        thread.latest_comment_at.as_deref(),
        Some("2026-11-01T00:00:00Z")
    );

    let empty = parse_review_thread(&thread_json(Value::Null, Value::Null)).expect("parses");
    assert!(empty.comments.is_empty());
    assert_eq!(empty.comments_total, 0);
}

#[test]
fn a_subject_that_says_nothing_about_reactions_cannot_be_reacted_to() {
    assert_eq!(parse_reactions(&json!({})), Reactions::default());
    assert!(!Reactions::default().viewer_can_react);
}

fn count(content: ReactionContent, count: u64, viewer_reacted: bool) -> ReactionCount {
    ReactionCount {
        content,
        count,
        viewer_reacted,
    }
}

#[test]
fn the_viewers_own_reaction_is_counted_once_and_leaves_with_the_last_one() {
    let mut reactions = Reactions {
        viewer_can_react: true,
        counts: vec![count(ReactionContent::Heart, 2, false)],
    };
    reactions.set_viewer_reacted(ReactionContent::Heart, true);
    reactions.set_viewer_reacted(ReactionContent::Heart, true);
    assert_eq!(
        reactions.counts,
        vec![count(ReactionContent::Heart, 3, true)]
    );
    reactions.set_viewer_reacted(ReactionContent::ThumbsUp, true);
    assert_eq!(
        reactions.counts,
        vec![
            count(ReactionContent::ThumbsUp, 1, true),
            count(ReactionContent::Heart, 3, true)
        ]
    );
    reactions.set_viewer_reacted(ReactionContent::ThumbsUp, false);
    reactions.set_viewer_reacted(ReactionContent::ThumbsUp, false);
    reactions.set_viewer_reacted(ReactionContent::Heart, false);
    assert_eq!(
        reactions.counts,
        vec![count(ReactionContent::Heart, 2, false)]
    );
}

#[gpui::test]
async fn review_threads_are_read_a_page_at_a_time(cx: &mut TestAppContext) {
    let page = |threads: Value, next: Value| {
        json!({"data": {"repository": {"pullRequest": {"reviewThreads": {
            "nodes": threads,
            "pageInfo": {"hasNextPage": !next.is_null(), "endCursor": next}
        }}}}})
    };
    let comments = json!({"totalCount": 0, "nodes": []});
    let (backend, sent) = recording_backend(
        vec![
            page(json!([thread_json(json!(1), comments)]), json!("CURSOR")),
            page(json!([]), Value::Null),
            json!({"data": {"repository": {"pullRequest": null}}}),
        ],
        cx,
    );
    let first = backend
        .list_review_threads(&repository(), 7, None)
        .await
        .expect("the first page");
    assert_eq!(first.items.len(), 1);
    let second = backend
        .list_review_threads(&repository(), 7, first.next_cursor)
        .await
        .expect("the second page");
    assert_eq!(second.next_cursor, None);
    let missing = backend.list_review_threads(&repository(), 8, None).await;
    assert_eq!(missing.err(), Some(GithubError::NotFound));
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(sent[0]["variables"]["number"], json!(7));
    assert_eq!(sent[0]["variables"]["after"], Value::Null);
    assert_eq!(sent[1]["variables"]["after"], json!("CURSOR"));
}

#[gpui::test]
async fn a_reply_is_sent_to_its_thread_and_read_back(cx: &mut TestAppContext) {
    let author = json!({"__typename": "User", "login": "octocat", "avatarUrl": null});
    let answer = json!({"data": {"addPullRequestReviewThreadReply": {
        "comment": comment_json("PRRC_2", author)
    }}});
    let (backend, sent) = recording_backend(vec![answer], cx);
    let reply = backend
        .reply_to_review_thread("PRRT_1".to_string(), "Fixed".to_string())
        .await
        .expect("sent");
    assert_eq!(reply.id, "PRRC_2");
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(
        sent[0]["variables"],
        json!({"threadId": "PRRT_1", "body": "Fixed"})
    );
}

#[gpui::test]
async fn resolving_and_reacting_send_the_mutation_that_was_asked_for(cx: &mut TestAppContext) {
    let done = |name: &str| json!({"data": {name: {"clientMutationId": null}}});
    let (backend, sent) = recording_backend(
        vec![
            done("resolveReviewThread"),
            done("unresolveReviewThread"),
            done("addReaction"),
            done("removeReaction"),
        ],
        cx,
    );
    let thread = || "PRRT_1".to_string();
    let subject = || "IC_1".to_string();
    backend
        .set_review_thread_resolved(thread(), true)
        .await
        .expect("resolved");
    backend
        .set_review_thread_resolved(thread(), false)
        .await
        .expect("unresolved");
    backend
        .add_reaction(subject(), ReactionContent::ThumbsUp)
        .await
        .expect("added");
    backend
        .remove_reaction(subject(), ReactionContent::Eyes)
        .await
        .expect("removed");
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let expected = [
        ("resolveReviewThread(", json!({"threadId": "PRRT_1"})),
        ("unresolveReviewThread(", json!({"threadId": "PRRT_1"})),
        (
            "addReaction(",
            json!({"subjectId": "IC_1", "content": "THUMBS_UP"}),
        ),
        (
            "removeReaction(",
            json!({"subjectId": "IC_1", "content": "EYES"}),
        ),
    ];
    assert_eq!(sent.len(), expected.len());
    for (request, (mutation, variables)) in sent.iter().zip(expected) {
        assert!(
            request["query"]
                .as_str()
                .is_some_and(|query| query.contains(&format!("  {mutation}"))),
            "{mutation}: {request}"
        );
        assert_eq!(request["variables"], variables);
    }
}

#[gpui::test]
async fn a_comment_deleted_meanwhile_does_not_hide_the_others_reactions(cx: &mut TestAppContext) {
    let author = json!({"__typename": "User", "login": "octocat"});
    let answer = json!({
        "data": {"nodes": [null, comment_json("IC_2", author)]},
        "errors": [{
            "type": "NOT_FOUND", "path": ["nodes", 0],
            "message": "Could not resolve to a node with the global id of 'IC_1'"
        }]
    });
    let (backend, sent) = recording_backend(vec![answer], cx);
    let reactions = backend
        .reactions(vec!["IC_1".to_string(), "IC_2".to_string()])
        .await
        .expect("the rest is kept");
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions["IC_2"].counts.len(), 2);
    assert_eq!(
        backend.reactions(Vec::new()).await,
        Ok(Default::default()),
        "nothing to ask for"
    );
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["variables"], json!({"ids": ["IC_1", "IC_2"]}));
}

fn fake_with_a_thread() -> FakeGithubBackend {
    let thread = fake_review_thread(
        "PRRT_1",
        "src/lib.rs",
        vec![fake_review_thread_comment("PRRC_1", "Why?")],
    );
    FakeGithubBackend::new()
        .with_pull_request(&repository(), fake_pull_request(7, "Fix"))
        .with_review_thread(&repository(), 7, thread)
}

fn only_thread(backend: &FakeGithubBackend) -> crate::reviews::ReviewThread {
    block_on(backend.list_review_threads(&repository(), 7, None))
        .expect("read")
        .items
        .remove(0)
}

#[test]
fn the_fake_keeps_replies_resolutions_and_reactions() {
    let backend = fake_with_a_thread();
    let reply = block_on(backend.reply_to_review_thread("PRRT_1".to_string(), "Fixed".to_string()))
        .expect("sent");
    assert_eq!(reply.author.as_deref(), Some("octocat"));
    block_on(backend.set_review_thread_resolved("PRRT_1".to_string(), true)).expect("resolved");
    for subject in ["PRRC_1", "PR_7"] {
        block_on(backend.add_reaction(subject.to_string(), ReactionContent::Rocket))
            .expect("reacted");
    }
    let thread = only_thread(&backend);
    assert!(thread.is_resolved);
    assert_eq!(thread.comments.len(), 2);
    assert_eq!(thread.latest_comment_at, Some(reply.created_at));
    let rocket = vec![count(ReactionContent::Rocket, 1, true)];
    assert_eq!(thread.comments[0].reactions.counts, rocket);
    let details = block_on(backend.pull_request_details(&repository(), 7)).expect("read");
    assert_eq!(details.reactions.counts, rocket);
    block_on(backend.remove_reaction("PRRC_1".to_string(), ReactionContent::Rocket))
        .expect("taken back");
    assert_eq!(
        only_thread(&backend).comments[0].reactions.counts,
        Vec::new()
    );
    assert_eq!(
        backend.writes(),
        vec![
            FakeWrite::ReplyToReviewThread("PRRT_1".to_string(), "Fixed".to_string()),
            FakeWrite::SetReviewThreadResolved("PRRT_1".to_string(), true),
            FakeWrite::AddReaction("PRRC_1".to_string(), ReactionContent::Rocket),
            FakeWrite::AddReaction("PR_7".to_string(), ReactionContent::Rocket),
            FakeWrite::RemoveReaction("PRRC_1".to_string(), ReactionContent::Rocket),
        ]
    );
}

#[test]
fn the_fake_refuses_what_github_refuses() {
    let mut locked = fake_review_thread("PRRT_1", "a.rs", Vec::new());
    locked.viewer_can_reply = false;
    locked.viewer_can_resolve = false;
    let backend = FakeGithubBackend::new().with_review_thread(&repository(), 7, locked);
    let reply = block_on(backend.reply_to_review_thread("PRRT_1".to_string(), "Hi".to_string()));
    assert!(matches!(reply, Err(GithubError::Forbidden { .. })));
    let resolved = block_on(backend.set_review_thread_resolved("PRRT_1".to_string(), true));
    assert!(matches!(resolved, Err(GithubError::Forbidden { .. })));
    let gone = block_on(backend.add_reaction("IC_404".to_string(), ReactionContent::Eyes));
    assert_eq!(gone, Err(GithubError::NotFound));
}

fn new_pull_request(head: &str, base: &str) -> NewPullRequest {
    NewPullRequest {
        title: "Fix".to_string(),
        body: "Body".to_string(),
        head: head.to_string(),
        head_repository: None,
        base: base.to_string(),
        draft: true,
    }
}

#[test]
fn the_fake_opens_one_pull_request_from_a_head_to_a_base() {
    let backend =
        FakeGithubBackend::new().with_pull_request(&repository(), fake_pull_request(7, "Other"));
    let created =
        block_on(backend.create_pull_request(&repository(), new_pull_request("fix", "main")))
            .expect("created");
    assert_eq!(created.number, 8);
    assert_eq!(created.url, "https://github.com/octo/repo/pull/8");
    let found = |owner: &str, branch: &str| {
        let head = RepositoryId::new(owner, "repo").expect("a valid repository");
        let found = backend.open_pull_requests_for(&repository(), &head, branch);
        block_on(found).expect("read")
    };
    assert_eq!(found("Octo", "fix"), [created]);
    assert_eq!(found("someone", "fix"), [], "a fork's branch of that name");
    let again =
        block_on(backend.create_pull_request(&repository(), new_pull_request("octo:fix", "main")));
    assert!(matches!(again, Err(GithubError::Rejected { .. })));
    let fork = block_on(
        backend.create_pull_request(&repository(), new_pull_request("someone:fix", "main")),
    )
    .expect("another head");
    assert_eq!(found("someone", "fix"), std::slice::from_ref(&fork));
    let details = block_on(backend.pull_request_details(&repository(), fork.number)).expect("read");
    assert!(details.pull_request.is_cross_repository);
    assert!(details.pull_request.is_draft);
    assert_eq!(details.body, "Body");
    assert_eq!(details.head_repository.as_deref(), Some("someone/repo"));
    block_on(backend.close_pull_request(details.pull_request.id)).expect("closed");
    assert_eq!(found("someone", "fix"), [], "only an open one counts");
}

#[test]
fn the_fakes_default_branch_is_main_unless_told() {
    let backend = FakeGithubBackend::new();
    assert_eq!(
        block_on(backend.default_branch(&repository())),
        Ok("main".to_string())
    );
    let backend = backend.with_default_branch(&repository(), "trunk");
    assert_eq!(
        block_on(backend.default_branch(&repository())),
        Ok("trunk".to_string())
    );
}
