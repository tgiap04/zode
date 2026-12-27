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
use crate::test_support::{SECRET, Server, assert_hidden, header, host, project, route, routes};

const KIND: HostKind = HostKind::AzureDevOps;
const BASE: &str = "/acme/Web%20App/_apis/git/repositories/site";

fn site() -> ProjectPath {
    project(KIND, "Web App/site")
}

fn viewer() -> Value {
    json!({ "authenticatedUser": { "id": "me-id", "providerDisplayName": "Dana D" } })
}

fn pull_request(status: &str, head: &str) -> Value {
    json!({
        "pullRequestId": 7, "title": "Fix login", "status": status, "isDraft": false,
        "description": "Because.",
        "createdBy": { "displayName": "Sam S", "id": "sam-id" },
        "sourceRefName": "refs/heads/fix", "targetRefName": "refs/heads/main",
        "creationDate": "2026-12-01T10:00:00Z",
        "lastMergeSourceCommit": { "commitId": head },
        "mergeStatus": "conflicts",
        "reviewers": [
            { "id": "me-id", "displayName": "Dana D", "vote": 10 },
            { "id": "robin-id", "displayName": "Robin", "vote": -5 },
            { "id": "kim-id", "displayName": "Kim", "vote": 0 },
        ],
        "repository": { "id": "repo-id", "project": { "id": "project-id" },
                        "webUrl": "https://dev.azure.com/acme/Web%20App/_git/site" },
    })
}

#[gpui::test]
async fn lists_are_paged_by_count_and_filtered_by_account(cx: &mut TestAppContext) {
    let server = Server::default();
    let full: Vec<Value> = (0..30).map(|_| pull_request("completed", "a")).collect();
    server
        .answer(200, viewer())
        .answer(200, json!({ "value": full }))
        .answer(200, json!({ "value": [] }));
    let host = host(KIND, &server, cx);
    let query = ReviewQuery {
        state: ReviewState::Merged,
        scope: ReviewScope::Mine,
    };
    let page = host
        .clone()
        .reviews(site(), query, None)
        .await
        .expect("read");
    assert_eq!(page.next.as_deref(), Some("30"));
    assert_eq!(page.items[0].state, ReviewState::Merged);
    assert_eq!(page.items[0].source_branch.as_deref(), Some("fix"));
    let last = host.reviews(site(), query, page.next).await.expect("read");
    assert_eq!(last.next, None);
    assert_eq!(
        routes(&server)[1..],
        [
            format!(
                "GET {BASE}/pullrequests?api-version=6.0&searchCriteria.status=completed&%24top=30&%24skip=0&searchCriteria.creatorId=me-id"
            ),
            format!(
                "GET {BASE}/pullrequests?api-version=6.0&searchCriteria.status=completed&%24top=30&%24skip=30&searchCriteria.creatorId=me-id"
            ),
        ]
    );
    let sent = server.sent();
    let basic = base64::engine::general_purpose::STANDARD.encode(format!(":{SECRET}"));
    assert_eq!(sent[1].authorization, format!("Basic {basic}"));
    assert_eq!(header(&sent[1], "x-tfs-fedauthredirect"), Some("Suppress"));
}

#[gpui::test]
async fn a_sign_in_page_is_a_refused_token(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer_text(203, Vec::new(), "<html>Sign in</html>");
    let error = host(KIND, &server, cx).viewer().await.expect_err("refused");
    assert!(
        matches!(error, HostError::SecretRejected { .. }),
        "{error:?}"
    );
    assert_hidden(&error);
}

#[gpui::test]
async fn a_pull_request_with_votes_and_the_allowed_ways_to_merge(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull_request("active", "abc"))
        .answer(200, viewer())
        .answer(
            200,
            json!({ "value": [ { "isEnabled": true, "settings": {
                "allowSquash": true, "allowNoFastForward": false,
                "allowRebase": true } } ] }),
        );
    let detail = host(KIND, &server, cx)
        .review(site(), 7)
        .await
        .expect("read");
    assert_eq!(detail.head, "abc");
    assert_eq!(
        detail.web_url,
        "https://dev.azure.com/acme/Web%20App/_git/site/pullrequest/7"
    );
    assert!(detail.approved_by_me);
    assert_eq!(
        detail
            .reviewers
            .iter()
            .map(|reviewer| reviewer.verdict)
            .collect::<Vec<_>>(),
        [
            Verdict::Approved,
            Verdict::ChangesRequested,
            Verdict::Waiting
        ]
    );
    assert_eq!(detail.blocker.as_deref(), Some("It has conflicts."));
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Squash, MergeMethod::Rebase]
    );
}

