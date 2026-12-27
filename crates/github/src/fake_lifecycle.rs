//! Drafts, auto-merge, the merge queue, stacks and branch lookups for the
//! fake backend.

use std::collections::{HashMap, VecDeque};

use futures::channel::oneshot;

use crate::error::{GithubError, GithubResult};
use crate::model::{PullRequest, PullRequestState, RepositoryId};
use crate::pull_requests::{
    AutoMerge, BranchPullRequest, MergeMethod, MergeQueueEntry, MergeQueueState,
    PullRequestDetails, PullRequestStack, StackedPullRequest,
};

#[derive(Default)]
pub(crate) struct FakeLifecycle {
    /// Failures the next lifecycle writes answer with, one each, and whether
    /// the change is made all the same.
    pub(crate) failures: VecDeque<(GithubError, bool)>,
    /// Holds for the next lifecycle writes, in order.
    pub(crate) held_writes: VecDeque<oneshot::Receiver<()>>,
}

/// A change to one pull request as it is listed and as its page shows it.
pub(crate) enum LifecycleChange {
    Draft(bool),
    EnableAutoMerge {
        method: MergeMethod,
        expected_head_oid: String,
        enabled_by: Option<String>,
    },
    DisableAutoMerge,
    Enqueue {
        expected_head_oid: String,
    },
    Dequeue,
}

fn rejected(message: &str) -> GithubError {
    GithubError::Rejected {
        message: message.to_string(),
    }
}

fn check_head(details: &PullRequestDetails, expected_head_oid: &str) -> GithubResult<()> {
    if details.pull_request.head_ref_oid == expected_head_oid {
        Ok(())
    } else {
        Err(rejected("Head branch was modified. Review and try again."))
    }
}

/// Applies `change` as GitHub would, or refuses it.
pub(crate) fn apply_lifecycle_change(
    pull_requests: &mut [(RepositoryId, PullRequest)],
    details: &mut [(RepositoryId, PullRequestDetails)],
    id: &str,
    change: &LifecycleChange,
) -> GithubResult<()> {
    let queued = details
        .iter()
        .filter(|(_, details)| details.merge_queue_entry.is_some())
        .count() as u64;
    let (_, shown) = details
        .iter_mut()
        .find(|(_, details)| details.pull_request.id == id)
        .ok_or(GithubError::NotFound)?;
    if shown.pull_request.state != PullRequestState::Open {
        return Err(rejected("Pull request is not open."));
    }
    match change {
        LifecycleChange::Draft(draft) => {
            if !shown.viewer_can_update {
                return Err(rejected("You may not change this pull request."));
            }
            shown.pull_request.is_draft = *draft;
            for (_, pull_request) in pull_requests {
                if pull_request.id == id {
                    pull_request.is_draft = *draft;
                }
            }
        }
        LifecycleChange::EnableAutoMerge {
            method,
            expected_head_oid,
            enabled_by,
        } => {
            if !shown.viewer_can_enable_auto_merge {
                return Err(rejected("Pull request is in clean status."));
            }
            check_head(shown, expected_head_oid)?;
            shown.auto_merge = Some(AutoMerge {
                method: Some(*method),
                enabled_by: enabled_by.clone(),
            });
            shown.viewer_can_enable_auto_merge = false;
            shown.viewer_can_disable_auto_merge = true;
        }
        LifecycleChange::DisableAutoMerge => {
            if shown.auto_merge.take().is_none() {
                return Err(rejected("Auto-merge is not enabled."));
            }
            shown.viewer_can_disable_auto_merge = false;
            shown.viewer_can_enable_auto_merge = true;
        }
        LifecycleChange::Enqueue { expected_head_oid } => {
            if !shown.is_merge_queue_enabled || shown.is_in_merge_queue {
                return Err(rejected("Pull request cannot be added to a merge queue."));
            }
            check_head(shown, expected_head_oid)?;
            shown.is_in_merge_queue = true;
            shown.merge_queue_entry = Some(MergeQueueEntry {
                position: queued + 1,
                state: MergeQueueState::Queued,
            });
        }
        LifecycleChange::Dequeue => {
            if !shown.is_in_merge_queue {
                return Err(rejected("Pull request is not in the merge queue."));
            }
            shown.is_in_merge_queue = false;
            shown.merge_queue_entry = None;
        }
    }
    Ok(())
}

/// The open pull requests of `repository` from its own branches, around
/// `head_branch` and `base_branch`.
pub(crate) fn fake_stack(
    repository: &RepositoryId,
    pull_requests: &[(RepositoryId, PullRequest)],
    head_branch: &str,
    base_branch: &str,
) -> PullRequestStack {
    let open = || {
        pull_requests
            .iter()
            .filter(|(of, pull_request)| {
                of == repository
                    && pull_request.state == PullRequestState::Open
                    && !pull_request.is_cross_repository
            })
            .map(|(_, pull_request)| pull_request)
    };
    let entry = |pull_request: &PullRequest| StackedPullRequest {
        number: pull_request.number,
        title: pull_request.title.clone(),
        is_draft: pull_request.is_draft,
        head_ref_name: pull_request.head_ref_name.clone(),
        base_ref_name: pull_request.base_ref_name.clone(),
    };
    PullRequestStack {
        below: open()
            .filter(|pull_request| pull_request.head_ref_name == base_branch)
            .map(entry)
            .collect(),
        more_below: false,
        above: open()
            .filter(|pull_request| pull_request.base_ref_name == head_branch)
            .map(entry)
            .collect(),
        more_above: false,
    }
}

/// The pull request of each branch of `head`: the newest open one, else the
/// newest merged one, by number. A fork is known only for one with details.
pub(crate) fn fake_branch_pull_requests(
    repository: &RepositoryId,
    head: &RepositoryId,
    pull_requests: &[(RepositoryId, PullRequest)],
    details: &[(RepositoryId, PullRequestDetails)],
    branches: &[String],
) -> HashMap<String, BranchPullRequest> {
    let comes_from_head = |pull_request: &PullRequest| {
        if !pull_request.is_cross_repository {
            return head == repository;
        }
        details.iter().any(|(of, details)| {
            of == repository
                && details.pull_request.number == pull_request.number
                && details
                    .head_repository
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&head.full_name()))
        })
    };
    branches
        .iter()
        .filter_map(|branch| {
            let newest = |state: PullRequestState| {
                pull_requests
                    .iter()
                    .filter(|(of, pull_request)| {
                        of == repository
                            && pull_request.state == state
                            && &pull_request.head_ref_name == branch
                            && comes_from_head(pull_request)
                    })
                    .map(|(_, pull_request)| pull_request)
                    .max_by_key(|pull_request| pull_request.number)
            };
            let found =
                newest(PullRequestState::Open).or_else(|| newest(PullRequestState::Merged))?;
            Some((
                branch.clone(),
                BranchPullRequest {
                    number: found.number,
                    title: found.title.clone(),
                    state: found.state,
                    is_draft: found.is_draft,
                    review_decision: found.review_decision,
                    checks: found.checks,
                },
            ))
        })
        .collect()
}
