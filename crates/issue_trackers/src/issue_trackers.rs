//! Jira and Linear issues: one [`IssueTracker`] per saved connection, its
//! errors, and where a connection's secret is kept. The transport, the secret
//! and the error are shared with the code hosts.
//!
//! No UI lives here. Nothing is sent until a method of a tracker is awaited.

mod adf;
mod connection;
mod credentials;
mod error;
#[cfg(any(test, feature = "test-support"))]
mod fake_tracker;
mod jira;
mod linear;
mod markdown_to_adf;
mod model;
mod tracker;
mod transport;

use std::sync::Arc;

use gpui::BackgroundExecutor;
use http_client::HttpClient;

pub use connection::{
    Connection, LINEAR_API, Secret, TrackerKind, origin_of, parse_address, parse_site,
};
pub use credentials::{
    delete_secret, delete_secret_at, keychain_url, read_secret, read_secret_at, write_secret,
    write_secret_at,
};
pub use error::{Service, TrackerError, TrackerResult};
#[cfg(any(test, feature = "test-support"))]
pub use fake_tracker::FakeTracker;
pub use model::{
    Account, Comment, Container, CreatedIssue, IssueDetail, IssueLink, IssueList, IssueQuery,
    IssueSummary, IssueType, NewIssue, Page, Person, Status, StatusCategory, Transition,
};
pub use tracker::{IssueTracker, TrackerFuture};
pub use transport::{Access, Answer, Transport, header, retry_after};

/// The tracker that reaches `connection` over `http_client`.
pub fn http_tracker(
    connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> TrackerResult<Arc<dyn IssueTracker>> {
    match connection.kind {
        TrackerKind::JiraCloud | TrackerKind::JiraServer => {
            jira::tracker(connection, secret, http_client, executor)
        }
        TrackerKind::Linear => linear::tracker(connection, secret, http_client, executor),
    }
}

#[cfg(test)]
mod adf_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod jira_tests;
#[cfg(test)]
mod linear_tests;
/// The scripted server and in-memory keychain of the tests, here and in the
/// crates that share the transport.
#[cfg(any(test, feature = "test-support"))]
pub mod test_http;
