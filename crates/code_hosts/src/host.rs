//! The one interface the tab drives every code host through.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::error::{HostError, HostResult};
use crate::model::{
    Account, ChangedFile, Check, Comment, LineComment, MergeMethod, MergeOutcome, NewReview, Page,
    ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery, ReviewSummary,
};
use crate::remote::ProjectPath;

pub type HostFuture<T> = BoxFuture<'static, HostResult<T>>;

/// One connection to a code host. Writes run one at a time in the order asked
/// for, and none is ever sent again by itself. `head` is the commit the user
/// was shown: a write about the change is refused when the review has moved
/// past it.
pub trait CodeHost: Send + Sync {
    /// The account the secret belongs to.
    fn viewer(self: Arc<Self>) -> HostFuture<Account>;
    fn project(self: Arc<Self>, project: ProjectPath) -> HostFuture<ProjectInfo>;
    fn reviews(
        self: Arc<Self>,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostFuture<Page<ReviewSummary>>;
    fn review(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<ReviewDetail>;
    fn comments(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostFuture<Page<Comment>>;
    fn checks(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<Vec<Check>>;
    fn files(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostFuture<Page<ChangedFile>>;
    /// The patch of a file listed as [`crate::FileDiff::Blobs`].
    fn file_patch(
        self: Arc<Self>,
        _project: ProjectPath,
        _old: Option<String>,
        _new: Option<String>,
    ) -> HostFuture<String> {
        unsupported("This host sends its diffs with the list of files.")
    }
    /// The open review of `source_branch` into `target_branch`.
    fn open_review(
        self: Arc<Self>,
        project: ProjectPath,
        source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostFuture<Option<ReviewLink>>;
    fn create_review(
        self: Arc<Self>,
        project: ProjectPath,
        review: NewReview,
    ) -> HostFuture<ReviewLink>;
    fn add_comment(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostFuture<Comment>;
    fn add_line_comment(
        self: Arc<Self>,
        _project: ProjectPath,
        _number: u64,
        _head: String,
        _comment: LineComment,
    ) -> HostFuture<()> {
        unsupported("Comment on a line in the browser: Zode cannot do that on this host.")
    }
    fn approve(self: Arc<Self>, project: ProjectPath, number: u64, head: String) -> HostFuture<()>;
    fn unapprove(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()>;
    fn merge(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostFuture<MergeOutcome>;
    fn close(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()>;
}

fn unsupported<T: Send + 'static>(message: &str) -> HostFuture<T> {
    let error = HostError::InvalidInput {
        message: message.to_string(),
    };
    async move { Err(error) }.boxed()
}

/// Opens a review, or gives the one that is already open for the same two
/// branches. When the answer to the request is lost, the host is asked whether
/// it was made; it is never asked to make it twice.
pub async fn find_or_create_review(
    host: Arc<dyn CodeHost>,
    project: ProjectPath,
    review: NewReview,
) -> HostResult<ReviewLink> {
    let existing = |host: Arc<dyn CodeHost>| {
        host.open_review(
            project.clone(),
            review.source_project.clone(),
            review.source_branch.clone(),
            review.target_branch.clone(),
        )
    };
    if let Some(found) = existing(host.clone()).await? {
        return Ok(found);
    }
    match host
        .clone()
        .create_review(project.clone(), review.clone())
        .await
    {
        Err(error @ HostError::OutcomeUnknown { .. }) => match existing(host).await {
            Ok(Some(found)) => Ok(ReviewLink {
                already_open: false,
                ..found
            }),
            Ok(None) | Err(_) => Err(error),
        },
        result => result,
    }
}
