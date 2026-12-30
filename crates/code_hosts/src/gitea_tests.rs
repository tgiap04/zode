use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::connection::HostKind;
use crate::error::HostError;
use crate::model::{
    CheckState, FileDiff, LineComment, MergeMethod, MergeOutcome, NewReview, ReviewQuery,
    ReviewScope, ReviewState, Verdict,
};
use crate::remote::ProjectPath;
use crate::test_support::{SECRET, Server, assert_hidden, host, project, route, routes};

const KIND: HostKind = HostKind::Gitea;
const BASE: &str = "/gitea/api/v1/repos/dana/app";

fn app() -> ProjectPath {
    project(KIND, "dana/app")
}

fn viewer() -> Value {
    json!({ "id": 1, "login": "dana", "full_name": "Dana D" })
}

fn pull(state: &str, merged: bool, head: &str) -> Value {
    json!({
        "number": 3, "title": "Fix login", "state": state, "merged": merged, "draft": false,
        "body": "Because.", "mergeable": true,
        "user": { "login": "sam", "full_name": "" },
        "head": { "ref": "fix", "sha": head, "repo": { "full_name": "dana/app" } },
        "base": { "ref": "main" },
        "updated_at": "2026-12-01T10:00:00Z",
        "html_url": "https://git.acme.test/gitea/dana/app/pulls/3",
        "requested_reviewers": [ { "id": 9, "login": "robin" } ],
    })
}

fn review(id: u64, user: u64, login: &str, state: &str) -> Value {
    json!({ "id": id, "user": { "id": user, "login": login }, "state": state,
            "body": "", "dismissed": false, "comments_count": 0,
            "submitted_at": "2026-12-01T11:00:00Z" })
}

#[gpui::test]
async fn closed_pull_requests_are_told_from_merged_ones(cx: &mut TestAppContext) {
    let server = Server::default();
    let next = vec![(
        "link",
        "<https://git.acme.test/gitea/api/v1/x?page=2>; rel=\"next\"".to_string(),
    )];
    server
        // A page with nothing to show reads the next by itself.
        .answer_text(200, next, json!([pull("closed", false, "a")]).to_string())
        .answer(200, json!([pull("closed", true, "a")]));
    let page = host(KIND, &server, cx)
        .reviews(
            app(),
            ReviewQuery {
                state: ReviewState::Merged,
                scope: ReviewScope::All,
            },
            None,
        )
        .await
        .expect("read");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].state, ReviewState::Merged);
    assert_eq!(page.items[0].author, "sam");
    assert_eq!(page.next, None);
    assert_eq!(
        routes(&server),
        [
            format!("GET {BASE}/pulls?state=closed&sort=recentupdate&limit=30&page=1"),
            format!("GET {BASE}/pulls?state=closed&sort=recentupdate&limit=30&page=2"),
        ]
    );
    assert_eq!(server.sent()[0].authorization, format!("token {SECRET}"));
}

#[gpui::test]
async fn mine_and_to_review_go_through_the_search(cx: &mut TestAppContext) {
    let found = |repository: &str| {
        json!({ "number": 5, "title": "T", "state": "open", "user": { "login": "sam" },
                "updated_at": "x", "repository": { "full_name": repository },
                "pull_request": { "merged": false, "draft": true } })
    };
    for (scope, parameter) in [
        (ReviewScope::Mine, "created=true"),
        (ReviewScope::ToReview, "review_requested=true"),
    ] {
        let server = Server::default();
        server.answer(200, json!([found("dana/other"), found("Dana/App")]));
        let page = host(KIND, &server, cx)
            .reviews(
                app(),
                ReviewQuery {
                    state: ReviewState::Open,
                    scope,
                },
                None,
            )
            .await
            .expect("read");
        assert_eq!(page.items.len(), 1);
        assert!(page.items[0].draft);
        assert_eq!(
            route(&server.sent()[0]),
            format!(
                "GET /gitea/api/v1/repos/issues/search?type=pulls&state=open&owner=dana&{parameter}&limit=30&page=1"
            )
        );
    }
}

