//! Jira Cloud (REST v3, ADF) and Jira Server / Data Center (REST v2, plain
//! text).

use i18n::t;
use std::sync::Arc;

use base64::Engine as _;
use futures::FutureExt as _;
use gpui::BackgroundExecutor;
use http_client::{HttpClient, Method};
use serde_json::{Value, json};
use url::Url;

use crate::adf::{adf_to_markdown, plain_text_to_markdown};
use crate::connection::{Connection, Secret, TrackerKind, parse_site};
use crate::error::{Service, TrackerError, TrackerResult};
use crate::markdown_to_adf::{editable_markdown, markdown_to_adf};
use crate::model::{
    Account, Comment, Container, CreatedIssue, IssueDetail, IssueLink, IssueList, IssueQuery,
    IssueSummary, IssueType, NewIssue, Page, Person, Status, StatusCategory, Transition,
};
use crate::tracker::{IssueTracker, TrackerFuture};
use crate::transport::{Access, Answer, Transport, retry_after};

const PAGE_SIZE: usize = 50;
/// Bounds the reads that run to the end, so a server that never says "last"
/// cannot keep one going.
const MAX_PAGES: usize = 40;
const LIST_FIELDS: [&str; 5] = ["summary", "status", "priority", "assignee", "updated"];
const DETAIL_FIELDS: &str =
    "summary,description,status,priority,assignee,updated,labels,parent,subtasks";

struct Jira {
    transport: Arc<Transport>,
    site: Url,
    /// Cloud speaks REST v3 and ADF; Server speaks v2 and plain text.
    cloud: bool,
}

struct JiraTracker(Arc<Jira>);

