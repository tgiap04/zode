//! A code host kept in memory, for the tab's tests. It records every call,
//! pages by two, and can be told to fail or hold the next call.

use std::collections::VecDeque;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use parking_lot::Mutex;

use crate::connection::HostKind;
use crate::error::{HostError, HostResult, head_moved};
use crate::host::{CodeHost, HostFuture};
use crate::model::{
    Account, ChangedFile, Check, CheckState, Comment, FileChange, FileDiff, LineComment,
    MergeMethod, MergeOutcome, NewReview, Page, ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery,
    ReviewScope, ReviewState, ReviewSummary,
};
use crate::remote::ProjectPath;

const PAGE_SIZE: usize = 2;

struct State {
    kind: HostKind,
    calls: Vec<String>,
    reviews: Vec<ReviewDetail>,
    comments: Vec<Comment>,
    files: Vec<ChangedFile>,
    default_branch: String,
    read_failures: VecDeque<HostError>,
    write_failures: VecDeque<HostError>,
    held_write: Option<oneshot::Receiver<()>>,
}

#[derive(Clone)]
pub struct FakeHost(Arc<Mutex<State>>);

impl FakeHost {
    pub fn new(kind: HostKind) -> Self {
        Self(Arc::new(Mutex::new(State {
            kind,
            calls: Vec::new(),
            reviews: Vec::new(),
            comments: Vec::new(),
            files: vec![ChangedFile {
                path: "src/main.rs".to_string(),
                previous_path: None,
                change: FileChange::Modified,
                diff: FileDiff::Patch("@@ -1,2 +1,2 @@\n kept\n-before\n+after\n".to_string()),
            }],
            default_branch: "main".to_string(),
            read_failures: VecDeque::new(),
            write_failures: VecDeque::new(),
            held_write: None,
        })))
    }

    pub fn add_review(&self, number: u64, title: &str) {
        self.0.lock().reviews.push(ReviewDetail {
            summary: ReviewSummary {
                number,
                title: title.to_string(),
                author: "Sam".to_string(),
                updated_at: "2026-01-02T03:04:05Z".to_string(),
                source_branch: Some("fix".to_string()),
                target_branch: Some("main".to_string()),
                ..ReviewSummary::default()
            },
            description: "Body".to_string(),
            head: "abc".to_string(),
            web_url: format!("https://git.acme.test/dana/app/pulls/{number}"),
            merge_methods: vec![MergeMethod::MergeCommit, MergeMethod::Squash],
            ..ReviewDetail::default()
        });
    }

    /// Changes a review as if someone else had.
    pub fn edit(&self, number: u64, edit: impl FnOnce(&mut ReviewDetail)) {
        let mut state = self.0.lock();
        if let Some(review) = find(&mut state, number) {
            edit(review);
        }
    }

    pub fn set_files(&self, files: Vec<ChangedFile>) {
        self.0.lock().files = files;
    }

    pub fn calls(&self) -> Vec<String> {
        self.0.lock().calls.clone()
    }

    pub fn fail_next_read(&self, error: HostError) {
        self.0.lock().read_failures.push_back(error);
    }

