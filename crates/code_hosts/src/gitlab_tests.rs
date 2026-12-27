use std::time::Duration;

use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::connection::HostKind;
use crate::error::HostError;
use crate::host::find_or_create_review;
use crate::model::{
    CheckState, FileChange, FileDiff, LineComment, MergeMethod, MergeOutcome, NewReview,
    ReviewQuery, ReviewScope, ReviewState, Verdict,
};
use crate::remote::ProjectPath;
use crate::test_support::{Reply, SECRET, Server, assert_hidden, host, project, route, routes};

const KIND: HostKind = HostKind::GitLab;
const BASE: &str = "/api/v4/projects/group%2Fsub%2Fapp";

fn app() -> ProjectPath {
    project(KIND, "group/sub/app")
}

fn viewer() -> Value {
    json!({ "id": 7, "username": "dana", "name": "Dana D" })
}

fn merge_request(state: &str) -> Value {
    json!({
        "iid": 12, "title": "Fix login", "state": state, "draft": false,
        "description": "Because **it** broke.",
        "author": { "username": "sam", "name": "Sam S" },
        "source_branch": "fix", "target_branch": "main",
        "updated_at": "2026-12-01T10:00:00Z",
        "web_url": "https://gitlab.com/group/sub/app/-/merge_requests/12",
        "sha": "abc123", "source_project_id": 5, "target_project_id": 5,
        "has_conflicts": false, "detailed_merge_status": "not_approved",
        "diff_refs": { "base_sha": "base1", "start_sha": "start1", "head_sha": "abc123" },
        "reviewers": [ { "id": 7, "name": "Dana D" }, { "id": 9, "name": "Robin" } ],
        "head_pipeline": { "id": 88, "project_id": 5, "status": "failed",
            "web_url": "https://gitlab.com/group/sub/app/-/pipelines/88" },
        "user": { "can_merge": true },
    })
}

#[gpui::test]
async fn a_page_of_merge_requests_and_the_next_one(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer_text(
            200,
            vec![("x-next-page", "2".to_string())],
            json!([merge_request("opened")]).to_string(),
        )
        .answer_text(200, vec![("x-next-page", String::new())], "[]");
    let host = host(KIND, &server, cx);
    let page = host
        .clone()
        .reviews(app(), ReviewQuery::default(), None)
        .await
        .expect("read");
    let review = &page.items[0];
    assert_eq!(
        (review.number, review.title.as_str(), review.state),
        (12, "Fix login", ReviewState::Open)
    );
    assert_eq!(review.author, "Sam S");
    assert_eq!(review.source_branch.as_deref(), Some("fix"));
    assert_eq!(page.next.as_deref(), Some("2"));
    let last = host
        .reviews(
            app(),
            ReviewQuery {
                state: ReviewState::Merged,
                scope: ReviewScope::Mine,
            },
            page.next,
        )
        .await
        .expect("read");
    assert_eq!(last.next, None);
    assert_eq!(
        routes(&server),
        [
            format!(
                "GET {BASE}/merge_requests?state=opened&order_by=updated_at&per_page=30&page=1"
            ),
            format!(
                "GET {BASE}/merge_requests?state=merged&order_by=updated_at&per_page=30&page=2&scope=created_by_me"
            ),
        ]
    );
    let sent = server.sent();
    assert!(sent[0].url.starts_with("https://gitlab.com/"));
    assert_eq!(sent[0].authorization, format!("Bearer {SECRET}"));
}

#[gpui::test]
async fn reviews_waiting_for_me_are_asked_for_by_user_name(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, viewer()).answer(200, json!([]));
    host(KIND, &server, cx)
        .reviews(
            app(),
            ReviewQuery {
                state: ReviewState::Closed,
                scope: ReviewScope::ToReview,
            },
            None,
        )
        .await
        .expect("read");
    assert_eq!(
        routes(&server),
        [
            "GET /api/v4/user".to_string(),
            format!(
                "GET {BASE}/merge_requests?state=closed&order_by=updated_at&per_page=30&page=1&reviewer_username=dana"
            ),
        ]
    );
}

