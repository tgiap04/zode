use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use futures::AsyncReadExt as _;
use futures::executor::block_on;
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Response};
use serde_json::{Value, json};

use crate::backend::GithubBackend;
use crate::error::GithubError;
use crate::fake_backend::{FakeGithubBackend, FakeWrite, fake_pull_request};
use crate::graphql::{data_or_error, parse_pull_request, parse_pull_request_details};
use crate::http_backend::HttpBackend;
use crate::model::{PullRequestState, RepositoryId};
use crate::pull_requests::{
    CheckState, ChecksState, MergeMethod, MergeStateStatus, Mergeable, ReviewDecision, ViewedState,
};
use crate::token::{GithubToken, TokenSource};

fn repository() -> RepositoryId {
    RepositoryId::new("octo", "repo").expect("a valid repository")
}

fn summary_json(rollup: Value) -> Value {
    json!({
        "id": "PR_7", "number": 7, "title": "Fix", "state": "OPEN", "isDraft": true,
        "author": {"login": "hubot"}, "headRefName": "fix", "headRefOid": "abc",
        "baseRefName": "main", "isCrossRepository": false,
        "url": "https://github.com/octo/repo/pull/7", "updatedAt": "2026-11-01T00:00:00Z",
        "reviewDecision": "CHANGES_REQUESTED",
        "statusCheckRollup": rollup,
        "reviewRequests": {"nodes": [
            {"requestedReviewer": {"__typename": "User", "login": "octocat"}},
            {"requestedReviewer": {"__typename": "Team"}}
        ]}
    })
}

#[test]
fn the_checks_rollup_reads_as_passing_failing_or_running() {
    let cases = [
        (json!({"state": "SUCCESS"}), Some(ChecksState::Passing)),
        (json!({"state": "FAILURE"}), Some(ChecksState::Failing)),
        (json!({"state": "ERROR"}), Some(ChecksState::Failing)),
        (json!({"state": "PENDING"}), Some(ChecksState::Running)),
        (json!({"state": "EXPECTED"}), Some(ChecksState::Running)),
        (Value::Null, None),
    ];
    for (rollup, expected) in cases {
        let pull_request = parse_pull_request(&summary_json(rollup.clone())).expect("parses");
        assert_eq!(pull_request.checks, expected, "{rollup}");
    }
    let pull_request = parse_pull_request(&summary_json(Value::Null)).expect("parses");
    assert_eq!(
        pull_request.review_decision,
        Some(ReviewDecision::ChangesRequested)
    );
    assert_eq!(
        pull_request.requested_reviewers,
        vec!["octocat".to_string()]
    );
    assert_eq!(pull_request.head_ref_oid, "abc");
    assert!(pull_request.is_draft);
}

