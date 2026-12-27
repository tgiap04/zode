//! The pull request of the branch an open folder has checked out, for a paired
//! device: read and acted on with the computer's own GitHub sign-in, which
//! never leaves it.

use std::sync::Arc;

use git_ui::pull_request_host::remote_head;
use github::{
    CheckState, FileChange, GithubBackend, GithubError, MergeMethod, NewReview, PullRequestDetails,
    PullRequestState, RepositoryId, ReviewDecision, ReviewEvent, parse_github_remote,
    resolve_token,
};
use github_ui::{GithubEnvironment, MergeAvailability, merge_availability, session_token};
use gpui::{AsyncApp, Entity};
use project::git_store::Repository;
use remote_relay_protocol::{
    FileState, MergeChoice, PullRequestCheck, PullRequestFile, PullRequestSummary, ReviewVerdict,
    error_code, workspace_error,
};

use crate::{file_browse::BrowseError, session_history::clip};

/// The longest comment or review a device may write.
pub(crate) const MAX_COMMENT_BYTES: usize = 64 * 1024;
/// The longest description passed on, in characters.
const MAX_DESCRIPTION_CHARS: usize = 64 * 1024;
/// The most pages of changed files looked through for one file's diff.
const MAX_FILE_PAGES: usize = 30;

/// `error` for a device. A write that may have reached GitHub says so: it is
/// not to be tried again without looking.
fn github_error(error: GithubError) -> BrowseError {
    let code = match &error {
        error if error.may_have_been_applied() => workspace_error::UNCONFIRMED,
        GithubError::NotSignedIn | GithubError::TokenRevoked | GithubError::Keychain { .. } => {
            workspace_error::NEEDS_COMPUTER
        }
        GithubError::NotFound => error_code::NOT_FOUND,
        _ => workspace_error::REFUSED,
    };
    BrowseError::new(code, error.to_string())
}

async fn signed_in(cx: &mut AsyncApp) -> Result<Arc<dyn GithubBackend>, BrowseError> {
    let (environment, held) = cx.update(|cx| (GithubEnvironment::get(cx), session_token(cx)));
    let token = match held {
        Some(token) => token,
        None => resolve_token(&*environment.credentials, &*environment.gh_host, cx)
            .await
            .map_err(github_error)?,
    };
    Ok(cx.update(|cx| (environment.make_backend)(token, cx)))
}

/// Where the branch checked out is on GitHub, and the repositories it may have
/// a pull request in: the one a fork was made from first.
struct Route {
    head: RepositoryId,
    branch: String,
    bases: Vec<RepositoryId>,
}

fn route(repository: &Repository) -> Option<Route> {
    let head = remote_head(repository).ok()?;
    let mut bases: Vec<RepositoryId> = Vec::new();
    for url in [
        &repository.remote_upstream_url,
        &repository.remote_origin_url,
    ] {
        if let Some(base) = url.as_deref().and_then(parse_github_remote)
            && !bases.contains(&base)
        {
            bases.push(base);
        }
    }
    Some(Route {
        head: parse_github_remote(head.url.as_deref()?)?,
        branch: head.branch.to_string(),
        bases,
    })
}

struct Found {
    backend: Arc<dyn GithubBackend>,
    base: RepositoryId,
    number: u64,
}

async fn find(
    repository: &Entity<Repository>,
    cx: &mut AsyncApp,
) -> Result<Option<Found>, BrowseError> {
    let route = repository
        .read_with(cx, |repository, _| route(repository))
        .ok_or_else(|| {
            BrowseError::new(
                workspace_error::UNSUPPORTED,
                "This branch is not on GitHub.",
            )
        })?;
    let backend = signed_in(cx).await?;
    for base in route.bases {
        let found = backend
            .branch_pull_requests(&base, &route.head, vec![route.branch.clone()])
            .await
            .map_err(github_error)?
            .remove(&route.branch);
        if let Some(found) = found {
            return Ok(Some(Found {
                backend,
                base,
                number: found.number,
            }));
        }
    }
    Ok(None)
}