#[gpui::test]
async fn a_merge_request_with_its_reviewers_and_approvals(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, merge_request("opened"))
        .answer(
            200,
            json!({ "approvals_required": 2,
                    "approved_by": [ { "user": { "id": 7, "name": "Dana D" } } ] }),
        )
        .answer(
            200,
            json!({ "default_branch": "main", "squash_option": "default_off",
                    "web_url": "https://gitlab.com/group/sub/app" }),
        )
        .answer(200, viewer());
    let detail = host(KIND, &server, cx)
        .review(app(), 12)
        .await
        .expect("read");
    assert_eq!(detail.head, "abc123");
    assert_eq!(detail.description, "Because **it** broke.");
    assert!(detail.approved_by_me);
    assert_eq!(
        detail.approvals.as_deref(),
        Some("1 of 2 required approvals")
    );
    assert_eq!(
        detail
            .reviewers
            .iter()
            .map(|reviewer| (reviewer.name.as_str(), reviewer.verdict))
            .collect::<Vec<_>>(),
        [("Dana D", Verdict::Approved), ("Robin", Verdict::Waiting)]
    );
    assert_eq!(
        detail.blocker.as_deref(),
        Some("GitLab says: not approved.")
    );
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Project, MergeMethod::Squash]
    );
}

#[gpui::test]
async fn comments_leave_out_what_gitlab_wrote_itself(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(
        200,
        json!([
            { "id": 1, "body": "added 1 commit", "system": true,
              "author": { "name": "Sam S" }, "created_at": "2026-12-01T10:00:00Z" },
            { "id": 2, "body": "Why?", "system": false,
              "author": { "name": "Robin" }, "created_at": "2026-12-01T11:00:00Z",
              "position": { "new_path": "src/a.rs", "new_line": 4 } },
        ]),
    );
    let page = host(KIND, &server, cx)
        .comments(app(), 12, None)
        .await
        .expect("read");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].author, "Robin");
    assert_eq!(page.items[0].place.as_deref(), Some("src/a.rs:4"));
    assert_eq!(page.next, None);
}

#[gpui::test]
async fn checks_are_the_commit_statuses_under_the_pipeline(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, merge_request("opened")).answer(
        200,
        json!([
            { "name": "test", "status": "success",
              "target_url": "https://gitlab.com/group/sub/app/-/jobs/1" },
            { "name": "lint", "status": "failed", "allow_failure": true },
            { "name": "deploy", "status": "manual" },
            { "name": "build", "status": "running" },
        ]),
    );
    let checks = host(KIND, &server, cx)
        .checks(app(), 12)
        .await
        .expect("read");
    assert_eq!(
        checks
            .iter()
            .map(|check| (check.name.as_str(), check.state))
            .collect::<Vec<_>>(),
        [
            ("Pipeline #88", CheckState::Failed),
            ("test", CheckState::Passed),
            ("lint (allowed to fail)", CheckState::Skipped),
            ("deploy", CheckState::Skipped),
            ("build", CheckState::Running),
        ]
    );
    assert_eq!(
        route(&server.sent()[1]),
        "GET /api/v4/projects/5/repository/commits/abc123/statuses?per_page=100&page=1"
    );
}

#[gpui::test]
async fn files_carry_their_hunks_or_say_why_not(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(
        200,
        json!([
            { "old_path": "a.rs", "new_path": "a.rs", "diff": "@@ -1 +1 @@\n-a\n+b\n" },
            { "old_path": "old.rs", "new_path": "new.rs", "diff": "", "renamed_file": true },
            { "old_path": "big.rs", "new_path": "big.rs", "diff": "", "too_large": true },
            { "old_path": "i.png", "new_path": "i.png", "new_file": true,
              "diff": "Binary files /dev/null and b/i.png differ\n" },
        ]),
    );
    let files = host(KIND, &server, cx)
        .files(app(), 12, None)
        .await
        .expect("read")
        .items;
    assert_eq!(
        files[0].diff,
        FileDiff::Patch("@@ -1 +1 @@\n-a\n+b\n".to_string())
    );
    assert_eq!(files[1].change, FileChange::Renamed);
    assert_eq!(files[1].previous_path.as_deref(), Some("old.rs"));
    assert_eq!(files[1].diff, FileDiff::NoText);
    assert_eq!(files[2].diff, FileDiff::TooLarge);
    assert_eq!(
        (files[3].change, &files[3].diff),
        (FileChange::Added, &FileDiff::Binary)
    );
}