#[gpui::test]
async fn comments_come_from_the_threads(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(
        200,
        json!({ "value": [
            { "id": 2, "comments": [
                { "id": 1, "content": "Second", "commentType": "text",
                  "author": { "displayName": "Robin" }, "publishedDate": "2026-12-02T00:00:00Z" } ],
              "threadContext": { "filePath": "/src/a.rs", "rightFileStart": { "line": 3 } } },
            { "id": 1, "comments": [
                { "id": 1, "content": "First", "commentType": "text",
                  "author": { "displayName": "Sam" }, "publishedDate": "2026-12-01T00:00:00Z" },
                { "id": 2, "content": "Robin voted", "commentType": "system",
                  "author": { "displayName": "Sam" }, "publishedDate": "2026-12-01T01:00:00Z" },
                { "id": 3, "content": "gone", "isDeleted": true, "commentType": "text" } ] },
        ] }),
    );
    let comments = host(KIND, &server, cx)
        .comments(site(), 7, None)
        .await
        .expect("read")
        .items;
    assert_eq!(
        comments
            .iter()
            .map(|comment| (comment.body.as_str(), comment.place.as_deref()))
            .collect::<Vec<_>>(),
        [("First", None), ("Second", Some("src/a.rs:3"))]
    );
}

#[gpui::test]
async fn checks_are_the_latest_statuses_and_the_policies(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull_request("active", "abc"))
        .answer(
            200,
            json!({ "value": [
                { "id": 1, "state": "failed", "context": { "name": "scan", "genre": "sec" } },
                { "id": 2, "state": "succeeded", "context": { "name": "scan", "genre": "sec" },
                  "targetUrl": "https://ci.acme.test/2" },
            ] }),
        )
        .answer(
            200,
            json!({ "value": [
                { "status": "running", "context": { "buildId": 55 },
                  "configuration": { "type": { "displayName": "Build" },
                                     "settings": { "displayName": "CI" } } },
                { "status": "approved",
                  "configuration": { "type": { "displayName": "Minimum number of reviewers" } } },
                { "status": "notApplicable",
                  "configuration": { "type": { "displayName": "Work item linking" } } },
            ] }),
        );
    let checks = host(KIND, &server, cx)
        .checks(site(), 7)
        .await
        .expect("read");
    assert_eq!(
        checks
            .iter()
            .map(|check| (check.name.as_str(), check.state, check.url.as_deref()))
            .collect::<Vec<_>>(),
        [
            (
                "sec/scan",
                CheckState::Passed,
                Some("https://ci.acme.test/2")
            ),
            (
                "CI",
                CheckState::Running,
                Some("https://dev.azure.com/acme/Web%20App/_build/results?buildId=55")
            ),
            ("Minimum number of reviewers", CheckState::Passed, None),
        ]
    );
    assert!(
        server.sent()[2]
            .url
            .contains("artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fproject-id%2F7"),
        "{}",
        server.sent()[2].url
    );
}

#[gpui::test]
async fn files_are_listed_without_diffs_and_one_is_made_on_request(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, json!({ "value": [ { "id": 1 }, { "id": 3 } ] }))
        .answer(
            200,
            json!({ "changeEntries": [
                { "changeType": "edit",
                  "item": { "path": "/a.rs", "objectId": "new1", "originalObjectId": "old1" } },
                { "changeType": "add", "item": { "path": "/b.rs", "objectId": "new2" } },
                { "changeType": "delete", "item": { "path": "/c.rs", "originalObjectId": "old3" } },
                { "changeType": "rename", "originalPath": "/d.rs",
                  "item": { "path": "/e.rs", "objectId": "same", "originalObjectId": "same" } },
                { "changeType": "add", "item": { "path": "/dir", "isFolder": true } },
            ], "nextSkip": 100, "nextTop": 100 }),
        );
    let host = host(KIND, &server, cx);
    let page = host.clone().files(site(), 7, None).await.expect("read");
    assert_eq!(page.next.as_deref(), Some("3:100"));
    let files = page.items;
    assert_eq!(files.len(), 4);
    assert_eq!(files[0].path, "a.rs");
    assert_eq!(
        files[0].diff,
        FileDiff::Blobs {
            old: Some("old1".to_string()),
            new: Some("new1".to_string())
        }
    );
    assert_eq!(files[1].change, FileChange::Added);
    assert_eq!(
        files[2].diff,
        FileDiff::Blobs {
            old: Some("old3".to_string()),
            new: None
        }
    );
    assert_eq!(
        (files[3].previous_path.as_deref(), &files[3].diff),
        (Some("d.rs"), &FileDiff::NoText)
    );
    assert_eq!(
        route(&server.sent()[1]),
        format!(
            "GET {BASE}/pullRequests/7/iterations/3/changes?api-version=6.0&%24compareTo=0&%24top=100&%24skip=0"
        )
    );

    server
        .answer_text(200, Vec::new(), "one\ntwo\n")
        .answer_text(200, Vec::new(), "one\nTWO\n");
    let patch = host
        .file_patch(site(), Some("old1".to_string()), Some("new1".to_string()))
        .await
        .expect("made");
    assert_eq!(patch, "@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n");
    assert_eq!(
        route(&server.sent()[2]),
        format!("GET {BASE}/blobs/old1?api-version=6.0&%24format=octetstream")
    );
}

