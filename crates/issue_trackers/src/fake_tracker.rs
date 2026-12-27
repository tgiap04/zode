//! A tracker kept in memory, for the tab's tests. It records every call, pages
//! by two, and can be told to fail the next read or write.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use parking_lot::Mutex;

use crate::error::{Service, TrackerError, TrackerResult};
use crate::model::{
    Account, Comment, Container, CreatedIssue, IssueDetail, IssueList, IssueQuery, IssueSummary,
    IssueType, NewIssue, Page, Person, Status, StatusCategory, Transition,
};
use crate::tracker::{IssueTracker, TrackerFuture};

const PAGE_SIZE: usize = 2;

#[derive(Default)]
struct State {
    calls: Vec<String>,
    issues: Vec<IssueDetail>,
    comments: HashMap<String, Vec<Comment>>,
    transitions: Vec<Transition>,
    read_failures: VecDeque<TrackerError>,
    write_failures: VecDeque<TrackerError>,
    held_write: Option<oneshot::Receiver<()>>,
}

#[derive(Clone, Default)]
pub struct FakeTracker(Arc<Mutex<State>>);

impl FakeTracker {
    pub fn new() -> Self {
        let fake = Self::default();
        fake.0.lock().transitions = vec![
            transition("21", "Start", "In Progress", &[]),
            transition("31", "Resolve", "Done", &["Resolution"]),
        ];
        fake
    }

    pub fn add_issue(&self, key: &str, title: &str) {
        self.0.lock().issues.push(IssueDetail {
            summary: IssueSummary {
                id: key.to_string(),
                key: key.to_string(),
                title: title.to_string(),
                status: status("To Do"),
                priority: None,
                assignee: None,
                updated_at: "2026-01-02T03:04:05Z".to_string(),
            },
            description: "Body".to_string(),
            editable_description: Some("Body".to_string()),
            labels: Vec::new(),
            parent: None,
            children: Ok(Vec::new()),
            has_more_children: false,
            url: format!("https://acme.atlassian.net/browse/{key}"),
        });
    }

    /// Changes an issue as if someone else had.
    pub fn edit(&self, key: &str, edit: impl FnOnce(&mut IssueDetail)) {
        let mut state = self.0.lock();
        if let Some(issue) = state.issues.iter_mut().find(|one| one.summary.id == key) {
            edit(issue);
        }
    }

    pub fn issue_detail(&self, key: &str) -> Option<IssueDetail> {
        let state = self.0.lock();
        state
            .issues
            .iter()
            .find(|one| one.summary.id == key)
            .cloned()
    }

    pub fn calls(&self) -> Vec<String> {
        self.0.lock().calls.clone()
    }

    pub fn fail_next_read(&self, error: TrackerError) {
        self.0.lock().read_failures.push_back(error);
    }

    pub fn fail_next_write(&self, error: TrackerError) {
        self.0.lock().write_failures.push_back(error);
    }

    /// Holds the next write until the sender is used or dropped.
    pub fn hold_next_write(&self) -> oneshot::Sender<()> {
        let (release, released) = oneshot::channel();
        self.0.lock().held_write = Some(released);
        release
    }

    fn read<T: Send + 'static>(
        &self,
        call: String,
        read: impl FnOnce(&mut State) -> TrackerResult<T>,
    ) -> TrackerFuture<T> {
        let mut state = self.0.lock();
        state.calls.push(call);
        let result = match state.read_failures.pop_front() {
            Some(error) => Err(error),
            None => read(&mut state),
        };
        futures::future::ready(result).boxed()
    }

    fn write<T: Send + 'static>(
        &self,
        call: String,
        write: impl FnOnce(&mut State) -> TrackerResult<T> + Send + 'static,
    ) -> TrackerFuture<T> {
        let shared = self.0.clone();
        let held = {
            let mut state = shared.lock();
            state.calls.push(call);
            state.held_write.take()
        };
        async move {
            if let Some(held) = held {
                // A dropped sender releases it too.
                held.await.ok();
            }
            let mut state = shared.lock();
            match state.write_failures.pop_front() {
                Some(error) => Err(error),
                None => write(&mut state),
            }
        }
        .boxed()
    }
}

fn status(name: &str) -> Status {
    Status {
        name: name.to_string(),
        category: match name {
            "Done" => StatusCategory::Done,
            "In Progress" => StatusCategory::InProgress,
            _ => StatusCategory::Todo,
        },
    }
}

fn transition(id: &str, name: &str, to: &str, required: &[&str]) -> Transition {
    Transition {
        id: id.to_string(),
        name: name.to_string(),
        status: status(to),
        required_fields: required.iter().map(|field| field.to_string()).collect(),
    }
}

fn find<'a>(state: &'a mut State, id: &str) -> TrackerResult<&'a mut IssueDetail> {
    state
        .issues
        .iter_mut()
        .find(|issue| issue.summary.id == id)
        .ok_or(TrackerError::NotFound {
            service: Service::Jira,
        })
}

fn page<T: Clone>(items: &[T], cursor: Option<&str>) -> Page<T> {
    let start = cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(0);
    let end = items.len().min(start + PAGE_SIZE);
    Page {
        items: items.get(start..end).unwrap_or_default().to_vec(),
        next: (end < items.len()).then(|| end.to_string()),
    }
}

