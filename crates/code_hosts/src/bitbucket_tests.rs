use base64::Engine as _;
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::connection::HostKind;
use crate::error::HostError;
use crate::model::{
    CheckState, FileChange, FileDiff, MergeMethod, MergeOutcome, NewReview, ReviewQuery,
    ReviewScope, ReviewState, Verdict,
};
use crate::remote::ProjectPath;
use crate::test_support::{SECRET, Server, assert_hidden, host, project, route, routes};

const KIND: HostKind = HostKind::Bitbucket;
const BASE: &str = "/2.0/repositories/acme/app";
const NEXT: &str = "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2";

fn app() -> ProjectPath {
    project(KIND, "acme/app")
}

fn viewer() -> Value {
    json!({ "uuid": "{me}", "nickname": "dana", "display_name": "Dana D" })
}

fn pull_request(state: &str, head: &str) -> Value {
    json!({
        "id": 4, "title": "Fix login", "state": state, "draft": false,
        "description": "Because.",
        "author": { "display_name": "Sam S", "uuid": "{sam}" },
        "source": { "branch": { "name": "fix" }, "commit": { "hash": head },
                    "repository": { "full_name": "acme/app" } },
        "destination": { "branch": { "name": "main" }, "commit": { "hash": "base99" } },
        "updated_on": "2026-12-01T10:00:00Z",
        "links": { "html": { "href": "https://bitbucket.org/acme/app/pull-requests/4" } },
        "participants": [
            { "user": { "display_name": "Dana D", "uuid": "{me}" },
              "role": "REVIEWER", "approved": true, "state": "approved" },
            { "user": { "display_name": "Robin", "uuid": "{robin}" },
              "role": "REVIEWER", "approved": false, "state": "changes_requested" },
            { "user": { "display_name": "Passer By", "uuid": "{p}" },
              "role": "PARTICIPANT", "approved": false, "state": null },
        ],
    })
}

#[gpui::test]
async fn lists_ask_by_account_and_follow_only_their_own_pages(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, viewer())
        .answer(
            200,
            json!({ "values": [pull_request("DECLINED", "abc")], "next": NEXT }),
        )
        .answer(200, json!({ "values": [] }));
    let host = host(KIND, &server, cx);
    let query = ReviewQuery {
        state: ReviewState::Closed,
        scope: ReviewScope::ToReview,
    };
    let page = host
        .clone()
        .reviews(app(), query, None)
        .await
        .expect("read");
    assert_eq!(page.items[0].state, ReviewState::Closed);
    assert_eq!(page.next.as_deref(), Some(NEXT));
    host.reviews(app(), query, page.next).await.expect("read");
    assert_eq!(
        routes(&server),
        [
            "GET /2.0/user".to_string(),
            format!(
                "GET {BASE}/pullrequests?state=DECLINED&state=SUPERSEDED&pagelen=30&sort=-updated_on&q=reviewers.uuid%3D%22%7Bme%7D%22"
            ),
            "GET /2.0/repositories/acme/app/pullrequests?page=2".to_string(),
        ]
    );
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("me@acme.test:{SECRET}"));
    assert_eq!(server.sent()[0].authorization, format!("Basic {basic}"));
}

#[gpui::test]
async fn a_page_address_of_another_server_is_not_asked(cx: &mut TestAppContext) {
    let server = Server::default();
    let host = host(KIND, &server, cx);
    for next in [
        "https://evil.test/2.0/repositories/acme/app/pullrequests?page=2",
        "http://api.bitbucket.org/2.0/repositories",
    ] {
        let error = host
            .clone()
            .reviews(app(), ReviewQuery::default(), Some(next.to_string()))
            .await
            .expect_err("refused");
        assert_hidden(&error);
    }
    assert!(server.sent().is_empty(), "{:?}", routes(&server));
}

#[gpui::test]
async fn a_pull_request_with_its_reviewers_and_the_ways_to_merge(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull_request("OPEN", "abc"))
        .answer(
            200,
            json!({ "merge_strategies": ["merge_commit", "squash"],
                    "default_merge_strategy": "squash" }),
        )
        .answer(200, viewer());
    let detail = host(KIND, &server, cx)
        .review(app(), 4)
        .await
        .expect("read");
    assert_eq!(detail.head, "abc");
    assert!(detail.approved_by_me);
    assert_eq!(
        detail
            .reviewers
            .iter()
            .map(|reviewer| (reviewer.name.as_str(), reviewer.verdict))
            .collect::<Vec<_>>(),
        [
            ("Dana D", Verdict::Approved),
            ("Robin", Verdict::ChangesRequested)
        ]
    );
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Squash, MergeMethod::MergeCommit]
    );
    assert_eq!(
        route(&server.sent()[1]),
        format!("GET {BASE}/refs/branches/main")
    );
}

