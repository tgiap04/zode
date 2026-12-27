use std::path::Path;

use futures::executor::block_on;
use serde_json::{Value, json};

use crate::backend::GithubBackend as _;
use crate::fake_backend::{FakeGithubBackend, fake_pull_request};
use crate::graphql::parse_pull_request_details;
use crate::graphql_lifecycle::branch_pull_requests_document;
use crate::graphql_schema_check::{Schema, check_document};
use crate::model::{PullRequestState, RepositoryId};
use crate::pull_requests::{
    AutoMerge, MAX_BRANCHES_PER_LOOKUP, MergeMethod, MergeQueueEntry, MergeQueueState,
};

fn details_answer(extra: Value) -> Value {
    let mut pull_request = json!({
        "id": "PR_7", "number": 7, "title": "Fix", "state": "OPEN", "isDraft": false,
        "headRefName": "fix", "headRefOid": "abc", "baseRefName": "main",
        "isCrossRepository": false, "url": "https://github.com/octo/repo/pull/7",
        "updatedAt": "2026-11-01T00:00:00Z"
    });
    if let (Some(pull_request), Value::Object(extra)) = (pull_request.as_object_mut(), extra) {
        pull_request.extend(extra);
    }
    json!({ "id": "R_1", "pullRequest": pull_request })
}

#[test]
fn details_say_what_the_viewer_may_do_and_what_is_already_set() {
    let details = parse_pull_request_details(&details_answer(json!({
        "viewerCanUpdate": true,
        "viewerCanEnableAutoMerge": true,
        "viewerCanDisableAutoMerge": true,
        "autoMergeRequest": {"mergeMethod": "SQUASH", "enabledBy": {"login": "hubot"}},
        "mergeQueueEntry": {"position": 3, "state": "AWAITING_CHECKS"}
    })))
    .expect("parses");
    assert!(details.viewer_can_update);
    assert!(details.viewer_can_enable_auto_merge);
    assert!(details.viewer_can_disable_auto_merge);
    assert_eq!(
        details.auto_merge,
        Some(AutoMerge {
            method: Some(MergeMethod::Squash),
            enabled_by: Some("hubot".to_string())
        })
    );
    assert_eq!(
        details.merge_queue_entry,
        Some(MergeQueueEntry {
            position: 3,
            state: MergeQueueState::AwaitingChecks
        })
    );
}

#[test]
fn details_without_them_allow_nothing() {
    let details = parse_pull_request_details(&details_answer(json!({
        "autoMergeRequest": null, "mergeQueueEntry": null
    })))
    .expect("parses");
    assert!(!details.viewer_can_update);
    assert!(!details.viewer_can_enable_auto_merge);
    assert!(details.auto_merge.is_none());
    assert!(details.merge_queue_entry.is_none());
}

#[test]
fn the_branch_lookup_document_fits_githubs_schema_at_every_size() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-data/schema.docs.graphql");
    let source = std::fs::read_to_string(&path).expect("the schema is checked in");
    let schema = Schema::parse(&source).expect("GitHub's schema parses");
    for count in [1, MAX_BRANCHES_PER_LOOKUP] {
        let document = branch_pull_requests_document(count);
        assert_eq!(check_document(&schema, &document), Vec::<String>::new());
        assert_eq!(document.matches("headRefName:").count(), count * 2);
    }
}

#[test]
fn the_fake_looks_branches_up_as_the_client_does() {
    let repository = RepositoryId::new("octo", "repo").expect("a valid repository");
    let fork = RepositoryId::new("hubot", "repo").expect("a valid repository");
    let pull_request = |number: u64, branch: &str, state: PullRequestState| {
        let mut pull_request = fake_pull_request(number, "Fix");
        pull_request.head_ref_name = branch.to_string();
        pull_request.state = state;
        pull_request
    };
    let fake = FakeGithubBackend::new()
        .with_pull_request(
            &repository,
            pull_request(1, "fix", PullRequestState::Merged),
        )
        .with_pull_request(&repository, pull_request(2, "fix", PullRequestState::Open))
        .with_pull_request(
            &repository,
            pull_request(3, "old", PullRequestState::Merged),
        )
        .with_pull_request(
            &repository,
            pull_request(4, "gone", PullRequestState::Closed),
        );
    let branches = ["fix", "old", "gone"].map(str::to_string).to_vec();
    let found = block_on(fake.branch_pull_requests(&repository, &repository, branches.clone()))
        .expect("reads");
    assert_eq!(found.len(), 2);
    assert_eq!(found["fix"].number, 2);
    assert_eq!(found["old"].number, 3);
    let from_fork =
        block_on(fake.branch_pull_requests(&repository, &fork, branches)).expect("reads");
    assert!(from_fork.is_empty());
}