fn dana() -> Person {
    Person {
        id: "dana".to_string(),
        name: "Dana".to_string(),
    }
}

impl IssueTracker for FakeTracker {
    fn viewer(&self) -> TrackerFuture<Account> {
        self.read("viewer".to_string(), |_| {
            Ok(Account {
                id: "me".to_string(),
                name: "Sam".to_string(),
                email: None,
            })
        })
    }

    fn issues(
        &self,
        query: IssueQuery,
        cursor: Option<String>,
    ) -> TrackerFuture<Page<IssueSummary>> {
        let call = format!("issues {:?} {:?} {:?}", query.list, query.container, cursor);
        self.read(call, move |state| {
            let found = state
                .issues
                .iter()
                .filter(|issue| match &query.list {
                    IssueList::Search(text) => issue.summary.title.contains(text.as_str()),
                    _ => true,
                })
                .map(|issue| issue.summary.clone())
                .collect::<Vec<_>>();
            Ok(page(&found, cursor.as_deref()))
        })
    }

    fn containers(&self) -> TrackerFuture<Vec<Container>> {
        self.read("containers".to_string(), |_| {
            Ok(vec![Container {
                id: "ABC".to_string(),
                key: "ABC".to_string(),
                name: "Alpha".to_string(),
            }])
        })
    }

    fn issue(&self, id: String) -> TrackerFuture<IssueDetail> {
        self.read(format!("issue {id}"), move |state| {
            find(state, &id).map(|issue| issue.clone())
        })
    }

    fn comments(&self, id: String, cursor: Option<String>) -> TrackerFuture<Page<Comment>> {
        self.read(format!("comments {id} {cursor:?}"), move |state| {
            let comments = state.comments.get(&id).map_or(&[][..], Vec::as_slice);
            Ok(page(comments, cursor.as_deref()))
        })
    }

    fn add_comment(&self, id: String, body: String) -> TrackerFuture<Comment> {
        self.write(format!("add_comment {id} {body}"), move |state| {
            let comments = state.comments.entry(id).or_default();
            let comment = Comment {
                id: (comments.len() + 1).to_string(),
                author: "Sam".to_string(),
                body,
                created_at: "2026-01-02T03:04:05Z".to_string(),
            };
            comments.push(comment.clone());
            Ok(comment)
        })
    }

    fn transitions(&self, id: String) -> TrackerFuture<Vec<Transition>> {
        self.read(format!("transitions {id}"), |state| {
            Ok(state.transitions.clone())
        })
    }

    fn transition(&self, id: String, transition: String) -> TrackerFuture<()> {
        self.write(format!("transition {id} {transition}"), move |state| {
            let to = state
                .transitions
                .iter()
                .find(|one| one.id == transition)
                .map(|one| one.status.clone());
            let issue = find(state, &id)?;
            if let Some(to) = to {
                issue.summary.status = to;
            }
            Ok(())
        })
    }

    fn find_people(&self, id: String, query: String) -> TrackerFuture<Vec<Person>> {
        self.read(format!("find_people {id} {query}"), |_| Ok(vec![dana()]))
    }

    fn assign(&self, id: String, person: Option<String>) -> TrackerFuture<()> {
        self.write(format!("assign {id} {person:?}"), move |state| {
            find(state, &id)?.summary.assignee = person.map(|id| Person {
                name: id.clone(),
                id,
            });
            Ok(())
        })
    }

    fn set_title(&self, id: String, title: String) -> TrackerFuture<()> {
        self.write(format!("set_title {id} {title}"), move |state| {
            find(state, &id)?.summary.title = title;
            Ok(())
        })
    }

    fn set_description(&self, id: String, description: String) -> TrackerFuture<()> {
        self.write(
            format!("set_description {id} {description}"),
            move |state| {
                let issue = find(state, &id)?;
                issue.description = description.clone();
                issue.editable_description = Some(description);
                Ok(())
            },
        )
    }

    fn issue_types(&self, container: String) -> TrackerFuture<Vec<IssueType>> {
        self.read(format!("issue_types {container}"), |_| {
            Ok(vec![IssueType {
                id: "1".to_string(),
                name: "Task".to_string(),
            }])
        })
    }

    fn create_issue(&self, issue: NewIssue) -> TrackerFuture<CreatedIssue> {
        let call = format!(
            "create_issue {} {:?} {}",
            issue.container, issue.issue_type, issue.title
        );
        self.write(call, move |state| {
            let key = format!("{}-{}", issue.container, state.issues.len() + 100);
            state.issues.push(IssueDetail {
                summary: IssueSummary {
                    id: key.clone(),
                    key: key.clone(),
                    title: issue.title,
                    status: status("To Do"),
                    priority: None,
                    assignee: None,
                    updated_at: "2026-01-02T03:04:05Z".to_string(),
                },
                description: issue.description.clone(),
                editable_description: Some(issue.description),
                labels: Vec::new(),
                parent: None,
                children: Ok(Vec::new()),
                has_more_children: false,
                url: format!("https://acme.atlassian.net/browse/{key}"),
            });
            Ok(CreatedIssue {
                id: key.clone(),
                url: format!("https://acme.atlassian.net/browse/{key}"),
                key,
            })
        })
    }
}