#[gpui::test]
async fn a_binary_or_enormous_blob_is_not_diffed(cx: &mut TestAppContext) {
    for body in ["a\u{0}b".to_string(), "x".repeat(600_000)] {
        let server = Server::default();
        server.answer_text(200, Vec::new(), body);
        let error = host(KIND, &server, cx)
            .file_patch(site(), None, Some("new".to_string()))
            .await
            .expect_err("not diffed");
        assert!(matches!(error, HostError::InvalidInput { .. }), "{error:?}");
    }
}

#[gpui::test]
async fn completing_sends_the_head_and_says_when_azure_is_still_at_it(cx: &mut TestAppContext) {
    for (status, outcome) in [
        ("completed", MergeOutcome::Merged),
        ("active", MergeOutcome::Started),
    ] {
        let server = Server::default();
        server
            .answer(200, pull_request("active", "abc"))
            .answer(200, json!({ "status": status }));
        let merged = host(KIND, &server, cx)
            .merge(site(), 7, MergeMethod::RebaseMerge, "abc".to_string())
            .await
            .expect("sent");
        assert_eq!(merged, outcome);
        let sent = server.sent();
        assert_eq!(
            route(&sent[1]),
            format!("PATCH {BASE}/pullrequests/7?api-version=6.0")
        );
        assert_eq!(
            sent[1].body,
            json!({ "status": "completed",
                    "lastMergeSourceCommit": { "commitId": "abc" },
                    "completionOptions": { "mergeStrategy": "rebaseMerge" } })
        );
    }
}

#[gpui::test]
async fn a_vote_is_cast_on_the_shown_head_only(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, pull_request("active", "abc"))
        .answer(200, viewer())
        .answer(200, json!({}));
    host(KIND, &server, cx)
        .approve(site(), 7, "abc".to_string())
        .await
        .expect("approved");
    let sent = server.sent();
    assert_eq!(
        route(&sent[2]),
        format!("PUT {BASE}/pullRequests/7/reviewers/me-id?api-version=6.0")
    );
    assert_eq!(sent[2].body, json!({ "vote": 10 }));

    let server = Server::default();
    server.answer(200, pull_request("active", "new"));
    host(KIND, &server, cx)
        .approve(site(), 7, "abc".to_string())
        .await
        .expect_err("moved");
    assert_eq!(server.sent().len(), 1);
}

#[gpui::test]
async fn creating_abandoning_and_commenting(cx: &mut TestAppContext) {
    let review = NewReview {
        title: "Add".to_string(),
        description: "Text".to_string(),
        source_branch: "page".to_string(),
        target_branch: "main".to_string(),
        source_project: None,
        draft: true,
    };
    let server = Server::default();
    server.answer(201, pull_request("active", "abc"));
    let link = host(KIND, &server, cx)
        .create_review(site(), review.clone())
        .await
        .expect("made");
    assert_eq!(
        (link.number, link.url.as_str()),
        (
            7,
            "https://dev.azure.com/acme/Web%20App/_git/site/pullrequest/7"
        )
    );
    assert_eq!(
        server.sent()[0].body,
        json!({ "title": "Add", "description": "Text", "isDraft": true,
                "sourceRefName": "refs/heads/page", "targetRefName": "refs/heads/main" })
    );

    let server = Server::default();
    let host_of = host(KIND, &server, cx);
    for refused in [
        NewReview {
            description: "x".repeat(4001),
            ..review.clone()
        },
        NewReview {
            source_project: Some(project(KIND, "Web App/fork")),
            ..review
        },
    ] {
        let refusal = host_of.clone().create_review(site(), refused);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        refusal.await.expect_err("refused");
    }
    assert!(server.sent().is_empty());

    let server = Server::default();
    server.answer(200, json!({}));
    host(KIND, &server, cx)
        .close(site(), 7)
        .await
        .expect("abandoned");
    assert_eq!(server.sent()[0].body, json!({ "status": "abandoned" }));

    let server = Server::default();
    server.answer(
        200,
        json!({ "comments": [ { "id": 1, "content": "Hi", "commentType": "text",
            "author": { "displayName": "Dana" }, "publishedDate": "2026-12-01T00:00:00Z" } ] }),
    );
    let comment = host(KIND, &server, cx)
        .add_comment(site(), 7, "Hi".to_string())
        .await
        .expect("sent");
    assert_eq!(comment.body, "Hi");
    assert_eq!(
        server.sent()[0].body,
        json!({ "comments": [ { "parentCommentId": 0, "content": "Hi", "commentType": 1 } ],
                "status": 1 })
    );
}