pub(crate) fn tracker(
    connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> TrackerResult<Arc<dyn IssueTracker>> {
    let cloud = connection.kind == TrackerKind::JiraCloud;
    // Checked again here: the saved address is only as good as what saved it.
    let site = parse_site(connection.kind, &connection.site)?;
    let site = Url::parse(&site).map_err(|error| TrackerError::InvalidInput {
        message: error.to_string(),
    })?;
    let mut hidden = vec![secret.expose().to_string()];
    let authorization = if cloud {
        let email = connection
            .email
            .as_deref()
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .ok_or_else(|| TrackerError::InvalidInput {
                message: t("Jira Cloud needs the email of the account.").to_string(),
            })?;
        let basic = base64::engine::general_purpose::STANDARD
            .encode(format!("{email}:{}", secret.expose()));
        hidden.push(basic.clone());
        format!("Basic {basic}")
    } else {
        format!("Bearer {}", secret.expose())
    };
    let transport = Arc::new(Transport::new(
        Service::Jira,
        http_client,
        authorization,
        hidden,
        executor,
    )?);
    Ok(Arc::new(JiraTracker(Arc::new(Jira {
        transport,
        site,
        cloud,
    }))))
}

impl Jira {
    /// `{site}/rest/api/{version}/{segments}`.
    fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> TrackerResult<Url> {
        // The url crate drops these instead of encoding them, so a key of
        // `..` would ask for something else.
        if segments
            .iter()
            .any(|segment| matches!(*segment, "" | "." | ".."))
        {
            return Err(TrackerError::InvalidInput {
                message: t("That is not an issue or project key.").to_string(),
            });
        }
        let mut url = self.site.clone();
        url.path_segments_mut()
            .map_err(|()| TrackerError::InvalidInput {
                message: t("The saved address has no path.").to_string(),
            })?
            .pop_if_empty()
            .extend(["rest", "api", if self.cloud { "3" } else { "2" }])
            .extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    fn browse_url(&self, key: &str) -> String {
        format!("{}/browse/{key}", self.site.as_str().trim_end_matches('/'))
    }

    fn check(&self, access: Access, answer: Answer) -> TrackerResult<String> {
        let service = Service::Jira;
        let transport = &self.transport;
        match answer.status {
            200..300 => Ok(answer.body),
            401 => Err(TrackerError::SecretRejected { service }),
            403 => Err(TrackerError::Forbidden {
                service,
                message: transport.message(error_text(&answer)),
            }),
            404 => Err(TrackerError::NotFound { service }),
            429 => Err(TrackerError::RateLimited {
                service,
                retry_after: retry_after(&answer.headers),
            }),
            503 if retry_after(&answer.headers).is_some() => Err(TrackerError::RateLimited {
                service,
                retry_after: retry_after(&answer.headers),
            }),
            // A server error can come after the change was made.
            500.. => Err(transport.lost_answer(
                access,
                &format!("the server answered HTTP {}", answer.status),
                false,
            )),
            _ => Err(transport.rejected(error_text(&answer))),
        }
    }

    async fn read(&self, url: Url) -> TrackerResult<Value> {
        let answer = self
            .transport
            .send(Access::Read, Method::GET, &url, None)
            .await?;
        self.json(&self.check(Access::Read, answer)?)
    }

    fn json(&self, body: &str) -> TrackerResult<Value> {
        serde_json::from_str(body).map_err(|error| self.transport.unexpected(error))
    }

    /// A write whose answer carries nothing Zode needs.
    async fn write(&self, method: Method, url: Url, body: Value) -> TrackerResult<()> {
        let answer = self
            .transport
            .send(Access::Write, method, &url, Some(&body))
            .await?;
        self.check(Access::Write, answer).map(|_| ())
    }

    async fn create(&self, url: Url, body: Value) -> TrackerResult<Value> {
        let answer = self
            .transport
            .send(Access::Write, Method::POST, &url, Some(&body))
            .await?;
        // The status says it was done, so sending it again would do it twice.
        self.json(&self.check(Access::Write, answer)?)
            .map_err(|error| {
                self.transport
                    .lost_answer(Access::Write, &error.to_string(), false)
            })
    }

    async fn search(
        &self,
        jql: &str,
        fields: &[&str],
        cursor: Option<&str>,
    ) -> TrackerResult<Page<Value>> {
        let mut body = json!({ "jql": jql, "maxResults": PAGE_SIZE, "fields": fields });
        let url = if self.cloud {
            if let Some(cursor) = cursor {
                body["nextPageToken"] = json!(cursor);
            }
            self.url(&["search", "jql"], &[])?
        } else {
            body["startAt"] = json!(offset(cursor));
            self.url(&["search"], &[])?
        };
        // A search is a POST that changes nothing.
        let answer = self
            .transport
            .send(Access::Read, Method::POST, &url, Some(&body))
            .await?;
        let mut answer = self.json(&self.check(Access::Read, answer)?)?;
        let items = self.take_array(&mut answer, "issues")?;
        let next = if self.cloud {
            answer["nextPageToken"]
                .as_str()
                .filter(|token| Some(*token) != cursor && answer["isLast"] != json!(true))
                .map(str::to_string)
        } else {
            next_offset(&answer, cursor, items.len())
        };
        Ok(Page { items, next })
    }

    fn take_array(&self, answer: &mut Value, name: &str) -> TrackerResult<Vec<Value>> {
        match answer.get_mut(name).map(Value::take) {
            Some(Value::Array(items)) => Ok(items),
            _ => Err(self
                .transport
                .unexpected(format!("there is no list of {name}"))),
        }
    }

    async fn viewer(&self) -> TrackerResult<Account> {
        let user = self.read(self.url(&["myself"], &[])?).await?;
        let person = self
            .person(&user)
            .ok_or_else(|| self.transport.unexpected("the account has no id"))?;
        Ok(Account {
            id: person.id,
            name: person.name,
            email: user["emailAddress"].as_str().map(str::to_string),
        })
    }

    /// Cloud names people by account id, Server by user name.
    fn person(&self, user: &Value) -> Option<Person> {
        let id = ["accountId", "name", "key"]
            .iter()
            .find_map(|field| user[*field].as_str())
            .filter(|id| !id.is_empty())?;
        Some(Person {
            id: id.to_string(),
            name: user["displayName"].as_str().unwrap_or(id).to_string(),
        })
    }

    fn summary(&self, issue: &Value) -> TrackerResult<IssueSummary> {
        let key = issue["key"]
            .as_str()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| self.transport.unexpected("an issue has no key"))?;
        let fields = &issue["fields"];
        Ok(IssueSummary {
            id: key.to_string(),
            key: key.to_string(),
            title: fields["summary"].as_str().unwrap_or_default().to_string(),
            status: status(&fields["status"]),
            priority: fields["priority"]["name"].as_str().map(str::to_string),
            assignee: self.person(&fields["assignee"]),
            updated_at: time(fields["updated"].as_str().unwrap_or_default()),
        })
    }

    async fn issues(
        &self,
        query: IssueQuery,
        cursor: Option<String>,
    ) -> TrackerResult<Page<IssueSummary>> {
        let page = self
            .search(&jql(&query), &LIST_FIELDS, cursor.as_deref())
            .await?;
        Ok(Page {
            items: page
                .items
                .iter()
                .map(|issue| self.summary(issue))
                .collect::<TrackerResult<_>>()?,
            next: page.next,
        })
    }

    async fn containers(&self) -> TrackerResult<Vec<Container>> {
        let projects = if self.cloud {
            self.every_page(&["project", "search"], &["values"]).await?
        } else {
            let answer = self.read(self.url(&["project"], &[])?).await?;
            match answer {
                Value::Array(projects) => projects,
                _ => return Err(self.transport.unexpected("there is no list of projects")),
            }
        };
        Ok(projects
            .iter()
            .filter_map(|project| {
                let key = project["key"].as_str()?;
                Some(Container {
                    id: key.to_string(),
                    key: key.to_string(),
                    name: project["name"].as_str().unwrap_or(key).to_string(),
                })
            })
            .collect())
    }

    /// Every item of a `startAt` paged list, under whichever of `names` the
    /// server uses.
    async fn every_page(&self, segments: &[&str], names: &[&str]) -> TrackerResult<Vec<Value>> {
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let start = items.len().to_string();
            let size = PAGE_SIZE.to_string();
            let url = self.url(segments, &[("startAt", &start), ("maxResults", &size)])?;
            let mut answer = self.read(url).await?;
            let name = names
                .iter()
                .find(|name| answer.get(**name).is_some())
                .or_else(|| names.first())
                .copied()
                .unwrap_or_default();
            let page = self.take_array(&mut answer, name)?;
            let is_last = page.is_empty()
                || answer["isLast"] == json!(true)
                || answer["total"]
                    .as_u64()
                    .is_some_and(|total| (items.len() + page.len()) as u64 >= total);
            items.extend(page);
            if is_last {
                break;
            }
        }
        Ok(items)
    }

    async fn issue(&self, key: String) -> TrackerResult<IssueDetail> {
        let url = self.url(&["issue", &key], &[("fields", DETAIL_FIELDS)])?;
        let issue = self.read(url).await?;
        let summary = self.summary(&issue)?;
        let fields = &issue["fields"];
        let description = &fields["description"];
        let (description, editable_description) = if self.cloud {
            let shown = if description.is_null() {
                String::new()
            } else {
                adf_to_markdown(description)
            };
            (shown, editable_markdown(description))
        } else {
            let text = description.as_str().unwrap_or_default();
            (plain_text_to_markdown(text), Some(text.to_string()))
        };
        let (children, has_more_children) = if self.cloud {
            // Cloud lists an epic's issues only through a search.
            let jql = format!("parent = {} ORDER BY created ASC", quoted(&summary.key));
            match self.search(&jql, &["summary", "status"], None).await {
                Ok(page) => (
                    Ok(page.items.iter().filter_map(link).collect()),
                    page.next.is_some(),
                ),
                Err(error) => (Err(error), false),
            }
        } else {
            let subtasks = fields["subtasks"].as_array().map_or(&[][..], Vec::as_slice);
            (Ok(subtasks.iter().filter_map(link).collect()), false)
        };
        Ok(IssueDetail {
            url: self.browse_url(&summary.key),
            description,
            editable_description,
            labels: fields["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|label| label.as_str().map(str::to_string))
                .collect(),
            parent: link(&fields["parent"]),
            children,
            has_more_children,
            summary,
        })
    }

    fn body_text(&self, markdown: &str) -> Value {
        if self.cloud {
            markdown_to_adf(markdown)
        } else {
            json!(markdown)
        }
    }

    fn comment(&self, comment: &Value) -> TrackerResult<Comment> {
        let id = comment["id"]
            .as_str()
            .ok_or_else(|| self.transport.unexpected("a comment has no id"))?;
        let body = &comment["body"];
        Ok(Comment {
            id: id.to_string(),
            author: comment["author"]["displayName"]
                .as_str()
                .unwrap_or("Unknown")
                .to_string(),
            body: match body.as_str() {
                Some(text) => plain_text_to_markdown(text),
                None => adf_to_markdown(body),
            },
            created_at: time(comment["created"].as_str().unwrap_or_default()),
        })
    }

    async fn comments(&self, key: String, cursor: Option<String>) -> TrackerResult<Page<Comment>> {
        let start = offset(cursor.as_deref()).to_string();
        let size = PAGE_SIZE.to_string();
        let url = self.url(
            &["issue", &key, "comment"],
            &[
                ("startAt", &start),
                ("maxResults", &size),
                ("orderBy", "created"),
            ],
        )?;
        let mut answer = self.read(url).await?;
        let comments = self.take_array(&mut answer, "comments")?;
        let next = next_offset(&answer, cursor.as_deref(), comments.len());
        Ok(Page {
            items: comments
                .iter()
                .map(|comment| self.comment(comment))
                .collect::<TrackerResult<_>>()?,
            next,
        })
    }

    async fn transitions(&self, key: String) -> TrackerResult<Vec<Transition>> {
        let url = self.url(
            &["issue", &key, "transitions"],
            &[("expand", "transitions.fields")],
        )?;
        let mut answer = self.read(url).await?;
        Ok(self
            .take_array(&mut answer, "transitions")?
            .iter()
            .filter_map(|transition| {
                let id = transition["id"].as_str()?;
                Some(Transition {
                    id: id.to_string(),
                    name: transition["name"].as_str().unwrap_or(id).to_string(),
                    status: status(&transition["to"]),
                    required_fields: required_fields(&transition["fields"]),
                })
            })
            .collect())
    }

    async fn find_people(&self, key: String, query: String) -> TrackerResult<Vec<Person>> {
        let parameter = if self.cloud { "query" } else { "username" };
        let url = self.url(
            &["user", "assignable", "search"],
            &[
                ("issueKey", &key),
                (parameter, &query),
                ("maxResults", "20"),
            ],
        )?;
        match self.read(url).await? {
            Value::Array(users) => Ok(users.iter().filter_map(|user| self.person(user)).collect()),
            _ => Err(self.transport.unexpected("there is no list of people")),
        }
    }

    async fn issue_types(&self, project: String) -> TrackerResult<Vec<IssueType>> {
        let types = self
            .every_page(
                &["issue", "createmeta", &project, "issuetypes"],
                &["issueTypes", "values"],
            )
            .await?;
        Ok(types
            .iter()
            // A sub-task needs a parent, which the form does not ask for.
            .filter(|kind| kind["subtask"] != json!(true))
            .filter_map(|kind| {
                let id = kind["id"].as_str()?;
                Some(IssueType {
                    id: id.to_string(),
                    name: kind["name"].as_str().unwrap_or(id).to_string(),
                })
            })
            .collect())
    }

    async fn create_issue(&self, issue: NewIssue) -> TrackerResult<CreatedIssue> {
        let issue_type = issue.issue_type.ok_or_else(|| TrackerError::InvalidInput {
            message: t("Choose a type for the issue.").to_string(),
        })?;
        let mut fields = json!({
            "project": { "key": issue.container },
            "issuetype": { "id": issue_type },
            "summary": issue.title,
        });
        if !issue.description.trim().is_empty() {
            fields["description"] = self.body_text(&issue.description);
        }
        let created = self
            .create(self.url(&["issue"], &[])?, json!({ "fields": fields }))
            .await?;
        let key = created["key"]
            .as_str()
            .ok_or_else(|| self.transport.unexpected("the new issue has no key"))?;
        Ok(CreatedIssue {
            id: key.to_string(),
            key: key.to_string(),
            url: self.browse_url(key),
        })
    }
}

impl JiraTracker {
    fn read<T: 'static + Send>(
        &self,
        read: impl FnOnce(Arc<Jira>) -> TrackerFuture<T>,
    ) -> TrackerFuture<T> {
        read(self.0.clone())
    }

    /// The write takes its place in the queue now, not when first polled.
    fn write<T: 'static + Send>(
        &self,
        write: impl FnOnce(Arc<Jira>) -> TrackerFuture<T>,
    ) -> TrackerFuture<T> {
        let jira = self.0.clone();
        let transport = jira.transport.clone();
        transport.queued(write(jira)).boxed()
    }
}