fn details_json(head_ref: Value, mergeable: &str) -> Value {
    let mut pull_request = summary_json(json!({
        "state": "FAILURE",
        "contexts": {"totalCount": 3, "nodes": [
            {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://ci.example/1"},
            {"__typename": "CheckRun", "name": "lint", "status": "IN_PROGRESS", "conclusion": null, "detailsUrl": null},
            {"__typename": "StatusContext", "context": "deploy", "state": "SUCCESS", "targetUrl": "https://deploy.example"}
        ]}
    }));
    pull_request["body"] = json!("Body");
    pull_request["mergeable"] = json!(mergeable);
    pull_request["mergeStateStatus"] = json!("BLOCKED");
    pull_request["isInMergeQueue"] = json!(false);
    pull_request["isMergeQueueEnabled"] = json!(true);
    pull_request["viewerCanDeleteHeadRef"] = json!(true);
    pull_request["headRepository"] = json!({"nameWithOwner": "octo/repo"});
    pull_request["headRef"] = head_ref;
    pull_request["latestReviews"] = json!({"nodes": [
        {"author": {"login": "hubot"}, "state": "APPROVED", "submittedAt": "2026-11-01T00:00:00Z"}
    ]});
    pull_request["files"] = json!({"totalCount": 1, "nodes": [
        {"path": "src/lib.rs", "additions": 3, "deletions": 1, "changeType": "MODIFIED"}
    ]});
    json!({
        "id": "R_1", "mergeCommitAllowed": false, "squashMergeAllowed": true,
        "rebaseMergeAllowed": true, "deleteBranchOnMerge": false,
        "defaultBranchRef": {"name": "main"},
        "pullRequest": pull_request
    })
}

fn head_ref(protection: Value, update_rule: Value, rules: Value) -> Value {
    json!({
        "name": "fix", "target": {"oid": "abc"},
        "branchProtectionRule": protection, "refUpdateRule": update_rule,
        "rules": {"nodes": rules}
    })
}

#[test]
fn details_carry_checks_reviews_files_and_merge_settings() {
    let unprotected = head_ref(Value::Null, Value::Null, json!([]));
    let details =
        parse_pull_request_details(&details_json(unprotected, "UNKNOWN")).expect("parses");
    assert_eq!(details.mergeable, Mergeable::Unknown);
    assert_eq!(details.merge_state_status, MergeStateStatus::Blocked);
    assert!(details.is_merge_queue_enabled);
    let states = details
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.state))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        vec![
            ("build", CheckState::Failed),
            ("lint", CheckState::Running),
            ("deploy", CheckState::Passed)
        ]
    );
    assert_eq!(
        details.checks[0].url.as_deref(),
        Some("https://ci.example/1")
    );
    assert_eq!(details.reviews.len(), 1);
    assert_eq!(details.files[0].additions, 3);
    assert_eq!(
        details.settings.allowed_methods(),
        vec![MergeMethod::Squash, MergeMethod::Rebase]
    );
    assert_eq!(details.settings.default_branch.as_deref(), Some("main"));
    let head = details.head_branch.expect("a head branch");
    assert_eq!(head.oid.as_deref(), Some("abc"));
    assert!(!head.is_protected);
}

#[test]
fn a_head_branch_is_protected_by_a_rule_a_ruleset_or_an_update_rule() {
    let protected_heads = [
        head_ref(json!({"id": "BPR_1"}), Value::Null, json!([])),
        head_ref(Value::Null, json!({"allowsDeletions": false}), json!([])),
        head_ref(Value::Null, Value::Null, json!([{"type": "DELETION"}])),
    ];
    for head in protected_heads {
        let details =
            parse_pull_request_details(&details_json(head.clone(), "MERGEABLE")).expect("parses");
        assert!(
            details.head_branch.expect("a head branch").is_protected,
            "{head}"
        );
    }
    let deleted =
        parse_pull_request_details(&details_json(Value::Null, "CONFLICTING")).expect("parses");
    assert_eq!(deleted.head_branch, None);
    assert_eq!(deleted.mergeable, Mergeable::Conflicting);
}

#[test]
fn a_refused_mutation_reads_as_rejected() {
    let body = json!({
        "data": {"mergePullRequest": null},
        "errors": [{"type": "UNPROCESSABLE", "message": "Head branch was modified. Review and try the merge again."}]
    });
    assert_eq!(
        data_or_error(&body.to_string()),
        Err(GithubError::Rejected {
            message: "Head branch was modified. Review and try the merge again.".to_string()
        })
    );
}

/// Each request's JSON body, answered in turn with `answers`.
pub(crate) fn recording_backend(
    answers: Vec<Value>,
    cx: &mut TestAppContext,
) -> (HttpBackend, Arc<Mutex<Vec<Value>>>) {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let answers = Arc::new(Mutex::new(VecDeque::from(answers)));
    let client = FakeHttpClient::create({
        let sent = sent.clone();
        move |request| {
            let sent = sent.clone();
            let answer = answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            async move {
                let mut bytes = Vec::new();
                request.into_body().read_to_end(&mut bytes).await?;
                sent.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(serde_json::from_slice(&bytes).unwrap_or(Value::Null));
                let answer = answer.ok_or_else(|| anyhow::anyhow!("no answer was set up"))?;
                Ok(Response::builder()
                    .status(200)
                    .body(AsyncBody::from(answer.to_string()))?)
            }
        }
    });
    let token = GithubToken::new("ghu_secret", TokenSource::GhCli);
    let backend = cx.update(|cx| HttpBackend::new(client, token, cx));
    (backend, sent)
}

