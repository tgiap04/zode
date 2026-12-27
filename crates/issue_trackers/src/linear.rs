//! Linear's GraphQL API.

use i18n::t;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use gpui::BackgroundExecutor;
use http_client::http::HeaderMap;
use http_client::{HttpClient, Method};
use serde_json::{Value, json};
use url::Url;

use crate::connection::{Connection, LINEAR_API, Secret};
use crate::error::{Service, TrackerError, TrackerResult};
use crate::model::{
    Account, Comment, Container, CreatedIssue, IssueDetail, IssueLink, IssueList, IssueQuery,
    IssueSummary, IssueType, NewIssue, Page, Person, Status, StatusCategory, Transition,
};
use crate::tracker::{IssueTracker, TrackerFuture};
use crate::transport::{Access, Transport, header, retry_after};

const MAX_PAGES: usize = 40;

macro_rules! issue_fields {
    () => {
        "id identifier title updatedAt priorityLabel state { name type } assignee { id displayName }"
    };
}

macro_rules! page_info {
    () => {
        "pageInfo { hasNextPage endCursor }"
    };
}

macro_rules! comment_fields {
    () => {
        "id body createdAt user { displayName } botActor { name }"
    };
}

const VIEWER: &str = "query Viewer { viewer { id name displayName email } }";
const TEAMS: &str = concat!(
    "query Teams($after: String) { teams(first: 50, after: $after) { nodes { id key name } ",
    page_info!(),
    " } }"
);
const ISSUES: &str = concat!(
    "query Issues($after: String, $filter: IssueFilter) { \
     issues(first: 50, after: $after, filter: $filter, orderBy: updatedAt) { nodes { ",
    issue_fields!(),
    " } ",
    page_info!(),
    " } }"
);
const SEARCH: &str = concat!(
    "query Search($term: String!, $after: String, $filter: IssueFilter) { \
     searchIssues(term: $term, first: 50, after: $after, filter: $filter) { nodes { ",
    issue_fields!(),
    " } ",
    page_info!(),
    " } }"
);
const ISSUE: &str = concat!(
    "query Issue($id: String!) { issue(id: $id) { ",
    issue_fields!(),
    " description url labels(first: 50) { nodes { name } } \
     parent { id identifier title state { name } } \
     children(first: 50) { nodes { id identifier title state { name } } \
     pageInfo { hasNextPage } } } }"
);
const COMMENTS: &str = concat!(
    "query Comments($id: String!, $after: String) { issue(id: $id) { \
     comments(first: 50, after: $after) { nodes { ",
    comment_fields!(),
    " } ",
    page_info!(),
    " } } }"
);
const ADD_COMMENT: &str = concat!(
    "mutation AddComment($input: CommentCreateInput!) { commentCreate(input: $input) { \
     success comment { ",
    comment_fields!(),
    " } } }"
);
const STATES: &str = "query States($id: String!) { issue(id: $id) { state { id } \
     team { states(first: 100) { nodes { id name type position } } } } }";
const UPDATE: &str = "mutation Update($id: String!, $input: IssueUpdateInput!) { \
     issueUpdate(id: $id, input: $input) { success } }";
const PEOPLE: &str = "query People($filter: UserFilter) { \
     users(first: 20, filter: $filter) { nodes { id displayName name } } }";
const CREATE: &str = "mutation Create($input: IssueCreateInput!) { \
     issueCreate(input: $input) { success issue { id identifier url } } }";

struct Linear {
    transport: Arc<Transport>,
    endpoint: Url,
}

struct LinearTracker(Arc<Linear>);

