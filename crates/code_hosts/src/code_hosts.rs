//! Merge requests and pull requests on GitLab, Bitbucket Cloud, Azure DevOps
//! and Gitea (and Forgejo): one [`CodeHost`] per saved connection, matching a
//! repository's remotes to a connection, and where a connection's secret is
//! kept.
//!
//! No UI lives here. Nothing is sent until a method of a host is awaited.

mod api;
mod azure_devops;
mod bitbucket;
mod connection;
mod error;
#[cfg(any(test, feature = "test-support"))]
mod fake_host;
mod gitea;
mod gitlab;
mod host;
mod model;
mod remote;
mod unified_diff;

use std::sync::Arc;

use gpui::BackgroundExecutor;
use http_client::HttpClient;

pub use connection::{
    BITBUCKET_API, Connection, HostKind, delete_secret, keychain_url, parse_site, read_secret,
    write_secret,
};
pub use error::{HostError, HostResult};
#[cfg(any(test, feature = "test-support"))]
pub use fake_host::FakeHost;
pub use host::{CodeHost, HostFuture, find_or_create_review};
pub use issue_trackers::{Secret, Service, origin_of};
pub use model::{
    Account, ChangedFile, Check, CheckState, Comment, FileChange, FileDiff, LineComment,
    MergeMethod, MergeOutcome, NewReview, Page, ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery,
    ReviewScope, ReviewState, ReviewSummary, Reviewer, Verdict,
};
pub use remote::{
    ProjectPath, guess_host, is_public_host, match_remote, remote_host, typed_project,
};

/// The host that reaches `connection` over `http_client`.
pub fn http_host(
    connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> HostResult<Arc<dyn CodeHost>> {
    match connection.kind {
        HostKind::GitLab => gitlab::host(connection, secret, http_client, executor),
        HostKind::Bitbucket => bitbucket::host(connection, secret, http_client, executor),
        HostKind::AzureDevOps => azure_devops::host(connection, secret, http_client, executor),
        HostKind::Gitea => gitea::host(connection, secret, http_client, executor),
    }
}

#[cfg(test)]
mod azure_devops_tests;
#[cfg(test)]
mod bitbucket_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod gitea_tests;
#[cfg(test)]
mod gitlab_tests;
#[cfg(test)]
mod remote_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod unified_diff_tests;
