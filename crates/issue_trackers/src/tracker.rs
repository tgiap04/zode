use futures::future::BoxFuture;

use crate::error::TrackerResult;
use crate::model::{
    Account, Comment, Container, CreatedIssue, IssueDetail, IssueQuery, IssueSummary, IssueType,
    NewIssue, Page, Person, Transition,
};

pub type TrackerFuture<T> = BoxFuture<'static, TrackerResult<T>>;

/// One connection to an issue tracker. Writes run one at a time in the order
/// asked for, and none is ever sent again by itself.
pub trait IssueTracker: Send + Sync {
    /// The account the secret belongs to.
    fn viewer(&self) -> TrackerFuture<Account>;
    fn issues(
        &self,
        query: IssueQuery,
        cursor: Option<String>,
    ) -> TrackerFuture<Page<IssueSummary>>;
    /// Every project or team.
    fn containers(&self) -> TrackerFuture<Vec<Container>>;
    fn issue(&self, id: String) -> TrackerFuture<IssueDetail>;
    fn comments(&self, id: String, cursor: Option<String>) -> TrackerFuture<Page<Comment>>;
    fn add_comment(&self, id: String, body: String) -> TrackerFuture<Comment>;
    /// The status changes the tracker offers this issue now.
    fn transitions(&self, id: String) -> TrackerFuture<Vec<Transition>>;
    fn transition(&self, id: String, transition: String) -> TrackerFuture<()>;
    /// People who can be assigned, matching `query`.
    fn find_people(&self, id: String, query: String) -> TrackerFuture<Vec<Person>>;
    fn assign(&self, id: String, person: Option<String>) -> TrackerFuture<()>;
    fn set_title(&self, id: String, title: String) -> TrackerFuture<()>;
    fn set_description(&self, id: String, description: String) -> TrackerFuture<()>;
    /// Empty where issues have no types.
    fn issue_types(&self, container: String) -> TrackerFuture<Vec<IssueType>>;
    fn create_issue(&self, issue: NewIssue) -> TrackerFuture<CreatedIssue>;
}