pub(crate) fn tracker(
    _connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> TrackerResult<Arc<dyn IssueTracker>> {
    // The address is fixed here whatever the saved connection says.
    let endpoint = Url::parse(&format!("{LINEAR_API}/graphql")).map_err(|error| {
        TrackerError::InvalidInput {
            message: error.to_string(),
        }
    })?;
    // A personal API key goes as it is, without a scheme.
    let authorization = secret.expose().to_string();
    let transport = Arc::new(Transport::new(
        Service::Linear,
        http_client,
        authorization,
        vec![secret.expose().to_string()],
        executor,
    )?);
    Ok(Arc::new(LinearTracker(Arc::new(Linear {
        transport,
        endpoint,
    }))))
}

impl Linear {
    /// Sends one operation and returns its `data`.
    async fn graphql(&self, access: Access, query: &str, variables: Value) -> TrackerResult<Value> {
        let body = json!({ "query": query, "variables": variables });
        let answer = self
            .transport
            .send(access, Method::POST, &self.endpoint, Some(&body))
            .await?;
        let service = Service::Linear;
        let transport = &self.transport;
        let status = answer.status;
        let success = (200..300).contains(&status);
        let parsed = serde_json::from_str::<Value>(&answer.body);
        let body = parsed.as_ref().ok();
        let errors = body
            .and_then(|body| body["errors"].as_array())
            .map_or(&[][..], Vec::as_slice);
        let has_code = |code: &str| {
            errors
                .iter()
                .any(|error| error["extensions"]["code"] == json!(code))
        };
        // Linear answers a spent budget with HTTP 400, not only 429.
        if status == 429 || has_code("RATELIMITED") {
            return Err(TrackerError::RateLimited {
                service,
                retry_after: budget_wait(&answer.headers, chrono::Utc::now().timestamp_millis()),
            });
        }
        if status == 401 || has_code("AUTHENTICATION_ERROR") {
            return Err(TrackerError::SecretRejected { service });
        }
        let message = errors.first().map(|error| {
            let message = error["extensions"]["userPresentableMessage"]
                .as_str()
                .or_else(|| error["message"].as_str())
                .unwrap_or_default();
            transport.message(message)
        });
        if status == 403 || has_code("FORBIDDEN") {
            return Err(TrackerError::Forbidden {
                service,
                message: message.unwrap_or_else(|| "no details given".to_string()),
            });
        }
        if status >= 500 {
            return Err(transport.lost_answer(
                access,
                &format!("the server answered HTTP {status}"),
                false,
            ));
        }
        if let Some(message) = message {
            if message.contains("Entity not found") {
                return Err(TrackerError::NotFound { service });
            }
            // A failure inside what a mutation returns comes after the change.
            let after_the_change = access == Access::Write
                && errors
                    .iter()
                    .any(|error| error["path"].as_array().is_some_and(|path| path.len() > 1));
            return Err(if after_the_change {
                transport.lost_answer(access, &message, false)
            } else {
                transport.rejected(message)
            });
        }
        if !success {
            return Err(transport.rejected(format!("HTTP {status}")));
        }
        let error = match parsed {
            Ok(mut body) if body["data"].is_object() => return Ok(body["data"].take()),
            Ok(_) => transport.unexpected("the answer has no data"),
            Err(error) => transport.unexpected(error),
        };
        Err(match access {
            Access::Read => error,
            Access::Write => transport.lost_answer(access, &error.to_string(), false),
        })
    }

    /// A mutation, and what its root field returned once it says it worked.
    async fn mutate(&self, field: &str, query: &str, variables: Value) -> TrackerResult<Value> {
        let mut data = self.graphql(Access::Write, query, variables).await?;
        let result = data[field].take();
        match result["success"].as_bool() {
            Some(true) => Ok(result),
            Some(false) => Err(self.transport.rejected("the change was not made")),
            None => Err(self
                .transport
                .unexpected("the answer does not say it worked")),
        }
    }

    async fn update(&self, id: String, input: Value) -> TrackerResult<()> {
        self.mutate("issueUpdate", UPDATE, json!({ "id": id, "input": input }))
            .await
            .map(|_| ())
    }

    fn nodes<'a>(&self, connection: &'a Value) -> TrackerResult<&'a [Value]> {
        connection["nodes"]
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| self.transport.unexpected("there is no list"))
    }

    fn text<'a>(&self, value: &'a Value, field: &str) -> TrackerResult<&'a str> {
        value[field]
            .as_str()
            .ok_or_else(|| self.transport.unexpected(format!("there is no {field}")))
    }

    async fn viewer(&self) -> TrackerResult<Account> {
        let data = self.graphql(Access::Read, VIEWER, json!({})).await?;
        let viewer = &data["viewer"];
        let id = self.text(viewer, "id")?;
        Ok(Account {
            id: id.to_string(),
            name: viewer["displayName"]
                .as_str()
                .or_else(|| viewer["name"].as_str())
                .unwrap_or(id)
                .to_string(),
            email: viewer["email"].as_str().map(str::to_string),
        })
    }

    fn summary(&self, issue: &Value) -> TrackerResult<IssueSummary> {
        Ok(IssueSummary {
            id: self.text(issue, "id")?.to_string(),
            key: self.text(issue, "identifier")?.to_string(),
            title: issue["title"].as_str().unwrap_or_default().to_string(),
            status: status(&issue["state"]),
            priority: issue["priorityLabel"]
                .as_str()
                .filter(|label| *label != "No priority")
                .map(str::to_string),
            assignee: person(&issue["assignee"]),
            updated_at: issue["updatedAt"].as_str().unwrap_or_default().to_string(),
        })
    }

    async fn issues(
        &self,
        query: IssueQuery,
        cursor: Option<String>,
    ) -> TrackerResult<Page<IssueSummary>> {
        let mut filter = serde_json::Map::new();
        if let Some(team) = &query.container {
            filter.insert("team".to_string(), json!({ "id": { "eq": team } }));
        }
        let me = json!({ "isMe": { "eq": true } });
        let mut term = None;
        match query.list {
            IssueList::AssignedToMe => {
                filter.insert("assignee".to_string(), me);
            }
            IssueList::ReportedByMe => {
                filter.insert("creator".to_string(), me);
            }
            IssueList::RecentlyUpdated => {
                filter.insert("updatedAt".to_string(), json!({ "gt": "-P30D" }));
            }
            IssueList::Search(text) => term = Some(text),
            IssueList::Jql(_) => {
                return Err(TrackerError::InvalidInput {
                    message: t("JQL is a Jira language; Linear is searched by words.").to_string(),
                });
            }
        }
        let (field, data) = match term {
            Some(term) => (
                "searchIssues",
                self.graphql(
                    Access::Read,
                    SEARCH,
                    json!({ "term": term, "after": cursor, "filter": filter }),
                )
                .await?,
            ),
            None => (
                "issues",
                self.graphql(
                    Access::Read,
                    ISSUES,
                    json!({ "after": cursor, "filter": filter }),
                )
                .await?,
            ),
        };
        let connection = &data[field];
        Ok(Page {
            items: self
                .nodes(connection)?
                .iter()
                .map(|issue| self.summary(issue))
                .collect::<TrackerResult<_>>()?,
            next: next_cursor(connection),
        })
    }

    async fn containers(&self) -> TrackerResult<Vec<Container>> {
        let mut teams = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let data = self
                .graphql(Access::Read, TEAMS, json!({ "after": after }))
                .await?;
            let connection = &data["teams"];
            for team in self.nodes(connection)? {
                let key = self.text(team, "key")?;
                teams.push(Container {
                    id: self.text(team, "id")?.to_string(),
                    key: key.to_string(),
                    name: team["name"].as_str().unwrap_or(key).to_string(),
                });
            }
            after = next_cursor(connection);
            if after.is_none() {
                break;
            }
        }
        Ok(teams)
    }

    async fn issue(&self, id: String) -> TrackerResult<IssueDetail> {
        let data = self
            .graphql(Access::Read, ISSUE, json!({ "id": id }))
            .await?;
        let issue = &data["issue"];
        let summary = self.summary(issue)?;
        let description = issue["description"].as_str().unwrap_or_default();
        Ok(IssueDetail {
            description: description.to_string(),
            editable_description: Some(description.to_string()),
            labels: issue["labels"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|label| label["name"].as_str().map(str::to_string))
                .collect(),
            parent: link(&issue["parent"]),
            children: Ok(issue["children"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(link)
                .collect()),
            has_more_children: issue["children"]["pageInfo"]["hasNextPage"] == json!(true),
            url: issue["url"].as_str().unwrap_or_default().to_string(),
            summary,
        })
    }

    fn comment(&self, comment: &Value) -> TrackerResult<Comment> {
        Ok(Comment {
            id: self.text(comment, "id")?.to_string(),
            author: comment["user"]["displayName"]
                .as_str()
                .or_else(|| comment["botActor"]["name"].as_str())
                .unwrap_or("Unknown")
                .to_string(),
            body: comment["body"].as_str().unwrap_or_default().to_string(),
            created_at: comment["createdAt"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
    }

    async fn comments(&self, id: String, cursor: Option<String>) -> TrackerResult<Page<Comment>> {
        let data = self
            .graphql(Access::Read, COMMENTS, json!({ "id": id, "after": cursor }))
            .await?;
        let connection = &data["issue"]["comments"];
        let mut items = self
            .nodes(connection)?
            .iter()
            .map(|comment| self.comment(comment))
            .collect::<TrackerResult<Vec<_>>>()?;
        items.sort_by(|first, second| first.created_at.cmp(&second.created_at));
        Ok(Page {
            items,
            next: next_cursor(connection),
        })
    }

    async fn transitions(&self, id: String) -> TrackerResult<Vec<Transition>> {
        let data = self
            .graphql(Access::Read, STATES, json!({ "id": id }))
            .await?;
        let issue = &data["issue"];
        let current = issue["state"]["id"].as_str();
        let mut states = self.nodes(&issue["team"]["states"])?.to_vec();
        states.sort_by(|first, second| {
            let position = |state: &Value| state["position"].as_f64().unwrap_or_default();
            position(first).total_cmp(&position(second))
        });
        states
            .iter()
            .filter(|state| state["id"].as_str() != current)
            .map(|state| {
                let status = status(state);
                Ok(Transition {
                    id: self.text(state, "id")?.to_string(),
                    name: status.name.clone(),
                    status,
                    required_fields: Vec::new(),
                })
            })
            .collect()
    }

    async fn find_people(&self, query: String) -> TrackerResult<Vec<Person>> {
        let mut filter = json!({ "active": { "eq": true } });
        if !query.trim().is_empty() {
            let matches = json!({ "containsIgnoreCase": query.trim() });
            filter["or"] = json!([{ "name": matches }, { "displayName": matches }]);
        }
        let data = self
            .graphql(Access::Read, PEOPLE, json!({ "filter": filter }))
            .await?;
        Ok(self
            .nodes(&data["users"])?
            .iter()
            .filter_map(person)
            .collect())
    }

    async fn create_issue(&self, issue: NewIssue) -> TrackerResult<CreatedIssue> {
        let mut input = json!({ "teamId": issue.container, "title": issue.title });
        if !issue.description.trim().is_empty() {
            input["description"] = json!(issue.description);
        }
        let result = self
            .mutate("issueCreate", CREATE, json!({ "input": input }))
            .await?;
        let created = &result["issue"];
        Ok(CreatedIssue {
            id: self.text(created, "id")?.to_string(),
            key: self.text(created, "identifier")?.to_string(),
            url: created["url"].as_str().unwrap_or_default().to_string(),
        })
    }
}

impl LinearTracker {
    fn read<T: 'static + Send>(
        &self,
        read: impl FnOnce(Arc<Linear>) -> TrackerFuture<T>,
    ) -> TrackerFuture<T> {
        read(self.0.clone())
    }

    /// The write takes its place in the queue now, not when first polled.
    fn write<T: 'static + Send>(
        &self,
        write: impl FnOnce(Arc<Linear>) -> TrackerFuture<T>,
    ) -> TrackerFuture<T> {
        let linear = self.0.clone();
        let transport = linear.transport.clone();
        transport.queued(write(linear)).boxed()
    }
}

impl IssueTracker for LinearTracker {
    fn viewer(&self) -> TrackerFuture<Account> {
        self.read(|linear| async move { linear.viewer().await }.boxed())
    }

    fn issues(
        &self,
        query: IssueQuery,
        cursor: Option<String>,
    ) -> TrackerFuture<Page<IssueSummary>> {
        self.read(|linear| async move { linear.issues(query, cursor).await }.boxed())
    }

    fn containers(&self) -> TrackerFuture<Vec<Container>> {
        self.read(|linear| async move { linear.containers().await }.boxed())
    }

    fn issue(&self, id: String) -> TrackerFuture<IssueDetail> {
        self.read(|linear| async move { linear.issue(id).await }.boxed())
    }

    fn comments(&self, id: String, cursor: Option<String>) -> TrackerFuture<Page<Comment>> {
        self.read(|linear| async move { linear.comments(id, cursor).await }.boxed())
    }

    fn add_comment(&self, id: String, body: String) -> TrackerFuture<Comment> {
        self.write(|linear| {
            async move {
                let input = json!({ "input": { "issueId": id, "body": body } });
                let result = linear.mutate("commentCreate", ADD_COMMENT, input).await?;
                linear.comment(&result["comment"])
            }
            .boxed()
        })
    }

    fn transitions(&self, id: String) -> TrackerFuture<Vec<Transition>> {
        self.read(|linear| async move { linear.transitions(id).await }.boxed())
    }

    fn transition(&self, id: String, transition: String) -> TrackerFuture<()> {
        self.write(|linear| {
            async move { linear.update(id, json!({ "stateId": transition })).await }.boxed()
        })
    }

    fn find_people(&self, _id: String, query: String) -> TrackerFuture<Vec<Person>> {
        self.read(|linear| async move { linear.find_people(query).await }.boxed())
    }

    fn assign(&self, id: String, person: Option<String>) -> TrackerFuture<()> {
        self.write(|linear| {
            async move { linear.update(id, json!({ "assigneeId": person })).await }.boxed()
        })
    }

    fn set_title(&self, id: String, title: String) -> TrackerFuture<()> {
        self.write(|linear| {
            async move { linear.update(id, json!({ "title": title })).await }.boxed()
        })
    }

    fn set_description(&self, id: String, description: String) -> TrackerFuture<()> {
        self.write(|linear| {
            async move {
                linear
                    .update(id, json!({ "description": description }))
                    .await
            }
            .boxed()
        })
    }

    fn issue_types(&self, _container: String) -> TrackerFuture<Vec<IssueType>> {
        futures::future::ready(Ok(Vec::new())).boxed()
    }

    fn create_issue(&self, issue: NewIssue) -> TrackerFuture<CreatedIssue> {
        self.write(|linear| async move { linear.create_issue(issue).await }.boxed())
    }
}

/// How long until the budget that ran out comes back: `Retry-After`, or the
/// reset of whichever of Linear's budgets is spent (given in epoch
/// milliseconds). Its complexity budget is spent as soon as what is left does
/// not cover the query just sent.
fn budget_wait(headers: &HeaderMap, now_milliseconds: i64) -> Option<Duration> {
    if let Some(wait) = retry_after(headers) {
        return Some(wait);
    }
    let number = |name: &str| header(headers, name)?.trim().parse::<i64>().ok();
    let cost = number("x-complexity").unwrap_or(1).max(1);
    let budgets = [
        ("x-ratelimit-requests", 1),
        ("x-ratelimit-endpoint-requests", 1),
        ("x-ratelimit-complexity", cost),
    ];
    let reset = budgets
        .iter()
        .filter(|(budget, needed)| {
            number(&format!("{budget}-remaining")).is_some_and(|left| left < *needed)
        })
        .filter_map(|(budget, _)| number(&format!("{budget}-reset")))
        .max()?;
    let wait = u64::try_from(reset.saturating_sub(now_milliseconds)).ok()?;
    Some(Duration::from_millis(wait))
}

fn next_cursor(connection: &Value) -> Option<String> {
    (connection["pageInfo"]["hasNextPage"] == json!(true))
        .then(|| connection["pageInfo"]["endCursor"].as_str())
        .flatten()
        .map(str::to_string)
}

fn status(state: &Value) -> Status {
    Status {
        name: state["name"].as_str().unwrap_or_default().to_string(),
        category: match state["type"].as_str() {
            Some("started") => StatusCategory::InProgress,
            Some("completed" | "canceled") => StatusCategory::Done,
            _ => StatusCategory::Todo,
        },
    }
}

fn person(user: &Value) -> Option<Person> {
    let id = user["id"].as_str()?;
    Some(Person {
        id: id.to_string(),
        name: user["displayName"]
            .as_str()
            .or_else(|| user["name"].as_str())
            .unwrap_or(id)
            .to_string(),
    })
}

fn link(issue: &Value) -> Option<IssueLink> {
    Some(IssueLink {
        id: issue["id"].as_str()?.to_string(),
        key: issue["identifier"].as_str()?.to_string(),
        title: issue["title"].as_str().unwrap_or_default().to_string(),
        status: issue["state"]["name"].as_str().map(str::to_string),
    })
}