#[gpui::test]
async fn comments_and_build_statuses(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "values": [
                { "id": 1, "content": { "raw": "gone" }, "deleted": true,
                  "user": { "display_name": "Sam" }, "created_on": "x" },
                { "id": 2, "content": { "raw": "Why?" },
                  "user": { "display_name": "Robin" }, "created_on": "2026-12-01T10:00:00Z",
                  "inline": { "path": "a.rs", "to": 3 } },
            ] }),
        )
        .answer(
            200,
            json!({ "values": [
                { "name": "CI", "state": "SUCCESSFUL", "url": "https://ci.acme.test/1" },
                { "key": "lint", "state": "FAILED" },
                { "name": "deploy", "state": "INPROGRESS" },
                { "name": "old", "state": "STOPPED" },
            ] }),
        );
    let host = host(KIND, &server, cx);
    let comments = host.clone().comments(app(), 4, None).await.expect("read");
    assert_eq!(comments.items.len(), 1);
    assert_eq!(comments.items[0].place.as_deref(), Some("a.rs:3"));
    let checks = host.checks(app(), 4).await.expect("read");
    assert_eq!(
        checks
            .iter()
            .map(|check| (check.name.as_str(), check.state))
            .collect::<Vec<_>>(),
        [
            ("CI", CheckState::Passed),
            ("lint", CheckState::Failed),
            ("deploy", CheckState::Running),
            ("old", CheckState::Skipped),
        ]
    );
}

const DIFF: &str =
    "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b\n";

#[gpui::test]
async fn the_diff_is_read_through_bitbuckets_own_redirect(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer_text(
            302,
            vec![(
                "location",
                "https://api.bitbucket.org/2.0/repositories/acme/app/diff/acme/app:abc%0Dbase"
                    .to_string(),
            )],
            "",
        )
        .answer_text(200, Vec::new(), DIFF);
    let files = host(KIND, &server, cx)
        .files(app(), 4, None)
        .await
        .expect("read")
        .items;
    assert_eq!(
        (files[0].path.as_str(), files[0].change),
        ("a.rs", FileChange::Modified)
    );
    assert_eq!(
        files[0].diff,
        FileDiff::Patch("@@ -1 +1 @@\n-a\n+b\n".to_string())
    );
    assert_eq!(server.sent().len(), 2);
    assert_eq!(
        route(&server.sent()[0]),
        format!("GET {BASE}/pullrequests/4/diff")
    );
}

#[gpui::test]
async fn a_redirect_elsewhere_never_gets_the_secret(cx: &mut TestAppContext) {
    for location in [
        "https://evil.test/diff",
        "http://api.bitbucket.org/diff",
        "//evil.test/diff",
    ] {
        let server = Server::default();
        server.answer_text(302, vec![("location", location.to_string())], "");
        let error = host(KIND, &server, cx)
            .files(app(), 4, None)
            .await
            .expect_err("refused");
        assert!(matches!(error, HostError::Redirected { .. }), "{error:?}");
        assert_hidden(&error);
        assert_eq!(server.sent().len(), 1, "{location}");
    }
    // A redirect from the redirect is refused too.
    let server = Server::default();
    server
        .answer_text(302, vec![("location", "/2.0/one".to_string())], "")
        .answer_text(302, vec![("location", "/2.0/two".to_string())], "");
    host(KIND, &server, cx)
        .files(app(), 4, None)
        .await
        .expect_err("refused");
    assert_eq!(server.sent().len(), 2);
}

#[gpui::test]
async fn a_verdict_reads_the_head_again_just_before(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull_request("OPEN", "abc"))
        .answer(200, json!({}));
    host(KIND, &server, cx)
        .approve(app(), 4, "abc".to_string())
        .await
        .expect("approved");
    assert_eq!(
        routes(&server),
        [
            format!("GET {BASE}/pullrequests/4"),
            format!("POST {BASE}/pullrequests/4/approve"),
        ]
    );

    let server = Server::default();
    server.answer(200, pull_request("OPEN", "new"));
    let error = host(KIND, &server, cx)
        .merge(app(), 4, MergeMethod::Squash, "abc".to_string())
        .await
        .expect_err("moved");
    assert!(error.to_string().contains("New commits"), "{error}");
    assert_eq!(server.sent().len(), 1, "nothing was merged");
}