#[gpui::test]
async fn refusals_say_what_happened_without_the_secret(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(401, json!({ "message": "401 Unauthorized" }))
        .answer(
            403,
            json!({ "error": "insufficient_scope",
                    "error_description": format!("token {SECRET} lacks api") }),
        )
        .answer_text(429, vec![("retry-after", "42".to_string())], "")
        .answer_text(
            302,
            vec![("location", "https://evil.test/steal".to_string())],
            "",
        )
        .answer_text(500, Vec::new(), format!("<html>{SECRET}</html>"));
    let host = host(KIND, &server, cx);
    let mut errors = Vec::new();
    for _ in 0..5 {
        errors.push(host.clone().viewer().await.expect_err("refused"));
    }
    assert!(matches!(errors[0], HostError::SecretRejected { .. }));
    assert!(errors[1].to_string().contains("lacks api"), "{}", errors[1]);
    assert_eq!(
        errors[2],
        HostError::RateLimited {
            service: crate::Service::GitLab,
            retry_after: Some(Duration::from_secs(42))
        }
    );
    assert!(
        errors[3].to_string().contains("https://evil.test,"),
        "{}",
        errors[3]
    );
    assert!(
        matches!(errors[4], HostError::Network { .. }),
        "{:?}",
        errors[4]
    );
    errors.iter().for_each(assert_hidden);
    // The redirect was not followed.
    assert_eq!(server.sent().len(), 5);
}

#[gpui::test]
async fn a_new_merge_request_is_a_draft_by_its_title(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, json!([])).answer(
        201,
        json!({ "iid": 3, "web_url": "https://gitlab.com/group/sub/app/-/merge_requests/3" }),
    );
    let link = find_or_create_review(
        host(KIND, &server, cx),
        app(),
        NewReview {
            title: "Add page".to_string(),
            description: "Text".to_string(),
            source_branch: "page".to_string(),
            target_branch: "main".to_string(),
            source_project: None,
            draft: true,
        },
    )
    .await
    .expect("made");
    assert_eq!((link.number, link.already_open), (3, false));
    let sent = server.sent();
    assert_eq!(
        route(&sent[0]),
        format!("GET {BASE}/merge_requests?state=opened&source_branch=page&target_branch=main")
    );
    assert_eq!(route(&sent[1]), format!("POST {BASE}/merge_requests"));
    assert_eq!(
        sent[1].body,
        json!({ "title": "Draft: Add page", "description": "Text",
                "source_branch": "page", "target_branch": "main" })
    );
}

#[gpui::test]
async fn an_open_one_from_a_fork_is_not_taken_for_ours(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(
        200,
        json!([
            { "iid": 1, "web_url": "u1", "source_project_id": 9, "target_project_id": 5 },
            { "iid": 2, "web_url": "u2", "source_project_id": 5, "target_project_id": 5 },
        ]),
    );
    let found = host(KIND, &server, cx)
        .open_review(app(), None, "page".to_string(), "main".to_string())
        .await
        .expect("read")
        .expect("there is one");
    assert_eq!((found.number, found.already_open), (2, true));
}

#[gpui::test]
async fn a_merge_request_from_a_fork_names_its_target(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, json!({ "id": 5 }))
        .answer(201, json!({ "iid": 3, "web_url": "u" }));
    host(KIND, &server, cx)
        .create_review(
            app(),
            NewReview {
                title: "Add".to_string(),
                description: String::new(),
                source_branch: "page".to_string(),
                target_branch: "main".to_string(),
                source_project: Some(project(KIND, "dana/app")),
                draft: false,
            },
        )
        .await
        .expect("made");
    let sent = server.sent();
    assert_eq!(route(&sent[0]), format!("GET {BASE}"));
    assert_eq!(
        route(&sent[1]),
        "POST /api/v4/projects/dana%2Fapp/merge_requests"
    );
    assert_eq!(sent[1].body["target_project_id"], 5);
}

#[gpui::test]
async fn a_lost_answer_is_looked_up_and_never_sent_again(cx: &mut TestAppContext) {
    let review = NewReview {
        title: "Add".to_string(),
        description: String::new(),
        source_branch: "page".to_string(),
        target_branch: "main".to_string(),
        source_project: None,
        draft: false,
    };
    let server = Server::default();
    server
        .answer(200, json!([]))
        .reply(Reply::Lost("connection reset"))
        .answer(
            200,
            json!([{ "iid": 3, "web_url": "u", "source_project_id": 5, "target_project_id": 5 }]),
        );
    let link = find_or_create_review(host(KIND, &server, cx), app(), review.clone())
        .await
        .expect("found afterwards");
    assert_eq!((link.number, link.already_open), (3, false));

    let server = Server::default();
    server
        .answer(200, json!([]))
        .reply(Reply::Lost("connection reset"))
        .answer(200, json!([]));
    let error = find_or_create_review(host(KIND, &server, cx), app(), review)
        .await
        .expect_err("unknown");
    assert!(error.may_have_been_applied(), "{error:?}");
    let posts = server
        .sent()
        .iter()
        .filter(|sent| sent.method == "POST")
        .count();
    assert_eq!(posts, 1);
}