#[gpui::test]
async fn a_pull_request_with_its_latest_reviews(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull("open", false, "abc"))
        .answer(
            200,
            json!([
                review(1, 1, "dana", "REQUEST_CHANGES"),
                review(2, 1, "dana", "APPROVED"),
                review(3, 2, "kim", "COMMENT"),
            ]),
        )
        .answer(
            200,
            json!({ "allow_merge_commits": true, "allow_squash_merge": true,
                    "allow_rebase": false, "default_merge_style": "squash",
                    "permissions": { "push": true } }),
        )
        .answer(200, viewer());
    let detail = host(KIND, &server, cx)
        .review(app(), 3)
        .await
        .expect("read");
    assert!(detail.approved_by_me);
    assert_eq!(
        detail
            .reviewers
            .iter()
            .map(|reviewer| (reviewer.name.as_str(), reviewer.verdict))
            .collect::<Vec<_>>(),
        [
            ("dana", Verdict::Approved),
            ("kim", Verdict::Commented),
            ("robin", Verdict::Waiting),
        ]
    );
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Squash, MergeMethod::MergeCommit]
    );
}

#[gpui::test]
async fn comments_of_the_conversation_and_of_reviews(cx: &mut TestAppContext) {
    let mut reviewed = review(7, 2, "kim", "COMMENT");
    reviewed["body"] = json!("Looks close.");
    reviewed["comments_count"] = json!(1);
    let server = Server::default();
    server
        .answer(
            200,
            json!([ { "id": 1, "body": "First", "user": { "login": "sam" },
                      "created_at": "2026-12-01T09:00:00Z" } ]),
        )
        .answer(200, json!([reviewed]))
        .answer(
            200,
            json!([ { "id": 2, "body": "Here", "user": { "login": "kim" }, "path": "a.rs",
                      "position": 4, "created_at": "2026-12-01T12:00:00Z" } ]),
        );
    let comments = host(KIND, &server, cx)
        .comments(app(), 3, None)
        .await
        .expect("read")
        .items;
    assert_eq!(
        comments
            .iter()
            .map(|comment| (comment.body.as_str(), comment.place.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("First", None),
            ("Looks close.", None),
            ("Here", Some("a.rs:4"))
        ]
    );
    assert_eq!(
        route(&server.sent()[2]),
        format!("GET {BASE}/pulls/3/reviews/7/comments")
    );
}

#[gpui::test]
async fn statuses_link_back_to_the_server(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, pull("open", false, "abc")).answer(
        200,
        json!({ "statuses": [
            { "context": "actions", "status": "success",
              "target_url": "/gitea/dana/app/actions/runs/1" },
            { "context": "ci", "status": "warning", "target_url": "https://ci.acme.test/2" },
            { "context": "x", "status": "error", "target_url": "" },
        ] }),
    );
    let checks = host(KIND, &server, cx)
        .checks(app(), 3)
        .await
        .expect("read");
    assert_eq!(
        checks
            .iter()
            .map(|check| (check.state, check.url.as_deref()))
            .collect::<Vec<_>>(),
        [
            (
                CheckState::Passed,
                Some("https://git.acme.test/gitea/dana/app/actions/runs/1")
            ),
            (CheckState::Skipped, Some("https://ci.acme.test/2")),
            (CheckState::Failed, None),
        ]
    );
    assert_eq!(
        route(&server.sent()[1]),
        format!("GET {BASE}/commits/abc/status?limit=30&page=1")
    );
}

#[gpui::test]
async fn a_failed_status_on_a_later_page_is_seen(cx: &mut TestAppContext) {
    let statuses = |state: &str, count: usize| {
        json!({ "statuses": vec![json!({ "context": "ci", "status": state }); count] }).to_string()
    };
    let total = |total: &str| vec![("x-total-count", total.to_string())];
    for headers in [Vec::new(), total("31")] {
        let server = Server::default();
        server
            .answer(200, pull("open", false, "abc"))
            .answer_text(200, headers.clone(), statuses("success", 30))
            .answer_text(200, headers, statuses("failure", 1));
        let checks = host(KIND, &server, cx)
            .checks(app(), 3)
            .await
            .expect("read");
        assert_eq!(checks.len(), 31);
        assert_eq!(checks[30].state, CheckState::Failed);
        assert_eq!(server.sent().len(), 3);
    }
}