impl IssueTracker for JiraTracker {
    fn viewer(&self) -> TrackerFuture<Account> {
        self.read(|jira| async move { jira.viewer().await }.boxed())
    }

    fn issues(
        &self,
        query: IssueQuery,
        cursor: Option<String>,
    ) -> TrackerFuture<Page<IssueSummary>> {
        self.read(|jira| async move { jira.issues(query, cursor).await }.boxed())
    }

    fn containers(&self) -> TrackerFuture<Vec<Container>> {
        self.read(|jira| async move { jira.containers().await }.boxed())
    }

    fn issue(&self, id: String) -> TrackerFuture<IssueDetail> {
        self.read(|jira| async move { jira.issue(id).await }.boxed())
    }

    fn comments(&self, id: String, cursor: Option<String>) -> TrackerFuture<Page<Comment>> {
        self.read(|jira| async move { jira.comments(id, cursor).await }.boxed())
    }

    fn add_comment(&self, id: String, body: String) -> TrackerFuture<Comment> {
        self.write(|jira| {
            async move {
                let url = jira.url(&["issue", &id, "comment"], &[])?;
                let body = json!({ "body": jira.body_text(&body) });
                let created = jira.create(url, body).await?;
                jira.comment(&created)
            }
            .boxed()
        })
    }