#[gpui::test]
async fn a_merge_is_always_guarded_by_the_head_it_was_shown(cx: &mut TestAppContext) {
    let merged =
        json!({"data": {"mergePullRequest": {"pullRequest": {"id": "PR_7", "state": "MERGED"}}}});
    let (backend, sent) = recording_backend(vec![merged], cx);
    backend
        .merge_pull_request("PR_7".to_string(), MergeMethod::Squash, "abc".to_string())
        .await
        .expect("merged");
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let variables = &sent[0]["variables"];
    assert_eq!(variables["pullRequestId"], json!("PR_7"));
    assert_eq!(variables["mergeMethod"], json!("SQUASH"));
    assert_eq!(variables["expectedHeadOid"], json!("abc"));
    assert!(
        sent[0]["query"]
            .as_str()
            .is_some_and(|query| query.contains("expectedHeadOid: $expectedHeadOid")),
        "the guard is part of the mutation"
    );
}

#[gpui::test]
async fn a_branch_is_deleted_only_at_the_merged_commit(cx: &mut TestAppContext) {
    let done = json!({"data": {"updateRefs": {"clientMutationId": null}}});
    let (backend, sent) = recording_backend(vec![done], cx);
    backend
        .delete_branch_at("R_1".to_string(), "fix".to_string(), "abc".to_string())
        .await
        .expect("deleted");
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let variables = &sent[0]["variables"];
    assert_eq!(variables["refName"], json!("refs/heads/fix"));
    assert_eq!(variables["expectedOid"], json!("abc"));
    assert_eq!(
        variables["deletedOid"],
        json!("0000000000000000000000000000000000000000")
    );
}

#[test]
fn the_fake_refuses_a_merge_once_the_head_moved() {
    let backend =
        FakeGithubBackend::new().with_pull_request(&repository(), fake_pull_request(7, "Fix"));
    let shown = block_on(backend.pull_request(&repository(), 7))
        .expect("read")
        .head_ref_oid;
    backend.push_to_pull_request(&repository(), 7, "def");
    let refused =
        block_on(backend.merge_pull_request("PR_7".to_string(), MergeMethod::Merge, shown.clone()));
    assert!(matches!(refused, Err(GithubError::Rejected { .. })));
    assert_eq!(
        backend.writes(),
        vec![FakeWrite::MergePullRequest(
            "PR_7".to_string(),
            MergeMethod::Merge,
            shown
        )]
    );
}

#[test]
fn details_without_the_newer_fields_still_parse() {
    let unprotected = head_ref(Value::Null, Value::Null, json!([]));
    let details =
        parse_pull_request_details(&details_json(unprotected, "MERGEABLE")).expect("parses");
    assert_eq!(details.created_at, None);
    assert_eq!(details.author_avatar_url, None);
    assert_eq!(details.commits_total, 0);
    assert!(details.commits.is_empty());
    assert!(details.labels.is_empty());
    assert!(details.linked_issues.is_empty());
    assert_eq!(details.checks[0].started_at, None);
    assert_eq!(details.checks[0].completed_at, None);
}