#[gpui::test]
async fn checks_that_are_not_listed_are_told_of(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, pull("open", false, "abc"));
    let passed = vec![json!({ "context": "ci", "status": "success" }); 30];
    let page = json!({ "statuses": passed }).to_string();
    for _ in 0..10 {
        let total = vec![("x-total-count", "301".to_string())];
        server.answer_text(200, total, page.clone());
    }
    let checks = host(KIND, &server, cx)
        .checks(app(), 3)
        .await
        .expect("read");
    assert_eq!(checks.len(), 301);
    assert_eq!(checks[0].state, CheckState::Running);
    assert!(checks[0].name.contains("more checks"), "{checks:?}");
}

#[gpui::test]
async fn pages_are_counted_when_nothing_links_to_the_next(cx: &mut TestAppContext) {
    let mut others = vec![pull("open", false, "abc"); 30];
    for other in &mut others {
        other["head"]["ref"] = json!("other");
    }
    let others = json!(others).to_string();
    let total = vec![("x-total-count", "31".to_string())];

    let server = Server::default();
    server
        .answer_text(200, total.clone(), others.clone())
        .answer(200, json!([pull("open", false, "abc")]));
    let found = host(KIND, &server, cx)
        .open_review(app(), None, "fix".to_string(), "main".to_string())
        .await
        .expect("read");
    assert!(found.is_some(), "it is on the second page");

    // The last page says so with a link back.
    let back = vec![
        ("x-total-count", "31".to_string()),
        ("link", "<https://x/?page=1>; rel=\"prev\"".to_string()),
    ];
    for (headers, next) in [(total, Some("2")), (back, None)] {
        let server = Server::default();
        server.answer_text(200, headers, others.clone());
        let query = ReviewQuery {
            state: ReviewState::Open,
            scope: ReviewScope::All,
        };
        let page = host(KIND, &server, cx)
            .reviews(app(), query, None)
            .await
            .expect("read");
        assert_eq!(page.next.as_deref(), next);
    }
}

#[gpui::test]
async fn files_come_from_the_whole_diff(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer_text(
        200,
        Vec::new(),
        "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n",
    );
    let files = host(KIND, &server, cx)
        .files(app(), 3, None)
        .await
        .expect("read")
        .items;
    assert_eq!(
        files[0].diff,
        FileDiff::Patch("@@ -1 +1 @@\n-x\n+y\n".to_string())
    );
    assert_eq!(routes(&server), [format!("GET {BASE}/pulls/3.diff")]);
}

#[gpui::test]
async fn a_merge_sends_the_head_and_a_moved_one_is_said(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer_text(200, Vec::new(), "");
    let outcome = host(KIND, &server, cx)
        .merge(app(), 3, MergeMethod::RebaseMerge, "abc".to_string())
        .await
        .expect("merged");
    assert_eq!(outcome, MergeOutcome::Merged);
    assert_eq!(
        route(&server.sent()[0]),
        format!("POST {BASE}/pulls/3/merge")
    );
    assert_eq!(
        server.sent()[0].body,
        json!({ "Do": "rebase-merge", "head_commit_id": "abc" })
    );

    let server = Server::default();
    server.answer(409, json!({ "message": "head out of date" }));
    let error = host(KIND, &server, cx)
        .merge(app(), 3, MergeMethod::Squash, "old".to_string())
        .await
        .expect_err("moved");
    assert!(error.to_string().contains("New commits"), "{error}");

    let server = Server::default();
    server.answer(405, json!({ "message": format!("not allowed {SECRET}") }));
    let error = host(KIND, &server, cx)
        .merge(app(), 3, MergeMethod::Squash, "abc".to_string())
        .await
        .expect_err("refused");
    assert!(matches!(error, HostError::Rejected { .. }), "{error:?}");
    assert_hidden(&error);
}

