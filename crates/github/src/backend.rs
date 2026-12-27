use std::collections::HashMap;

use futures::future::BoxFuture;

use crate::error::GithubResult;
use crate::model::{
    Comment, GithubUser, Issue, IssueFilter, IssueType, IssueUpdate, Label, Milestone, NewIssue,
    Page, ParentIssue, ProjectV2, ProjectV2Item, PullRequest, PullRequestStateFilter, RateLimits,
    RepositoryId, RepositoryPermission, RepositoryVisibility, SharedProjects, SubIssuePosition,
    Viewer,
};
use crate::projects::{ProjectDetails, ProjectFieldInput, ProjectOwners};
use crate::pull_requests::{
    BranchPullRequest, MergeMethod, NewPullRequest, PullRequestDetails, PullRequestFile,
    PullRequestLink, PullRequestStack,
};
use crate::reviews::{NewReview, ReactionContent, Reactions, ReviewThread, ReviewThreadComment};

/// A future that owns everything it needs, so it can run on any executor.
pub type GithubFuture<T> = BoxFuture<'static, GithubResult<T>>;

/// Everything the GitHub tab reads from or writes to GitHub, for one token.
///
/// Lists take an opaque cursor from the previous page (`None` for the first).
/// Writes are spaced out by the token's [`crate::WriteQueue`], so a caller can
/// fire them without counting. A write's place in the queue is taken when it
/// is asked for and kept until its future finishes or is dropped: poll it, or
/// drop it, because one kept alive but never polled holds back every later
/// write of the token.
pub trait GithubBackend: Send + Sync {
    /// The account behind the token, and its scopes when GitHub tells them.
    fn viewer(&self) -> GithubFuture<Viewer>;

    /// What GitHub reported on the latest answers, without asking it again.
    fn rate_limits(&self) -> RateLimits;

    fn repository_visibility(
        &self,
        repository: &RepositoryId,
    ) -> GithubFuture<RepositoryVisibility>;

    /// The signed-in account's role in the repository; `None` when GitHub's
    /// answer did not say.
    fn repository_permission(
        &self,
        repository: &RepositoryId,
    ) -> GithubFuture<Option<RepositoryPermission>>;

    /// The branch a new pull request merges into unless told otherwise.
    fn default_branch(&self, repository: &RepositoryId) -> GithubFuture<String>;

    /// Issues only: GitHub's issue list also holds pull requests, which are
    /// left out here.
    fn list_issues(
        &self,
        repository: &RepositoryId,
        filter: &IssueFilter,
        cursor: Option<String>,
    ) -> GithubFuture<Page<Issue>>;

    /// GitHub's Search API, which has its own and much smaller rate limit
    /// (30 a minute), so it is only for an explicit search. Kept to
    /// `repository`: whatever in `text` would widen it to other repositories
    /// is dropped. Pull requests are left out.
    fn search_issues(
        &self,
        repository: &RepositoryId,
        filter: &IssueFilter,
        text: &str,
        cursor: Option<String>,
    ) -> GithubFuture<Page<Issue>>;

    fn issue(&self, repository: &RepositoryId, number: u64) -> GithubFuture<Issue>;

    fn create_issue(&self, repository: &RepositoryId, issue: NewIssue) -> GithubFuture<Issue>;

    fn update_issue(
        &self,
        repository: &RepositoryId,
        number: u64,
        update: IssueUpdate,
    ) -> GithubFuture<Issue>;

    fn list_comments(
        &self,
        repository: &RepositoryId,
        number: u64,
        cursor: Option<String>,
    ) -> GithubFuture<Page<Comment>>;

    fn add_comment(
        &self,
        repository: &RepositoryId,
        number: u64,
        body: String,
    ) -> GithubFuture<Comment>;

    fn list_labels(
        &self,
        repository: &RepositoryId,
        cursor: Option<String>,
    ) -> GithubFuture<Page<Label>>;

    /// Adds to the issue's labels, keeping the ones already there. Returns the
    /// issue's labels afterwards.
    fn add_labels(
        &self,
        repository: &RepositoryId,
        number: u64,
        labels: Vec<String>,
    ) -> GithubFuture<Vec<Label>>;

