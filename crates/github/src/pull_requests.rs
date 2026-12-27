//! What the Pull requests section reads beyond a list row: checks, reviews,
//! changed files, what the repository lets a merge do; and what a new pull
//! request is made of.

use crate::model::{Label, PullRequest, PullRequestState};
use crate::reviews::Reactions;
use i18n::t;

/// The combined state of a pull request's checks and commit statuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksState {
    Passing,
    Failing,
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// GitHub works mergeability out in the background; `Unknown` means it has
/// not yet, and asking again later is the only way to learn it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStateStatus {
    Behind,
    /// Requirements such as reviews or required checks are not met. An admin
    /// could still merge, which Zode never does on their behalf.
    Blocked,
    Clean,
    Dirty,
    Draft,
    HasHooks,
    Unknown,
    /// Only checks that are not required are failing.
    Unstable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub fn graphql_name(self) -> &'static str {
        match self {
            Self::Merge => "MERGE",
            Self::Squash => "SQUASH",
            Self::Rebase => "REBASE",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => t("Create a merge commit"),
            Self::Squash => t("Squash and merge"),
            Self::Rebase => t("Rebase and merge"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Passed,
    Failed,
    Running,
    /// Skipped, neutral, cancelled or stale: neither passed nor failed.
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestCheck {
    pub name: String,
    pub state: CheckState,
    /// Where GitHub (or the CI service) shows the check's details.
    pub url: Option<String>,
    /// When the run started and finished, as GitHub sent them; only check
    /// runs have them, and `completed_at` only once the run is over.
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestReview {
    pub author: Option<String>,
    pub state: ReviewState,
    pub submitted_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Changed,
    Copied,
    Deleted,
    Modified,
    Renamed,
}

/// Whether the signed-in account marked a file of the pull request as viewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed once, and changed since.
    ChangedSinceViewed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
    pub change: FileChange,
    pub viewed: ViewedState,
}

/// One changed file with its diff, as GitHub's file list sends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestFile {
    pub path: String,
    /// The path before a rename or a copy.
    pub previous_path: Option<String>,
    pub change: FileChange,
    /// Added and removed lines together. Zero for a binary file and for one
    /// that was only renamed.
    pub changes: u64,
    /// The hunks of the diff ([`crate::parse_patch`]). GitHub leaves it out
    /// for a binary file, a very large diff and a change without content.
    pub patch: Option<String>,
}

/// The pull request's head branch as it is now on GitHub. `None` on the
/// details when the branch was deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadBranch {
    pub name: String,
    pub oid: Option<String>,
    /// Branch protection, a ruleset forbidding deletion, or a rule GitHub
    /// applies to the viewer.
    pub is_protected: bool,
}

/// Most branches one [`crate::GithubBackend::branch_pull_requests`] takes.
pub const MAX_BRANCHES_PER_LOOKUP: usize = 50;

/// Auto-merge as it is set on a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoMerge {
    /// `None` for a method Zode does not know.
    pub method: Option<MergeMethod>,
    pub enabled_by: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeQueueState {
    Queued,
    AwaitingChecks,
    Mergeable,
    Unmergeable,
    Locked,
}

impl MergeQueueState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => t("queued"),
            Self::AwaitingChecks => t("waiting for checks"),
            Self::Mergeable => t("ready to merge"),
            Self::Unmergeable => t("cannot be merged"),
            Self::Locked => t("locked"),
        }
    }
}

/// A pull request's place in its base branch's merge queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeQueueEntry {
    pub position: u64,
    pub state: MergeQueueState,
}

/// An open pull request next to another one in a stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackedPullRequest {
    pub number: u64,
    pub title: String,
    pub is_draft: bool,
    pub head_ref_name: String,
    pub base_ref_name: String,
}

/// The open pull requests of one repository around a pull request, as far as
/// one query returns them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullRequestStack {
    /// Those whose head is the base branch asked about.
    pub below: Vec<StackedPullRequest>,
    pub more_below: bool,
    /// Those whose base is the head branch asked about.
    pub above: Vec<StackedPullRequest>,
    pub more_above: bool,
}