    fn transitions(&self, id: String) -> TrackerFuture<Vec<Transition>> {
        self.read(|jira| async move { jira.transitions(id).await }.boxed())
    }

    fn transition(&self, id: String, transition: String) -> TrackerFuture<()> {
        self.write(|jira| {
            async move {
                let url = jira.url(&["issue", &id, "transitions"], &[])?;
                let body = json!({ "transition": { "id": transition } });
                jira.write(Method::POST, url, body).await
            }
            .boxed()
        })
    }

    fn find_people(&self, id: String, query: String) -> TrackerFuture<Vec<Person>> {
        self.read(|jira| async move { jira.find_people(id, query).await }.boxed())
    }

    fn assign(&self, id: String, person: Option<String>) -> TrackerFuture<()> {
        self.write(|jira| {
            async move {
                let url = jira.url(&["issue", &id, "assignee"], &[])?;
                let body = if jira.cloud {
                    json!({ "accountId": person })
                } else {
                    json!({ "name": person })
                };
                jira.write(Method::PUT, url, body).await
            }
            .boxed()
        })
    }

    fn set_title(&self, id: String, title: String) -> TrackerFuture<()> {
        self.write(|jira| {
            async move {
                let url = jira.url(&["issue", &id], &[])?;
                let body = json!({ "fields": { "summary": title } });
                jira.write(Method::PUT, url, body).await
            }
            .boxed()
        })
    }