#[gpui::test]
async fn a_review_and_a_line_comment_name_the_shown_commit(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull("open", false, "abc"))
        .answer(200, json!({}));
    host(KIND, &server, cx)
        .approve(app(), 3, "abc".to_string())
        .await
        .expect("approved");
    assert_eq!(
        server.sent()[1].body,
        json!({ "event": "APPROVED", "commit_id": "abc" })
    );

    let server = Server::default();
    server
        .answer(200, pull("open", false, "abc"))
        .answer(200, json!({}));
    let comment = LineComment {
        path: "a.rs".to_string(),
        previous_path: None,
        old_line: Some(7),
        new_line: None,
        body: "Why remove it?".to_string(),
    };
    host(KIND, &server, cx)
        .add_line_comment(app(), 3, "abc".to_string(), comment.clone())
        .await
        .expect("sent");
    assert_eq!(
        server.sent()[1].body,
        json!({ "event": "COMMENT", "commit_id": "abc", "comments": [
            { "path": "a.rs", "body": "Why remove it?", "new_position": 0, "old_position": 7 } ] })
    );

    let server = Server::default();
    server.answer(200, pull("open", false, "new"));
    host(KIND, &server, cx)
        .add_line_comment(app(), 3, "abc".to_string(), comment)
        .await
        .expect_err("moved");
    assert_eq!(server.sent().len(), 1);
}

#[gpui::test]
async fn taking_approval_back_deletes_only_my_approvals(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!([
                review(1, 1, "dana", "APPROVED"),
                review(2, 2, "kim", "APPROVED"),
                review(3, 1, "dana", "COMMENT"),
            ]),
        )
        .answer(200, viewer())
        .answer_text(204, Vec::new(), "");
    host(KIND, &server, cx)
        .unapprove(app(), 3)
        .await
        .expect("taken back");
    assert_eq!(
        routes(&server)[2..],
        [format!("DELETE {BASE}/pulls/3/reviews/1")]
    );
}

#[gpui::test]
async fn opening_and_closing(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, json!([pull("open", false, "abc")]));
    let found = host(KIND, &server, cx)
        .open_review(app(), None, "fix".to_string(), "main".to_string())
        .await
        .expect("read");
    assert_eq!(found.map(|link| link.number), Some(3));

    let server = Server::default();
    server.answer(201, pull("open", false, "abc"));
    host(KIND, &server, cx)
        .create_review(
            app(),
            NewReview {
                title: "Add".to_string(),
                description: "Text".to_string(),
                source_branch: "page".to_string(),
                target_branch: "main".to_string(),
                source_project: Some(project(KIND, "kim/app")),
                draft: true,
            },
        )
        .await
        .expect("made");
    assert_eq!(
        server.sent()[0].body,
        json!({ "title": "WIP: Add", "body": "Text", "head": "kim:page", "base": "main" })
    );

    let server = Server::default();
    server.answer(201, json!({}));
    host(KIND, &server, cx)
        .close(app(), 3)
        .await
        .expect("closed");
    assert_eq!(routes(&server), [format!("PATCH {BASE}/pulls/3")]);
    assert_eq!(server.sent()[0].body, json!({ "state": "closed" }));
}

/// Ten full pages of reviews, and one more the host has.
fn answer_reviews_past_the_cap(server: &Server) {
    let page = json!(vec![review(1, 2, "kim", "APPROVED"); 30]).to_string();
    for _ in 0..10 {
        let total = vec![("x-total-count", "301".to_string())];
        server.answer_text(200, total, page.clone());
    }
}

fn reviews_with_line_comments(count: u64) -> Value {
    json!(
        (1..=count)
            .map(|id| {
                let mut reviewed = review(id, 2, "kim", "COMMENT");
                reviewed["comments_count"] = json!(1);
                reviewed
            })
            .collect::<Vec<_>>()
    )
}