#[test]
fn details_carry_commits_labels_linked_issues_dates_and_check_times() {
    let unprotected = head_ref(Value::Null, Value::Null, json!([]));
    let mut repository = details_json(unprotected, "MERGEABLE");
    let pull_request = &mut repository["pullRequest"];
    pull_request["createdAt"] = json!("2026-08-01T10:00:00Z");
    pull_request["author"] = json!({
        "login": "hubot",
        "avatarUrl": "https://avatars.githubusercontent.com/u/1?v=4"
    });
    pull_request["commits"] = json!({"totalCount": 2, "nodes": [
        {"commit": {
            "oid": "aaaaaaaaaaaa1111",
            "messageHeadline": "first",
            "authoredDate": "2026-08-01T09:00:00Z",
            "author": {"name": "Hu Bot", "user": {"login": "hubot"}}
        }},
        {"commit": {
            "oid": "bbbbbbbbbbbb2222",
            "messageHeadline": "second",
            "authoredDate": null,
            "author": {"name": "Someone Else", "user": null}
        }}
    ]});
    pull_request["labels"] = json!({"nodes": [
        {"name": "bug", "color": "d73a4a", "description": null}
    ]});
    pull_request["closingIssuesReferences"] = json!({"nodes": [
        {"number": 26, "title": "Settings sync", "repository": {"nameWithOwner": "octo/repo"}}
    ]});
    pull_request["statusCheckRollup"]["contexts"]["nodes"][0]["startedAt"] =
        json!("2026-08-01T10:00:00Z");
    pull_request["statusCheckRollup"]["contexts"]["nodes"][0]["completedAt"] =
        json!("2026-08-01T10:02:41Z");
    let details = parse_pull_request_details(&repository).expect("parses");
    assert_eq!(details.created_at.as_deref(), Some("2026-08-01T10:00:00Z"));
    assert_eq!(
        details.author_avatar_url.as_deref(),
        Some("https://avatars.githubusercontent.com/u/1?v=4")
    );
    assert_eq!(details.commits_total, 2);
    assert_eq!(details.commits[0].oid, "aaaaaaaaaaaa1111");
    assert_eq!(details.commits[0].message_headline, "first");
    assert_eq!(details.commits[0].author.as_deref(), Some("hubot"));
    assert_eq!(details.commits[1].author.as_deref(), Some("Someone Else"));
    assert_eq!(details.commits[1].authored_date, None);
    assert_eq!(details.labels[0].name, "bug");
    assert_eq!(details.linked_issues[0].number, 26);
    assert_eq!(details.linked_issues[0].repository, "octo/repo");
    assert_eq!(
        details.checks[0].started_at.as_deref(),
        Some("2026-08-01T10:00:00Z")
    );
    assert_eq!(
        details.checks[0].completed_at.as_deref(),
        Some("2026-08-01T10:02:41Z")
    );
}