    fn remove_label(
        &self,
        repository: &RepositoryId,
        number: u64,
        label: String,
    ) -> GithubFuture<()>;

    fn add_assignees(
        &self,
        repository: &RepositoryId,
        number: u64,
        logins: Vec<String>,
    ) -> GithubFuture<Issue>;

    fn remove_assignees(
        &self,
        repository: &RepositoryId,
        number: u64,
        logins: Vec<String>,
    ) -> GithubFuture<Issue>;

    /// Up to 20 accounts the issues of `repository` can be assigned to whose
    /// login or name matches `query`; an empty `query` gives the first 20.
    fn assignable_users(
        &self,
        repository: &RepositoryId,
        query: &str,
    ) -> GithubFuture<Vec<GithubUser>>;

    fn list_milestones(
        &self,
        repository: &RepositoryId,
        cursor: Option<String>,
    ) -> GithubFuture<Page<Milestone>>;

    /// `None` clears the milestone.
    fn set_milestone(
        &self,
        repository: &RepositoryId,
        number: u64,
        milestone: Option<u64>,
    ) -> GithubFuture<Issue>;

    fn list_sub_issues(
        &self,
        repository: &RepositoryId,
        number: u64,
        cursor: Option<String>,
    ) -> GithubFuture<Page<Issue>>;

    /// `sub_issue_id` is the numeric [`Issue::id`], not its number.
    fn add_sub_issue(
        &self,
        repository: &RepositoryId,
        parent_number: u64,
        sub_issue_id: u64,
    ) -> GithubFuture<()>;

    fn remove_sub_issue(
        &self,
        repository: &RepositoryId,
        parent_number: u64,
        sub_issue_id: u64,
    ) -> GithubFuture<()>;

    /// Empty when the owner has no issue types.
    fn list_issue_types(&self, repository: &RepositoryId) -> GithubFuture<Vec<IssueType>>;

    /// Both ids are GraphQL node ids; `None` clears the type.
    fn set_issue_type(
        &self,
        issue_node_id: String,
        issue_type_id: Option<String>,
    ) -> GithubFuture<()>;

    /// `None` when the issue has no parent, or none the token can see.
    fn issue_parent(
        &self,
        repository: &RepositoryId,
        number: u64,
    ) -> GithubFuture<Option<ParentIssue>>;

    /// Makes the issue a sub-issue of `parent_number`, taking it from the
    /// parent it has, if any. `sub_issue_id` is the numeric [`Issue::id`].
    fn replace_parent(
        &self,
        repository: &RepositoryId,
        parent_number: u64,
        sub_issue_id: u64,
    ) -> GithubFuture<()>;

    /// Moves a sub-issue among its siblings. All ids are GraphQL node ids.
    fn reprioritize_sub_issue(
        &self,
        parent_node_id: String,
        sub_issue_node_id: String,
        position: SubIssuePosition,
    ) -> GithubFuture<()>;

    /// Projects (v2) linked to the repository.
    fn list_projects(
        &self,
        repository: &RepositoryId,
        cursor: Option<String>,
    ) -> GithubFuture<Page<ProjectV2>>;

    /// Projects (v2) the signed-in account owns, linked to any repository
    /// or none.
    fn list_viewer_projects(&self, cursor: Option<String>) -> GithubFuture<Page<ProjectV2>>;

    /// Projects of others the account may change -- its organizations', and
    /// ones it worked in lately. Read apart from the account's own, so a
    /// failure here leaves those listed.
    fn list_shared_projects(&self) -> GithubFuture<SharedProjects>;

    fn list_project_items(
        &self,
        project_id: String,
        cursor: Option<String>,
    ) -> GithubFuture<Page<ProjectV2Item>>;

    /// The project's fields and saved views. `project_id` is the node id.
    fn project_details(&self, project_id: String) -> GithubFuture<ProjectDetails>;

