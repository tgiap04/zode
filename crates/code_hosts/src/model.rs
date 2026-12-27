//! What a code host answers with, in one shape for all of them. Every string
//! here was written by someone else.

use crate::remote::ProjectPath;
use i18n::t;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Account {
    /// How the host names this account in its filters.
    pub id: String,
    pub username: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInfo {
    pub default_branch: Option<String>,
    pub web_url: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewState {
    #[default]
    Open,
    Merged,
    Closed,
}

impl ReviewState {
    pub const ALL: [Self; 3] = [Self::Open, Self::Merged, Self::Closed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => t("Open"),
            Self::Merged => t("Merged"),
            Self::Closed => t("Closed"),
        }
    }
}

/// Whose reviews are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewScope {
    #[default]
    All,
    Mine,
    ToReview,
}

impl ReviewScope {
    pub const ALL: [Self; 3] = [Self::All, Self::Mine, Self::ToReview];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => t("Everyone's"),
            Self::Mine => t("By Me"),
            Self::ToReview => t("Waiting for My Review"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReviewQuery {
    pub state: ReviewState,
    pub scope: ReviewScope,
}

/// A merge request or a pull request, as a list shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewSummary {
    pub number: u64,
    pub title: String,
    pub state: ReviewState,
    pub draft: bool,
    pub author: String,
    /// RFC 3339; the day it was made or closed where the host keeps no other.
    pub updated_at: String,
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    Waiting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reviewer {
    pub name: String,
    pub verdict: Verdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMethod {
    /// Whatever the project is set to do.
    Project,
    MergeCommit,
    Squash,
    Rebase,
    /// Rebase, then a merge commit.
    RebaseMerge,
    FastForward,
}

impl MergeMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Project => t("Merge"),
            Self::MergeCommit => t("Merge Commit"),
            Self::Squash => t("Squash and Merge"),
            Self::Rebase => t("Rebase and Merge"),
            Self::RebaseMerge => t("Rebase with Merge Commit"),
            Self::FastForward => t("Fast-Forward"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    /// The host took the request and is still working on it.
    Started,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewDetail {
    pub summary: ReviewSummary,
    pub description: String,
    /// The head commit, empty when the host names none. A verdict or a merge
    /// is made for this commit only.
    pub head: String,
    pub web_url: String,
    pub reviewers: Vec<Reviewer>,
    pub approved_by_me: bool,
    /// The host's own count of approvals, when it keeps one.
    pub approvals: Option<String>,
    /// Why the host would not merge it now.
    pub blocker: Option<String>,
    /// Empty when it cannot be merged by this account.
    pub merge_methods: Vec<MergeMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    /// The file and line it is about.
    pub place: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Passed,
    Failed,
    Running,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    pub url: Option<String>,
}

impl Check {
    /// Stands for the checks that are not listed. Not passed: one of them may
    /// have failed.
    pub(crate) fn more_on_the_host() -> Self {
        Self {
            name: "There are more checks than are listed here".to_string(),
            state: CheckState::Running,
            url: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Removed,
    Modified,
    Renamed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileDiff {
    /// Hunks only, as `github::parse_patch` reads them.
    Patch(String),
    TooLarge,
    Binary,
    /// Renamed or given another mode, with no line changed.
    NoText,
    /// The host sends no diffs; [`crate::CodeHost::file_patch`] makes one from
    /// these two versions.
    Blobs {
        old: Option<String>,
        new: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub change: FileChange,
    pub diff: FileDiff,
}

/// A comment on one line of a diff. `old_line` and `new_line` are both given
/// for a line the change left as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineComment {
    pub path: String,
    pub previous_path: Option<String>,
    pub old_line: Option<u64>,
    pub new_line: Option<u64>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewReview {
    pub title: String,
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
    /// The fork the branch is in, when it is not the project the review goes
    /// to.
    pub source_project: Option<ProjectPath>,
    pub draft: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLink {
    pub number: u64,
    pub url: String,
    /// It was there before.
    pub already_open: bool,
}