    fn set_description(&self, id: String, description: String) -> TrackerFuture<()> {
        self.write(|jira| {
            async move {
                let url = jira.url(&["issue", &id], &[])?;
                let body = json!({ "fields": { "description": jira.body_text(&description) } });
                jira.write(Method::PUT, url, body).await
            }
            .boxed()
        })
    }

    fn issue_types(&self, container: String) -> TrackerFuture<Vec<IssueType>> {
        self.read(|jira| async move { jira.issue_types(container).await }.boxed())
    }

    fn create_issue(&self, issue: NewIssue) -> TrackerFuture<CreatedIssue> {
        self.write(|jira| async move { jira.create_issue(issue).await }.boxed())
    }
}

fn jql(query: &IssueQuery) -> String {
    let condition = match &query.list {
        IssueList::Jql(jql) => return jql.clone(),
        IssueList::AssignedToMe => "assignee = currentUser()".to_string(),
        IssueList::ReportedByMe => "reporter = currentUser()".to_string(),
        IssueList::RecentlyUpdated => "updated >= -30d".to_string(),
        IssueList::Search(text) => format!("text ~ {}", quoted(text)),
    };
    let project = query
        .container
        .as_deref()
        .map(|project| format!("project = {} AND ", quoted(project)))
        .unwrap_or_default();
    format!("{project}{condition} ORDER BY updated DESC")
}