    pub fn fail_next_write(&self, error: HostError) {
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
        read: impl FnOnce(&mut State) -> HostResult<T>,
    ) -> HostFuture<T> {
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
        write: impl FnOnce(&mut State) -> HostResult<T> + Send + 'static,
    ) -> HostFuture<T> {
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

fn find(state: &mut State, number: u64) -> Option<&mut ReviewDetail> {
    state
        .reviews
        .iter_mut()
        .find(|review| review.summary.number == number)
}

fn found(state: &mut State, number: u64) -> HostResult<&mut ReviewDetail> {
    let service = state.kind.service();
    find(state, number).ok_or(HostError::NotFound { service })
}

fn expect_head(state: &mut State, number: u64, head: &str) -> HostResult<()> {
    let kind = state.kind;
    if found(state, number)?.head != head {
        return Err(head_moved(kind));
    }
    Ok(())
}

impl CodeHost for FakeHost {
    fn viewer(self: Arc<Self>) -> HostFuture<Account> {
        self.read("viewer".to_string(), |_| {
            Ok(Account {
                id: "me".to_string(),
                username: "dana".to_string(),
                name: "Dana".to_string(),
            })
        })
    }

    fn project(self: Arc<Self>, project: ProjectPath) -> HostFuture<ProjectInfo> {
        self.read(format!("project {project}"), |state| {
            Ok(ProjectInfo {
                default_branch: Some(state.default_branch.clone()),
                web_url: "https://git.acme.test/dana/app".to_string(),
            })
        })
    }

    fn reviews(
        self: Arc<Self>,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostFuture<Page<ReviewSummary>> {
        let call = format!(
            "reviews {project} {:?} {:?} {cursor:?}",
            query.state, query.scope
        );
        self.read(call, move |state| {
            let start: usize = cursor
                .and_then(|cursor| cursor.parse().ok())
                .unwrap_or_default();
            let matching: Vec<ReviewSummary> = state
                .reviews
                .iter()
                .map(|review| &review.summary)
                .filter(|review| review.state == query.state)
                .filter(|review| query.scope != ReviewScope::Mine || review.author == "Dana")
                .cloned()
                .collect();
            let end = start + PAGE_SIZE;
            Ok(Page {
                next: (end < matching.len()).then(|| end.to_string()),
                items: matching.into_iter().skip(start).take(PAGE_SIZE).collect(),
            })
        })
    }

    fn review(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<ReviewDetail> {
        self.read(format!("review {project} {number}"), move |state| {
            found(state, number).cloned()
        })
    }

    fn comments(
        self: Arc<Self>,
        _project: ProjectPath,
        number: u64,
        _cursor: Option<String>,
    ) -> HostFuture<Page<Comment>> {
        self.read(format!("comments {number}"), |state| {
            Ok(Page {
                items: state.comments.clone(),
                next: None,
            })
        })
    }

    fn checks(self: Arc<Self>, _project: ProjectPath, number: u64) -> HostFuture<Vec<Check>> {
        self.read(format!("checks {number}"), |_| {
            Ok(vec![Check {
                name: "build".to_string(),
                state: CheckState::Passed,
                url: Some("https://ci.acme.test/1".to_string()),
            }])
        })
    }

    fn files(
        self: Arc<Self>,
        _project: ProjectPath,
        number: u64,
        _cursor: Option<String>,
    ) -> HostFuture<Page<ChangedFile>> {
        self.read(format!("files {number}"), |state| {
            Ok(Page {
                items: state.files.clone(),
                next: None,
            })
        })
    }

    fn file_patch(
        self: Arc<Self>,
        _project: ProjectPath,
        old: Option<String>,
        new: Option<String>,
    ) -> HostFuture<String> {
        self.read(format!("file_patch {old:?} {new:?}"), |_| {
            Ok("@@ -1 +1 @@\n-before\n+after\n".to_string())
        })
    }

    fn open_review(
        self: Arc<Self>,
        _project: ProjectPath,
        _source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostFuture<Option<ReviewLink>> {
        let call = format!("open_review {source_branch} {target_branch}");
        self.read(call, move |state| {
            Ok(state
                .reviews
                .iter()
                .find(|review| {
                    review.summary.state == ReviewState::Open
                        && review.summary.source_branch.as_ref() == Some(&source_branch)
                        && review.summary.target_branch.as_ref() == Some(&target_branch)
                })
                .map(|review| ReviewLink {
                    number: review.summary.number,
                    url: review.web_url.clone(),
                    already_open: true,
                }))
        })
    }

    fn create_review(
        self: Arc<Self>,
        project: ProjectPath,
        review: NewReview,
    ) -> HostFuture<ReviewLink> {
        let call = format!(
            "create_review {project} {} {} {}",
            review.source_branch, review.target_branch, review.title
        );
        self.write(call, move |state| {
            let number = state.reviews.len() as u64 + 1;
            let url = format!("https://git.acme.test/dana/app/pulls/{number}");
            state.reviews.push(ReviewDetail {
                summary: ReviewSummary {
                    number,
                    title: review.title,
                    source_branch: Some(review.source_branch),
                    target_branch: Some(review.target_branch),
                    draft: review.draft,
                    author: "Dana".to_string(),
                    ..ReviewSummary::default()
                },
                description: review.description,
                web_url: url.clone(),
                ..ReviewDetail::default()
            });
            Ok(ReviewLink {
                number,
                url,
                already_open: false,
            })
        })
    }

    fn add_comment(
        self: Arc<Self>,
        _project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostFuture<Comment> {
        self.write(format!("add_comment {number} {body}"), move |state| {
            let comment = Comment {
                id: state.comments.len().to_string(),
                author: "Dana".to_string(),
                body,
                created_at: "2026-01-02T03:04:05Z".to_string(),
                place: None,
            };
            state.comments.push(comment.clone());
            Ok(comment)
        })
    }

    fn add_line_comment(
        self: Arc<Self>,
        _project: ProjectPath,
        number: u64,
        head: String,
        comment: LineComment,
    ) -> HostFuture<()> {
        let call = format!(
            "add_line_comment {number} {head} {} {:?} {:?} {}",
            comment.path, comment.old_line, comment.new_line, comment.body
        );
        self.write(call, move |state| expect_head(state, number, &head))
    }

    fn approve(
        self: Arc<Self>,
        _project: ProjectPath,
        number: u64,
        head: String,
    ) -> HostFuture<()> {
        self.write(format!("approve {number} {head}"), move |state| {
            expect_head(state, number, &head)?;
            found(state, number)?.approved_by_me = true;
            Ok(())
        })
    }

    fn unapprove(self: Arc<Self>, _project: ProjectPath, number: u64) -> HostFuture<()> {
        self.write(format!("unapprove {number}"), move |state| {
            found(state, number)?.approved_by_me = false;
            Ok(())
        })
    }

    fn merge(
        self: Arc<Self>,
        _project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostFuture<MergeOutcome> {
        let call = format!("merge {number} {method:?} {head}");
        self.write(call, move |state| {
            expect_head(state, number, &head)?;
            let review = found(state, number)?;
            review.summary.state = ReviewState::Merged;
            review.merge_methods.clear();
            Ok(MergeOutcome::Merged)
        })
    }

    fn close(self: Arc<Self>, _project: ProjectPath, number: u64) -> HostFuture<()> {
        self.write(format!("close {number}"), move |state| {
            let review = found(state, number)?;
            review.summary.state = ReviewState::Closed;
            review.merge_methods.clear();
            Ok(())
        })
    }
}