/// The branch's pull request, if it is still the one the device was shown.
async fn find_shown(
    repository: &Entity<Repository>,
    number: u64,
    cx: &mut AsyncApp,
) -> Result<Found, BrowseError> {
    find(repository, cx)
        .await?
        .filter(|found| found.number == number)
        .ok_or_else(|| {
            BrowseError::new(
                workspace_error::CHANGED,
                "the branch checked out is not the one of that pull request any more",
            )
        })
}

fn merge_choice(method: MergeMethod) -> MergeChoice {
    match method {
        MergeMethod::Merge => MergeChoice::Merge,
        MergeMethod::Squash => MergeChoice::Squash,
        MergeMethod::Rebase => MergeChoice::Rebase,
    }
}

fn merge_method(choice: MergeChoice) -> MergeMethod {
    match choice {
        MergeChoice::Merge => MergeMethod::Merge,
        MergeChoice::Squash => MergeMethod::Squash,
        MergeChoice::Rebase => MergeMethod::Rebase,
    }
}

/// How the pull request can be merged now, or why not.
fn merging(details: &PullRequestDetails) -> (Vec<MergeMethod>, Option<&'static str>) {
    let problem = match merge_availability(details) {
        MergeAvailability::Available(options) => return (options.methods, None),
        MergeAvailability::Checking => "checking",
        MergeAvailability::MergeQueue | MergeAvailability::Queued => "queue",
        MergeAvailability::WhenChecksPass { .. } | MergeAvailability::Unavailable(_) => {
            if details.pull_request.state != PullRequestState::Open {
                "closed"
            } else if details.pull_request.is_draft {
                "draft"
            } else if details.mergeable == github::Mergeable::Conflicting {
                "conflicts"
            } else {
                "blocked"
            }
        }
    };
    (Vec::new(), Some(problem))
}

fn summary(repository: &RepositoryId, details: PullRequestDetails) -> PullRequestSummary {
    let (methods, problem) = merging(&details);
    let pull_request = details.pull_request;
    let state = match pull_request.state {
        PullRequestState::Open if pull_request.is_draft => "draft",
        PullRequestState::Open => "open",
        PullRequestState::Merged => "merged",
        PullRequestState::Closed => "closed",
    };
    let review = pull_request.review_decision.map(|decision| match decision {
        ReviewDecision::Approved => "approved",
        ReviewDecision::ChangesRequested => "changes_requested",
        ReviewDecision::ReviewRequired => "review_required",
    });
    PullRequestSummary {
        repository: repository.full_name(),
        number: pull_request.number,
        title: pull_request.title,
        state: state.to_string(),
        author: pull_request.author,
        base: pull_request.base_ref_name,
        head: pull_request.head_ref_oid,
        description: clip(&details.body, MAX_DESCRIPTION_CHARS),
        review: review.map(str::to_string),
        checks: details
            .checks
            .into_iter()
            .map(|check| PullRequestCheck {
                name: check.name,
                state: match check.state {
                    CheckState::Passed => "passed",
                    CheckState::Failed => "failed",
                    CheckState::Running => "running",
                    CheckState::Skipped => "skipped",
                }
                .to_string(),
            })
            .collect(),
        checks_total: details.checks_total,
        files: details
            .files
            .into_iter()
            .map(|file| PullRequestFile {
                path: file.path,
                state: match file.change {
                    FileChange::Added | FileChange::Copied => FileState::Added,
                    FileChange::Deleted => FileState::Deleted,
                    FileChange::Renamed => FileState::Renamed,
                    FileChange::Changed | FileChange::Modified => FileState::Modified,
                },
                added: file.additions,
                deleted: file.deletions,
            })
            .collect(),
        files_total: details.files_total,
        merge_methods: methods.into_iter().map(merge_choice).collect(),
        merge_problem: problem.map(str::to_string),
    }
}

/// The pull request of the branch checked out, or `None` if it has none.
pub(crate) async fn read(
    repository: &Entity<Repository>,
    cx: &mut AsyncApp,
) -> Result<Option<PullRequestSummary>, BrowseError> {
    let Some(found) = find(repository, cx).await? else {
        return Ok(None);
    };
    let details = found
        .backend
        .pull_request_details(&found.base, found.number)
        .await
        .map_err(github_error)?;
    Ok(Some(summary(&found.base, details)))
}

