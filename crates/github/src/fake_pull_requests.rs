//! Pull request details for the fake backend.

use crate::error::{GithubError, GithubResult};
use crate::fake_backend::fake_pull_request;
use crate::model::{PullRequest, PullRequestState, RepositoryId};
use crate::pull_requests::{
    HeadBranch, MergeSettings, MergeStateStatus, Mergeable, NewPullRequest, PullRequestDetails,
    PullRequestLink,
};
use crate::reviews::Reactions;

/// Details for `pull_request` as a plain repository would answer: mergeable,
/// every merge method allowed, an unprotected head branch at the pull
/// request's head, no merge queue, `main` as the default branch.
pub fn fake_pull_request_details(pull_request: PullRequest) -> PullRequestDetails {
    let head_branch = (!pull_request.is_cross_repository).then(|| HeadBranch {
        name: pull_request.head_ref_name.clone(),
        oid: Some(pull_request.head_ref_oid.clone()),
        is_protected: false,
    });
    PullRequestDetails {
        body: String::new(),
        reactions: Reactions {
            viewer_can_react: true,
            counts: Vec::new(),
        },
        mergeable: Mergeable::Mergeable,
        merge_state_status: MergeStateStatus::Clean,
        is_in_merge_queue: false,
        is_merge_queue_enabled: false,
        viewer_can_delete_head_ref: !pull_request.is_cross_repository,
        viewer_can_update: true,
        viewer_can_enable_auto_merge: false,
        viewer_can_disable_auto_merge: false,
        auto_merge: None,
        merge_queue_entry: None,
        head_repository: Some("octo/repo".to_string()),
        head_branch,
        checks: Vec::new(),
        checks_total: 0,
        reviews: Vec::new(),
        files: Vec::new(),
        files_total: 0,
        settings: MergeSettings {
            repository_node_id: "R_octo_repo".to_string(),
            merge_commit_allowed: true,
            squash_merge_allowed: true,
            rebase_merge_allowed: true,
            delete_branch_on_merge: false,
            default_branch: Some("main".to_string()),
        },
        created_at: None,
        author_avatar_url: None,
        commits_total: 0,
        commits: Vec::new(),
        labels: Vec::new(),
        linked_issues: Vec::new(),
        pull_request,
    }
}

/// The owner and the branch a new pull request comes from.
pub(crate) fn head_parts<'a>(repository: &'a RepositoryId, head: &'a str) -> (&'a str, &'a str) {
    head.split_once(':').unwrap_or((repository.owner(), head))
}

/// The details of a pull request opened as `number`, or GitHub's refusal of
/// a second one from the same head to the same base.
pub(crate) fn open_fake_pull_request(
    repository: &RepositoryId,
    number: u64,
    new: NewPullRequest,
    existing: &[PullRequestLink],
) -> GithubResult<PullRequestDetails> {
    let (owner, branch) = head_parts(repository, &new.head);
    if existing.iter().any(|existing| existing.base == new.base) {
        return Err(GithubError::Rejected {
            message: format!(
                "Validation Failed: A pull request already exists for {owner}:{branch}."
            ),
        });
    }
    let mut pull_request = fake_pull_request(number, &new.title);
    pull_request.head_ref_name = branch.to_string();
    pull_request.base_ref_name = new.base;
    pull_request.is_draft = new.draft;
    let head_repository = new.head_repository.as_deref().unwrap_or(repository.name());
    let head_repository = format!("{owner}/{head_repository}");
    pull_request.is_cross_repository = head_repository != repository.full_name();
    pull_request.url = format!("https://github.com/{repository}/pull/{number}");
    let mut details = fake_pull_request_details(pull_request);
    details.body = new.body;
    details.head_repository = Some(head_repository);
    Ok(details)
}

pub(crate) fn fake_pull_request_link(pull_request: &PullRequest) -> PullRequestLink {
    PullRequestLink {
        number: pull_request.number,
        url: pull_request.url.clone(),
        title: pull_request.title.clone(),
        base: pull_request.base_ref_name.clone(),
    }
}

/// The open pull requests of `repository` from `branch` of `head`. A fork is
/// known only for one with details.
pub(crate) fn open_fake_pull_requests_for(
    repository: &RepositoryId,
    pull_requests: &[(RepositoryId, PullRequest)],
    details: &[(RepositoryId, PullRequestDetails)],
    head: &str,
    branch: &str,
) -> Vec<PullRequestLink> {
    let comes_from = |pull_request: &PullRequest| {
        if !pull_request.is_cross_repository {
            return Some(repository.full_name());
        }
        details
            .iter()
            .find(|(of, details)| {
                of == repository && details.pull_request.number == pull_request.number
            })
            .and_then(|(_, details)| details.head_repository.clone())
    };
    pull_requests
        .iter()
        .filter(|(of, _)| of == repository)
        .map(|(_, pull_request)| pull_request)
        .filter(|pull_request| {
            pull_request.state == PullRequestState::Open
                && pull_request.head_ref_name == branch
                && comes_from(pull_request).is_some_and(|known| known.eq_ignore_ascii_case(head))
        })
        .map(fake_pull_request_link)
        .collect()
}
