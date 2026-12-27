//! What both trackers are read into.

use crate::error::TrackerError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusCategory {
    #[default]
    Todo,
    InProgress,
    Done,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub name: String,
    pub category: StatusCategory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueSummary {
    /// What the other calls take: the key in Jira, the UUID in Linear.
    pub id: String,
    /// What people call it: `ABC-12`.
    pub key: String,
    pub title: String,
    pub status: Status,
    pub priority: Option<String>,
    pub assignee: Option<Person>,
    /// RFC 3339, or as sent when it did not parse.
    pub updated_at: String,
}

/// A parent or child of an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueLink {
    pub id: String,
    pub key: String,
    pub title: String,
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueDetail {
    pub summary: IssueSummary,
    /// Markdown to draw.
    pub description: String,
    /// The text an editor may start from and send back. `None` when saving it
    /// would lose formatting the tracker's document holds.
    pub editable_description: Option<String>,
    pub labels: Vec<String>,
    pub parent: Option<IssueLink>,
    pub children: Result<Vec<IssueLink>, TrackerError>,
    pub has_more_children: bool,
    /// The issue's page in a browser.
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    /// Markdown to draw.
    pub body: String,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// What to pass to read the next page. `None` on the last one.
    pub next: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub id: String,
    pub name: String,
    pub status: Status,
    /// Fields the tracker wants filled in with this change; Zode cannot ask
    /// for them, so such a transition is left to the browser.
    pub required_fields: Vec<String>,
}

/// A Jira project or a Linear team.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    /// What filtering and creating take.
    pub id: String,
    pub key: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueType {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewIssue {
    pub container: String,
    /// Required by Jira, unknown to Linear.
    pub issue_type: Option<String>,
    pub title: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedIssue {
    pub id: String,
    pub key: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueList {
    AssignedToMe,
    ReportedByMe,
    RecentlyUpdated,
    /// Plain words.
    Search(String),
    /// JQL sent as typed. Jira only.
    Jql(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueQuery {
    pub list: IssueList,
    /// Keeps to one project or team. Not applied to typed JQL.
    pub container: Option<String>,
}