/// The hunks GitHub gives for one file of the pull request.
pub(crate) async fn file_diff(
    repository: &Entity<Repository>,
    number: u64,
    path: &str,
    cx: &mut AsyncApp,
) -> Result<String, BrowseError> {
    let found = find_shown(repository, number, cx).await?;
    let mut cursor = None;
    for _ in 0..MAX_FILE_PAGES {
        let page = found
            .backend
            .pull_request_files(&found.base, number, cursor)
            .await
            .map_err(github_error)?;
        if let Some(file) = page.items.into_iter().find(|file| file.path == path) {
            // Spelled as git spells the start of a file's diff, so a device
            // reads it like any other.
            let before = file.previous_path.as_deref().unwrap_or(path);
            let heading = format!("diff --git a/{before} b/{path}\n--- a/{before}\n+++ b/{path}\n");
            return file
                .patch
                .map(|patch| format!("{heading}{patch}\n"))
                .ok_or_else(|| {
                    BrowseError::new(error_code::BINARY, "GitHub gives no diff for this file")
                });
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    Err(BrowseError::not_found())
}

fn check_text(body: &str, may_be_empty: bool) -> Result<(), BrowseError> {
    if body.len() > MAX_COMMENT_BYTES || (!may_be_empty && body.trim().is_empty()) {
        return Err(BrowseError::new(
            error_code::MALFORMED,
            "write something, and not too much of it",
        ));
    }
    Ok(())
}

pub(crate) async fn comment(
    repository: &Entity<Repository>,
    number: u64,
    body: String,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    check_text(&body, false)?;
    let found = find_shown(repository, number, cx).await?;
    found
        .backend
        .add_comment(&found.base, number, body)
        .await
        .map(drop)
        .map_err(github_error)
}

/// The pull request's details, if its last commit still is the one the device
/// looked at.
async fn details_at(found: &Found, head: &str) -> Result<PullRequestDetails, BrowseError> {
    let details = found
        .backend
        .pull_request_details(&found.base, found.number)
        .await
        .map_err(github_error)?;
    if head.is_empty() || details.pull_request.head_ref_oid != head {
        return Err(BrowseError::new(
            workspace_error::CHANGED,
            "new commits were pushed to the pull request",
        ));
    }
    Ok(details)
}

pub(crate) async fn review(
    repository: &Entity<Repository>,
    number: u64,
    head: String,
    verdict: ReviewVerdict,
    body: String,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    // GitHub wants to be told what to change, and takes a bare approval.
    check_text(&body, verdict == ReviewVerdict::Approve)?;
    let found = find_shown(repository, number, cx).await?;
    details_at(&found, &head).await?;
    let review = NewReview {
        commit_id: head,
        event: match verdict {
            ReviewVerdict::Approve => ReviewEvent::Approve,
            ReviewVerdict::RequestChanges => ReviewEvent::RequestChanges,
        },
        body,
        comments: Vec::new(),
    };
    found
        .backend
        .submit_review(&found.base, number, review)
        .await
        .map_err(github_error)
}

pub(crate) async fn merge(
    repository: &Entity<Repository>,
    number: u64,
    head: String,
    choice: MergeChoice,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    let found = find_shown(repository, number, cx).await?;
    let details = details_at(&found, &head).await?;
    let method = merge_method(choice);
    if !merging(&details).0.contains(&method) {
        return Err(BrowseError::new(
            workspace_error::REFUSED,
            "The pull request cannot be merged that way now.",
        ));
    }
    found
        .backend
        .merge_pull_request(details.pull_request.id, method, head)
        .await
        .map_err(github_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_gets_the_english_words_of_a_github_error() {
        let _language = i18n::set_language_for_test("vi");
        let sent = github_error(GithubError::NotFound);
        assert_eq!(
            sent.message,
            "GitHub could not find this, or the token cannot see it."
        );
    }
}