    /// Sets the item's value in a text, number, date, single-select or
    /// iteration field; `None` clears it. All ids are node ids.
    fn set_project_item_field(
        &self,
        project_id: String,
        item_id: String,
        field_id: String,
        value: Option<ProjectFieldInput>,
    ) -> GithubFuture<()>;

    /// Puts the item right after `after_id` in the project's own order, or
    /// first when `None`. The order is the project's, not a column's.
    fn move_project_item(
        &self,
        project_id: String,
        item_id: String,
        after_id: Option<String>,
    ) -> GithubFuture<()>;

    /// Adds an issue or pull request (`content_id`, a node id) to the project
    /// and returns the item's id; content already there answers with its
    /// item. GitHub cannot set a field in the same call.
    fn add_project_item(&self, project_id: String, content_id: String) -> GithubFuture<String>;

    /// Takes the item out of the project; the issue or pull request stays.
    fn delete_project_item(&self, project_id: String, item_id: String) -> GithubFuture<()>;

    /// Node ids a new project linked to the repository needs: the
    /// repository's, the signed-in account's, and the owning organization's
    /// when an organization owns the repository.
    fn project_owners(&self, repository: &RepositoryId) -> GithubFuture<ProjectOwners>;

    /// Creates a project under `owner_id` (a user or organization node id)
    /// linked to the repository `repository_id`. GitHub adds the default
    /// Status field itself.
    fn create_project(
        &self,
        owner_id: String,
        title: String,
        repository_id: String,
    ) -> GithubFuture<ProjectV2>;

    fn list_pull_requests(
        &self,
        repository: &RepositoryId,
        state: PullRequestStateFilter,
        cursor: Option<String>,
    ) -> GithubFuture<Page<PullRequest>>;

    fn pull_request(&self, repository: &RepositoryId, number: u64) -> GithubFuture<PullRequest>;

    /// Opens a pull request in `repository`. GitHub refuses it when the head
    /// has nothing the base lacks, and when an open one already goes from
    /// that head to that base.
    fn create_pull_request(
        &self,
        repository: &RepositoryId,
        pull_request: NewPullRequest,
    ) -> GithubFuture<PullRequestLink>;

    /// The open pull requests in `repository` that come from `branch` of
    /// `head`, which is the repository itself or a fork of it, each into
    /// another base.
    fn open_pull_requests_for(
        &self,
        repository: &RepositoryId,
        head: &RepositoryId,
        branch: &str,
    ) -> GithubFuture<Vec<PullRequestLink>>;

    /// The pull request with its checks, reviews, first page of changed
    /// files, and what its repository lets a merge do.
    fn pull_request_details(
        &self,
        repository: &RepositoryId,
        number: u64,
    ) -> GithubFuture<PullRequestDetails>;

    /// The changed files with their diffs, as they are at the pull
    /// request's head when asked. GitHub does not say which commit that is,
    /// so a caller that cares reads the head again afterwards.
    fn pull_request_files(
        &self,
        repository: &RepositoryId,
        number: u64,
        cursor: Option<String>,
    ) -> GithubFuture<Page<PullRequestFile>>;

    /// Submits one review with its line comments, for
    /// [`NewReview::commit_id`]. It is sent once: after an error for which
    /// [`crate::GithubError::may_have_been_applied`], sending it again can
    /// leave two reviews.
    fn submit_review(
        &self,
        repository: &RepositoryId,
        number: u64,
        review: NewReview,
    ) -> GithubFuture<()>;

    /// Marks a file as viewed by the signed-in account, or takes that back.
    fn set_file_viewed(
        &self,
        pull_request_id: String,
        path: String,
        viewed: bool,
    ) -> GithubFuture<()>;

    /// Merges only while the head is still `expected_head_oid`: GitHub
    /// refuses the merge when someone pushed since it was read.
    fn merge_pull_request(
        &self,
        pull_request_id: String,
        method: MergeMethod,
        expected_head_oid: String,
    ) -> GithubFuture<()>;

    /// Closes an open pull request without merging it. A merged one cannot
    /// be closed: GitHub refuses.
    fn close_pull_request(&self, pull_request_id: String) -> GithubFuture<()>;