#[gpui::test]
async fn a_merge_taken_on_but_not_finished_says_so(cx: &mut TestAppContext) {
    for (status, outcome) in [(200, MergeOutcome::Merged), (202, MergeOutcome::Started)] {
        let server = Server::default();
        server
            .answer(200, pull_request("OPEN", "abc"))
            .answer(status, json!({ "state": "MERGED" }));
        let merged = host(KIND, &server, cx)
            .merge(app(), 4, MergeMethod::Squash, "abc".to_string())
            .await
            .expect("sent");
        assert_eq!(merged, outcome);
        assert_eq!(server.sent()[1].body, json!({ "merge_strategy": "squash" }));
    }
}

#[gpui::test]
async fn opening_declining_commenting_and_taking_approval_back(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(200, json!({ "values": [] }));
    let found = host(KIND, &server, cx)
        .open_review(app(), None, "a\"b".to_string(), "main".to_string())
        .await
        .expect("read");
    assert_eq!(found, None);
    assert!(
        server.sent()[0]
            .url
            .contains("source.branch.name%3D%22a%5C%22b%22"),
        "{}",
        server.sent()[0].url
    );

    let server = Server::default();
    server.answer(201, pull_request("OPEN", "abc"));
    let link = host(KIND, &server, cx)
        .create_review(
            app(),
            NewReview {
                title: "Add".to_string(),
                description: "Text".to_string(),
                source_branch: "fix".to_string(),
                target_branch: "main".to_string(),
                source_project: Some(project(KIND, "dana/app")),
                draft: true,
            },
        )
        .await
        .expect("made");
    assert_eq!(link.number, 4);
    assert_eq!(
        server.sent()[0].body,
        json!({ "title": "Add", "description": "Text", "draft": true,
                "source": { "branch": { "name": "fix" },
                            "repository": { "full_name": "dana/app" } },
                "destination": { "branch": { "name": "main" } } })
    );

    let server = Server::default();
    server.answer(200, json!({}));
    host(KIND, &server, cx)
        .close(app(), 4)
        .await
        .expect("declined");
    assert_eq!(
        routes(&server),
        [format!("POST {BASE}/pullrequests/4/decline")]
    );

    let server = Server::default();
    server.answer(204, Value::Null);
    host(KIND, &server, cx)
        .unapprove(app(), 4)
        .await
        .expect("taken back");
    assert_eq!(
        routes(&server),
        [format!("DELETE {BASE}/pullrequests/4/approve")]
    );

    let server = Server::default();
    server.answer(
        201,
        json!({ "id": 9, "content": { "raw": "Hi" }, "user": { "display_name": "Dana" },
                "created_on": "2026-12-01T10:00:00Z" }),
    );
    let comment = host(KIND, &server, cx)
        .add_comment(app(), 4, "Hi".to_string())
        .await
        .expect("sent");
    assert_eq!(comment.body, "Hi");
    assert_eq!(server.sent()[0].body, json!({ "content": { "raw": "Hi" } }));
}

#[gpui::test]
async fn a_refusal_uses_bitbuckets_words(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(
        400,
        json!({ "type": "error", "error": { "message": format!("bad {SECRET}") } }),
    );
    let error = host(KIND, &server, cx)
        .close(app(), 4)
        .await
        .expect_err("refused");
    assert_eq!(error.to_string(), "Bitbucket rejected the request: bad …");
    assert_hidden(&error);
}

#[gpui::test]
async fn statuses_that_are_not_listed_are_told_of(cx: &mut TestAppContext) {
    let next = "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests/4/statuses?page=2";
    let status = json!({ "name": "CI", "state": "SUCCESSFUL" });
    // Past the cap, and then the cap exactly.
    for (cut, expected) in [(true, 11), (false, 10)] {
        let server = Server::default();
        for page in 1..=10 {
            let mut answer = json!({ "values": [status.clone()] });
            if cut || page < 10 {
                answer["next"] = json!(next);
            }
            server.answer(200, answer);
        }
        let checks = host(KIND, &server, cx)
            .checks(app(), 4)
            .await
            .expect("read");
        assert_eq!(server.sent().len(), 10);
        assert_eq!(checks.len(), expected);
        if cut {
            assert_eq!(checks[0].name, "There are more checks than are listed here");
            assert_eq!(checks[0].state, CheckState::Running, "not passed");
        }
        assert_eq!(checks[expected - 1].name, "CI");
    }
}