#[gpui::test]
async fn a_write_that_never_left_is_not_reported_as_maybe_applied(cx: &mut TestAppContext) {
    let server = Server::default();
    server.reply(Reply::Refused);
    let error = host(KIND, &server, cx)
        .add_comment(app(), 12, "Hi".to_string())
        .await
        .expect_err("refused");
    assert!(!error.may_have_been_applied(), "{error:?}");

    let server = Server::default();
    server.reply(Reply::Lost("reset"));
    let error = host(KIND, &server, cx)
        .add_comment(app(), 12, "Hi".to_string())
        .await
        .expect_err("lost");
    assert!(error.may_have_been_applied(), "{error:?}");
    assert_eq!(server.sent().len(), 1);
}

#[gpui::test]
async fn an_approval_and_a_merge_carry_the_head_that_was_shown(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(201, json!({}));
    host(KIND, &server, cx)
        .approve(app(), 12, "abc123".to_string())
        .await
        .expect("approved");
    assert_eq!(
        route(&server.sent()[0]),
        format!("POST {BASE}/merge_requests/12/approve")
    );
    assert_eq!(server.sent()[0].body, json!({ "sha": "abc123" }));

    let server = Server::default();
    server.answer(200, json!({ "state": "merged" }));
    let outcome = host(KIND, &server, cx)
        .merge(app(), 12, MergeMethod::Squash, "abc123".to_string())
        .await
        .expect("merged");
    assert_eq!(outcome, MergeOutcome::Merged);
    assert_eq!(
        route(&server.sent()[0]),
        format!("PUT {BASE}/merge_requests/12/merge")
    );
    assert_eq!(
        server.sent()[0].body,
        json!({ "sha": "abc123", "squash": true })
    );

    let server = Server::default();
    server.answer(
        409,
        json!({ "message": "SHA does not match HEAD of source branch" }),
    );
    let error = host(KIND, &server, cx)
        .merge(app(), 12, MergeMethod::Project, "old".to_string())
        .await
        .expect_err("moved");
    assert!(error.to_string().contains("New commits"), "{error}");
    assert!(!error.may_have_been_applied());

    let server = Server::default();
    let error = host(KIND, &server, cx)
        .merge(app(), 12, MergeMethod::Project, String::new())
        .await
        .expect_err("no head");
    assert!(matches!(error, HostError::InvalidInput { .. }));
    assert!(server.sent().is_empty());
}

#[gpui::test]
async fn a_line_comment_is_placed_on_the_shown_commit_or_not_sent(cx: &mut TestAppContext) {
    let comment = LineComment {
        path: "src/a.rs".to_string(),
        previous_path: None,
        old_line: None,
        new_line: Some(4),
        body: "Here".to_string(),
    };
    let server = Server::default();
    server
        .answer(200, merge_request("opened"))
        .answer(201, json!({}));
    host(KIND, &server, cx)
        .add_line_comment(app(), 12, "abc123".to_string(), comment.clone())
        .await
        .expect("sent");
    assert_eq!(
        server.sent()[1].body,
        json!({ "body": "Here", "position": {
            "position_type": "text", "base_sha": "base1", "start_sha": "start1",
            "head_sha": "abc123", "old_path": "src/a.rs", "new_path": "src/a.rs",
            "new_line": 4 } })
    );

    let server = Server::default();
    server.answer(200, merge_request("opened"));
    let error = host(KIND, &server, cx)
        .add_line_comment(app(), 12, "older".to_string(), comment)
        .await
        .expect_err("moved");
    assert!(error.to_string().contains("New commits"), "{error}");
    assert_eq!(server.sent().len(), 1, "nothing was posted");
}

#[gpui::test]
async fn closing_and_taking_an_approval_back(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, json!({}));
    host(KIND, &server, cx)
        .close(app(), 12)
        .await
        .expect("closed");
    assert_eq!(
        route(&server.sent()[0]),
        format!("PUT {BASE}/merge_requests/12")
    );
    assert_eq!(server.sent()[0].body, json!({ "state_event": "close" }));

    let server = Server::default();
    server.answer(201, json!({}));
    host(KIND, &server, cx)
        .unapprove(app(), 12)
        .await
        .expect("taken back");
    assert_eq!(
        route(&server.sent()[0]),
        format!("POST {BASE}/merge_requests/12/unapprove")
    );
}