/// A JQL string literal.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn offset(cursor: Option<&str>) -> u64 {
    cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(0)
}

fn next_offset(answer: &Value, cursor: Option<&str>, read: usize) -> Option<String> {
    let next = offset(cursor).saturating_add(read as u64);
    let total = answer["total"].as_u64()?;
    (read > 0 && next < total).then(|| next.to_string())
}

fn status(status: &Value) -> Status {
    Status {
        name: status["name"].as_str().unwrap_or_default().to_string(),
        category: match status["statusCategory"]["key"].as_str() {
            Some("indeterminate") => StatusCategory::InProgress,
            Some("done") => StatusCategory::Done,
            _ => StatusCategory::Todo,
        },
    }
}

fn link(issue: &Value) -> Option<IssueLink> {
    let key = issue["key"].as_str()?;
    Some(IssueLink {
        id: key.to_string(),
        key: key.to_string(),
        title: issue["fields"]["summary"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        status: issue["fields"]["status"]["name"]
            .as_str()
            .map(str::to_string),
    })
}

fn required_fields(fields: &Value) -> Vec<String> {
    fields
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, field)| {
            field["required"] == json!(true) && field["hasDefaultValue"] != json!(true)
        })
        .map(|(key, field)| field["name"].as_str().unwrap_or(key).to_string())
        .collect()
}

/// Jira writes `+0700` where RFC 3339 wants `+07:00`.
fn time(time: &str) -> String {
    chrono::DateTime::parse_from_str(time, "%Y-%m-%dT%H:%M:%S%.f%z").map_or_else(
        |_| time.to_string(),
        |time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
    )
}

/// What Jira said, from the shapes its errors come in.
fn error_text(answer: &Answer) -> String {
    let body = serde_json::from_str::<Value>(&answer.body).unwrap_or_default();
    let mut messages = body["errorMessages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message.as_str().map(str::to_string))
        .collect::<Vec<_>>();
    messages.extend(
        body["errors"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(field, message)| Some(format!("{field}: {}", message.as_str()?))),
    );
    messages.extend(body["message"].as_str().map(str::to_string));
    if messages.is_empty() {
        format!("HTTP {}", answer.status)
    } else {
        messages.join("; ")
    }
}
