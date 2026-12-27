//! Auto-merge, the merge queue, stacks and the pull requests of branches, as
//! GitHub's GraphQL API answers them.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde_json::Value;

use crate::error::{GithubError, GithubResult, unexpected};
use crate::graphql::{bool_at, nodes, number_at, optional_string_at, string_at};
use crate::graphql_pull_requests::{checks_state, pull_request_state, review_decision};
use crate::model::{PullRequestState, RepositoryId};
use crate::pull_requests::{
    AutoMerge, BranchPullRequest, MAX_BRANCHES_PER_LOOKUP, MergeMethod, MergeQueueEntry,
    MergeQueueState, PullRequestStack, StackedPullRequest,
};

pub(crate) fn parse_auto_merge(request: &Value) -> Option<AutoMerge> {
    request.is_object().then(|| AutoMerge {
        method: match request.get("mergeMethod").and_then(Value::as_str) {
            Some("MERGE") => Some(MergeMethod::Merge),
            Some("SQUASH") => Some(MergeMethod::Squash),
            Some("REBASE") => Some(MergeMethod::Rebase),
            _ => None,
        },
        enabled_by: request
            .get("enabledBy")
            .and_then(|actor| optional_string_at(actor, "login")),
    })
}

pub(crate) fn parse_merge_queue_entry(entry: &Value) -> Option<MergeQueueEntry> {
    Some(MergeQueueEntry {
        position: entry.get("position").and_then(Value::as_u64)?,
        state: match entry.get("state").and_then(Value::as_str) {
            Some("AWAITING_CHECKS") => MergeQueueState::AwaitingChecks,
            Some("MERGEABLE") => MergeQueueState::Mergeable,
            Some("UNMERGEABLE") => MergeQueueState::Unmergeable,
            Some("LOCKED") => MergeQueueState::Locked,
            _ => MergeQueueState::Queued,
        },
    })
}

/// `repository` is the answer's `repository` object. Pull requests from
/// forks are left out: their branch names are not branches of this
/// repository.
pub(crate) fn parse_stack(repository: &Value) -> GithubResult<PullRequestStack> {
    let list = |name: &str| -> GithubResult<(Vec<StackedPullRequest>, bool)> {
        let connection = repository
            .get(name)
            .ok_or_else(|| unexpected(format!("`{name}` is missing")))?;
        let entries = nodes(connection)
            .filter(|node| !bool_at(node, "isCrossRepository"))
            .map(|node| {
                Ok(StackedPullRequest {
                    number: number_at(node, "number")?,
                    title: string_at(node, "title")?,
                    is_draft: bool_at(node, "isDraft"),
                    head_ref_name: string_at(node, "headRefName")?,
                    base_ref_name: string_at(node, "baseRefName")?,
                })
            })
            .collect::<GithubResult<_>>()?;
        let more = connection
            .get("pageInfo")
            .is_some_and(|page_info| bool_at(page_info, "hasNextPage"));
        Ok((entries, more))
    };
    let (below, more_below) = list("below")?;
    let (above, more_above) = list("above")?;
    Ok(PullRequestStack {
        below,
        more_below,
        above,
        more_above,
    })
}

/// One query with two aliased lists for each of `count` branches, which are
/// given as `$branch0`, `$branch1` and so on.
pub(crate) fn branch_pull_requests_document(count: usize) -> String {
    let mut variables = String::from("$owner: String!, $name: String!");
    let mut lists = String::new();
    for index in 0..count {
        // Writing to a `String` cannot fail.
        write!(variables, ", $branch{index}: String!").ok();
        for (alias, state) in [("open", "OPEN"), ("merged", "MERGED")] {
            write!(
                lists,
                "{alias}{index}: pullRequests(first: 10, headRefName: $branch{index}, \
                 states: [{state}], orderBy: {{ field: CREATED_AT, direction: DESC }}) \
                 {{ nodes {{ ...BranchPullRequest }} }}\n"
            )
            .ok();
        }
    }
    format!(
        "query BranchPullRequests({variables}) {{\n\
         repository(owner: $owner, name: $name) {{\n{lists}}}\n}}\n\
         fragment BranchPullRequest on PullRequest {{\n\
         number title state isDraft reviewDecision\n\
         statusCheckRollup {{ state }}\n\
         headRepository {{ nameWithOwner }}\n}}\n"
    )
}

pub(crate) fn too_many_branches() -> GithubError {
    GithubError::Rejected {
        message: format!("At most {MAX_BRANCHES_PER_LOOKUP} branches can be looked up at once."),
    }
}

/// By branch name, the newest open pull request from that branch of `head`,
/// else the newest merged one. `repository` is the answer's `repository`
/// object, asked for with [`branch_pull_requests_document`].
pub(crate) fn parse_branch_pull_requests(
    repository: &Value,
    head: &RepositoryId,
    branches: &[String],
) -> GithubResult<HashMap<String, BranchPullRequest>> {
    let head = head.full_name();
    let mut found = HashMap::new();
    for (index, branch) in branches.iter().enumerate() {
        for alias in ["open", "merged"] {
            let alias = format!("{alias}{index}");
            let connection = repository
                .get(&alias)
                .ok_or_else(|| unexpected(format!("`{alias}` is missing")))?;
            let newest = nodes(connection).find(|node| {
                node.get("headRepository")
                    .and_then(|repository| optional_string_at(repository, "nameWithOwner"))
                    .is_some_and(|name| name.eq_ignore_ascii_case(&head))
            });
            if let Some(node) = newest {
                let state: PullRequestState = pull_request_state(node)?;
                found.insert(
                    branch.clone(),
                    BranchPullRequest {
                        number: number_at(node, "number")?,
                        title: string_at(node, "title")?,
                        state,
                        is_draft: bool_at(node, "isDraft"),
                        review_decision: review_decision(node),
                        checks: node
                            .get("statusCheckRollup")
                            .and_then(|rollup| rollup.get("state"))
                            .and_then(Value::as_str)
                            .and_then(checks_state),
                    },
                );
                break;
            }
        }
    }
    Ok(found)
}