#[gpui::test]
async fn closing_and_reopening_send_one_guarded_mutation_each(cx: &mut TestAppContext) {
    let closed =
        json!({"data": {"closePullRequest": {"pullRequest": {"id": "PR_7", "state": "CLOSED"}}}});
    let reopened =
        json!({"data": {"reopenPullRequest": {"pullRequest": {"id": "PR_7", "state": "OPEN"}}}});
    let (backend, sent) = recording_backend(vec![closed, reopened], cx);
    backend
        .close_pull_request("PR_7".to_string())
        .await
        .expect("closed");
    backend
        .reopen_pull_request("PR_7".to_string())
        .await
        .expect("reopened");
    let sent = sent.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["variables"], json!({"pullRequestId": "PR_7"}));
    assert_eq!(sent[1]["variables"], json!({"pullRequestId": "PR_7"}));
    let query = |index: usize| {
        sent[index]["query"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    assert!(query(0).contains("closePullRequest"));
    assert!(query(1).contains("reopenPullRequest"));
}

#[gpui::test]
async fn a_refused_close_reads_as_an_error_and_not_as_done(cx: &mut TestAppContext) {
    let refused = json!({
        "data": {"closePullRequest": null},
        "errors": [{"type": "FORBIDDEN", "message": "Resource not accessible by integration"}]
    });
    let (backend, _) = recording_backend(vec![refused], cx);
    let result = backend.close_pull_request("PR_7".to_string()).await;
    assert!(result.is_err(), "{result:?}");
}

fn fake_with_one_pull_request() -> FakeGithubBackend {
    FakeGithubBackend::new().with_pull_request(&repository(), fake_pull_request(7, "Fix"))
}

fn fake_state_of(backend: &FakeGithubBackend) -> PullRequestState {
    block_on(backend.pull_request(&repository(), 7))
        .expect("read")
        .state
}

#[test]
fn the_fake_closes_and_reopens_a_pull_request_in_its_list_and_its_details() {
    let backend = fake_with_one_pull_request();
    block_on(backend.close_pull_request("PR_7".to_string())).expect("closed");
    assert_eq!(fake_state_of(&backend), PullRequestState::Closed);
    let details = block_on(backend.pull_request_details(&repository(), 7)).expect("details");
    assert_eq!(details.pull_request.state, PullRequestState::Closed);
    block_on(backend.reopen_pull_request("PR_7".to_string())).expect("reopened");
    assert_eq!(fake_state_of(&backend), PullRequestState::Open);
    assert_eq!(
        backend.writes(),
        vec![
            FakeWrite::ClosePullRequest("PR_7".to_string()),
            FakeWrite::ReopenPullRequest("PR_7".to_string()),
        ]
    );
}

#[test]
fn a_failed_close_or_reopen_leaves_the_state_as_it_was() {
    let backend = fake_with_one_pull_request();
    backend.set_failure(Some(GithubError::Rejected {
        message: "no".to_string(),
    }));
    assert!(block_on(backend.close_pull_request("PR_7".to_string())).is_err());
    assert!(block_on(backend.reopen_pull_request("PR_7".to_string())).is_err());
    backend.set_failure(None);
    assert_eq!(fake_state_of(&backend), PullRequestState::Open);
    assert!(backend.writes().is_empty());
}

#[test]
fn a_merged_pull_request_can_be_neither_closed_nor_reopened() {
    let backend = fake_with_one_pull_request();
    let head = block_on(backend.pull_request(&repository(), 7))
        .expect("read")
        .head_ref_oid;
    block_on(backend.merge_pull_request("PR_7".to_string(), MergeMethod::Merge, head))
        .expect("merged");
    for result in [
        block_on(backend.close_pull_request("PR_7".to_string())),
        block_on(backend.reopen_pull_request("PR_7".to_string())),
    ] {
        assert!(
            matches!(result, Err(GithubError::Rejected { .. })),
            "{result:?}"
        );
    }
    assert_eq!(fake_state_of(&backend), PullRequestState::Merged);
}

#[test]
fn closing_a_pull_request_that_is_not_there_is_not_found() {
    let backend = fake_with_one_pull_request();
    assert_eq!(
        block_on(backend.close_pull_request("PR_404".to_string())),
        Err(GithubError::NotFound)
    );
}

#[test]
fn details_say_which_files_the_viewer_has_viewed() {
    let unprotected = head_ref(Value::Null, Value::Null, json!([]));
    let mut repository = details_json(unprotected, "MERGEABLE");
    let file = |path: &str, state: &str| {
        json!({"path": path, "additions": 1, "deletions": 0, "changeType": "MODIFIED",
               "viewerViewedState": state})
    };
    repository["pullRequest"]["files"] = json!({"totalCount": 3, "nodes": [
        file("a", "VIEWED"), file("b", "DISMISSED"), file("c", "UNVIEWED")
    ]});
    let details = parse_pull_request_details(&repository).expect("parses");
    let viewed = details
        .files
        .iter()
        .map(|file| file.viewed)
        .collect::<Vec<_>>();
    assert_eq!(
        viewed,
        vec![
            ViewedState::Viewed,
            ViewedState::ChangedSinceViewed,
            ViewedState::Unviewed
        ]
    );
}