    /// Opens a closed pull request again. A merged one cannot be reopened:
    /// GitHub refuses.
    fn reopen_pull_request(&self, pull_request_id: String) -> GithubFuture<()>;

    /// Marks a draft ready for review (`draft: false`), or turns an open
    /// pull request back into a draft.
    fn set_pull_request_draft(&self, pull_request_id: String, draft: bool) -> GithubFuture<()>;

    /// Asks GitHub to merge the pull request once its requirements are met.
    /// Refused when the head is no longer `expected_head_oid`. On a base
    /// with a merge queue, GitHub adds it to the queue instead.
    fn enable_auto_merge(
        &self,
        pull_request_id: String,
        method: MergeMethod,
        expected_head_oid: String,
    ) -> GithubFuture<()>;

    fn disable_auto_merge(&self, pull_request_id: String) -> GithubFuture<()>;

    /// Adds the pull request to its base branch's merge queue, only while
    /// the head is still `expected_head_oid`.
    fn enqueue_pull_request(
        &self,
        pull_request_id: String,
        expected_head_oid: String,
    ) -> GithubFuture<()>;

    fn dequeue_pull_request(&self, pull_request_id: String) -> GithubFuture<()>;

    /// The open pull requests of `repository`, from branches of its own,
    /// whose head is `base_branch` and whose base is `head_branch`. One
    /// query; [`PullRequestStack`] says when it left some out.
    fn pull_request_stack(
        &self,
        repository: &RepositoryId,
        head_branch: String,
        base_branch: String,
    ) -> GithubFuture<PullRequestStack>;

    /// The pull request of each of up to
    /// [`crate::MAX_BRANCHES_PER_LOOKUP`] branches of `head` (the repository
    /// itself or a fork of it) in `repository`, by branch name, in one
    /// request. A branch without an open or merged one is left out. The
    /// newest few of each name are looked at, so one that many forks share
    /// can be missed.
    fn branch_pull_requests(
        &self,
        repository: &RepositoryId,
        head: &RepositoryId,
        branches: Vec<String>,
    ) -> GithubFuture<HashMap<String, BranchPullRequest>>;

    /// The review threads of a pull request, in the order they were started.
    /// Each holds its oldest comments only; [`ReviewThread::comments_total`]
    /// tells when some are left out.
    fn list_review_threads(
        &self,
        repository: &RepositoryId,
        number: u64,
        cursor: Option<String>,
    ) -> GithubFuture<Page<ReviewThread>>;

    /// Adds a comment to the end of a review thread and returns it.
    fn reply_to_review_thread(
        &self,
        thread_id: String,
        body: String,
    ) -> GithubFuture<ReviewThreadComment>;

    fn set_review_thread_resolved(&self, thread_id: String, resolved: bool) -> GithubFuture<()>;

    /// The reactions on each of `subject_ids`, by that id: node ids of
    /// comments, issues or pull requests, at most 100. One that is gone, or
    /// that the token cannot see, is left out.
    fn reactions(&self, subject_ids: Vec<String>) -> GithubFuture<HashMap<String, Reactions>>;

    /// Leaves the signed-in account's reaction on a comment, an issue or a
    /// pull request. `subject_id` is its node id.
    fn add_reaction(&self, subject_id: String, content: ReactionContent) -> GithubFuture<()>;

    /// Takes back the signed-in account's own reaction.
    fn remove_reaction(&self, subject_id: String, content: ReactionContent) -> GithubFuture<()>;

    /// The end of an Actions job's log, trimmed for reading
    /// ([`crate::check_log_tail::failure_tail`]).
    fn job_log_tail(&self, repository: &RepositoryId, job_id: u64) -> GithubFuture<String>;

    /// Deletes `refs/heads/{branch}` only while it still points at
    /// `expected_oid`. `repository_node_id` is the GraphQL node id.
    fn delete_branch_at(
        &self,
        repository_node_id: String,
        branch: String,
        expected_oid: String,
    ) -> GithubFuture<()>;
}