/// The pull request a branch is in: the newest open one, else the newest
/// merged one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchPullRequest {
    pub number: u64,
    pub title: String,
    pub state: PullRequestState,
    pub is_draft: bool,
    pub review_decision: Option<ReviewDecision>,
    pub checks: Option<ChecksState>,
}

/// What the base repository allows a merge to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeSettings {
    /// GraphQL node id of the base repository.
    pub repository_node_id: String,
    pub merge_commit_allowed: bool,
    pub squash_merge_allowed: bool,
    pub rebase_merge_allowed: bool,
    /// GitHub deletes head branches itself after a merge.
    pub delete_branch_on_merge: bool,
    pub default_branch: Option<String>,
}

impl MergeSettings {
    pub fn allowed_methods(&self) -> Vec<MergeMethod> {
        [
            (self.merge_commit_allowed, MergeMethod::Merge),
            (self.squash_merge_allowed, MergeMethod::Squash),
            (self.rebase_merge_allowed, MergeMethod::Rebase),
        ]
        .into_iter()
        .filter_map(|(allowed, method)| allowed.then_some(method))
        .collect()
    }
}

/// One commit of a pull request, as its Commits tab lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestCommit {
    pub oid: String,
    pub message_headline: String,
    pub authored_date: Option<String>,
    /// The account's login, or the name in the commit when no account
    /// matches its email.
    pub author: Option<String>,
}

/// An issue a pull request closes when it is merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedIssue {
    pub number: u64,
    pub title: String,
    /// `owner/name` of the issue's repository.
    pub repository: String,
}

/// A pull request to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPullRequest {
    pub title: String,
    pub body: String,
    /// The branch with the changes, already on GitHub: `branch` in the
    /// repository itself, `owner:branch` in a fork of it.
    pub head: String,
    /// The name of the fork the head is in when its owner also has the
    /// repository itself: `owner:branch` alone means a branch of the latter.
    pub head_repository: Option<String>,
    /// The branch of the repository to merge into.
    pub base: String,
    pub draft: bool,
}

/// A pull request by what it takes to name it and open it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestLink {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// The branch it merges into.
    pub base: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestDetails {
    pub pull_request: PullRequest,
    pub body: String,
    /// On the pull request's own text.
    pub reactions: Reactions,
    pub mergeable: Mergeable,
    pub merge_state_status: MergeStateStatus,
    pub is_in_merge_queue: bool,
    /// The base branch merges through a merge queue.
    pub is_merge_queue_enabled: bool,
    pub viewer_can_delete_head_ref: bool,
    /// May edit the pull request, which covers marking it ready for review
    /// and turning it back into a draft.
    pub viewer_can_update: bool,
    pub viewer_can_enable_auto_merge: bool,
    pub viewer_can_disable_auto_merge: bool,
    /// `None` when auto-merge is off.
    pub auto_merge: Option<AutoMerge>,
    /// `None` when it is not in a merge queue.
    pub merge_queue_entry: Option<MergeQueueEntry>,
    /// `owner/name`; `None` when the head repository was deleted.
    pub head_repository: Option<String>,
    pub head_branch: Option<HeadBranch>,
    pub checks: Vec<PullRequestCheck>,
    /// All checks, including those past the first page.
    pub checks_total: u64,
    pub reviews: Vec<PullRequestReview>,
    pub files: Vec<ChangedFile>,
    /// All changed files, including those past the first page.
    pub files_total: u64,
    pub settings: MergeSettings,
    pub created_at: Option<String>,
    /// The author's avatar URL as GitHub sent it. The UI decides whether it
    /// is safe to load.
    pub author_avatar_url: Option<String>,
    /// All commits, including those past the first page.
    pub commits_total: u64,
    pub commits: Vec<PullRequestCommit>,
    pub labels: Vec<Label>,
    pub linked_issues: Vec<LinkedIssue>,
}