#[gpui::test]
async fn comments_that_are_not_listed_are_told_of(cx: &mut TestAppContext) {
    let said = "Some comments may be missing here. Open it in the browser to see them all.";

    // More reviews than are read.
    let server = Server::default();
    server.answer(
        200,
        json!([ { "id": 1, "body": "First", "user": { "login": "sam" },
                  "created_at": "2026-12-01T09:00:00Z" } ]),
    );
    answer_reviews_past_the_cap(&server);
    let comments = host(KIND, &server, cx)
        .comments(app(), 3, None)
        .await
        .expect("read")
        .items;
    assert_eq!(
        comments
            .iter()
            .map(|comment| (comment.author.as_str(), comment.body.as_str()))
            .collect::<Vec<_>>(),
        [("", said), ("sam", "First")]
    );
    assert_eq!(server.sent().len(), 11);

    // More reviews with line comments than are read, and then exactly as many.
    for (count, cut) in [(31, true), (30, false)] {
        let server = Server::default();
        server.answer(200, json!([]));
        server.answer_text(
            200,
            vec![("x-total-count", count.to_string())],
            reviews_with_line_comments(count).to_string(),
        );
        // A second page is asked for when the first was not the whole list.
        if count > 30 {
            server.answer(200, json!([]));
        }
        for _ in 0..30 {
            server.answer(200, json!([]));
        }
        let comments = host(KIND, &server, cx)
            .comments(app(), 3, None)
            .await
            .expect("read")
            .items;
        assert_eq!(
            comments.iter().any(|comment| comment.body == said),
            cut,
            "{count} reviews with line comments"
        );
    }
}

#[gpui::test]
async fn verdicts_from_a_cut_list_of_reviews_are_said_to_be_partial(cx: &mut TestAppContext) {
    let note = "Not every review was read, so reviewers and approvals may be missing. Open it in \
                the browser to see them all.";
    let server = Server::default();
    server.answer(200, pull("open", false, "abc"));
    let page = json!(vec![review(1, 2, "kim", "APPROVED"); 30]).to_string();
    let total = vec![("x-total-count", "301".to_string())];
    for _ in 0..10 {
        server.answer_text(200, total.clone(), page.clone());
    }
    server
        .answer(200, json!({ "permissions": { "push": false } }))
        .answer(200, viewer());
    let detail = host(KIND, &server, cx)
        .review(app(), 3)
        .await
        .expect("read");
    assert_eq!(
        detail.approvals,
        Some(format!("Approvals: 1. {note}")),
        "{} requests",
        server.sent().len()
    );

    // With no approval among those read there is still the note.
    let server = Server::default();
    server.answer(200, pull("open", false, "abc"));
    let page = json!(vec![review(1, 2, "kim", "COMMENT"); 30]).to_string();
    for _ in 0..10 {
        server.answer_text(200, total.clone(), page.clone());
    }
    server
        .answer(200, json!({ "permissions": { "push": false } }))
        .answer(200, viewer());
    let detail = host(KIND, &server, cx)
        .review(app(), 3)
        .await
        .expect("read");
    assert_eq!(detail.approvals.as_deref(), Some(note));
}

#[gpui::test]
async fn an_approval_beyond_the_reviews_read_is_not_said_to_be_absent(cx: &mut TestAppContext) {
    let server = Server::default();
    let page = json!(vec![review(1, 2, "kim", "APPROVED"); 30]).to_string();
    let total = vec![("x-total-count", "301".to_string())];
    for _ in 0..10 {
        server.answer_text(200, total.clone(), page.clone());
    }
    server.answer(200, viewer());
    let error = host(KIND, &server, cx)
        .unapprove(app(), 3)
        .await
        .expect_err("none of mine was read");
    assert!(
        error
            .to_string()
            .contains("None of the reviews read is your approval. Take it back in the browser."),
        "{error}"
    );
}
