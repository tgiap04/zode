//! GitLab's REST API v4, on gitlab.com or an own server, with a personal
//! access token.

use std::sync::{Arc, OnceLock};

use futures::FutureExt as _;
use gpui::BackgroundExecutor;
use http_client::{HttpClient, Method};
use issue_trackers::{Secret, header};
use serde_json::{Value, json};
use url::Url;

use crate::api::{Api, Credential, MAX_PAGES, PAGE_SIZE, optional, text};
use crate::connection::Connection;
use crate::error::{HostError, HostResult, head_moved, invalid};
use crate::host::{CodeHost, HostFuture};
use crate::model::{
    Account, ChangedFile, Check, CheckState, Comment, FileChange, FileDiff, LineComment,
    MergeMethod, MergeOutcome, NewReview, Page, ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery,
    ReviewScope, ReviewState, ReviewSummary, Reviewer, Verdict,
};
use crate::remote::ProjectPath;

struct GitLab {
    api: Api,
    viewer: OnceLock<Account>,
}

pub(crate) fn host(
    connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> HostResult<Arc<dyn CodeHost>> {
    let credential = Credential {
        authorization: format!("Bearer {}", secret.expose()),
        encoded: None,
    };
    let api = Api::new(
        connection,
        &secret,
        credential,
        &["api", "v4"],
        None,
        http_client,
        executor,
    )?;
    Ok(Arc::new(GitLab {
        api,
        viewer: OnceLock::new(),
    }))
}

fn state_of(state: &Value) -> ReviewState {
    match state.as_str() {
        Some("merged") => ReviewState::Merged,
        Some("closed") => ReviewState::Closed,
        // "locked" is the moment a merge request is being merged.
        _ => ReviewState::Open,
    }
}

fn person(user: &Value) -> String {
    optional(&user["name"]).unwrap_or_else(|| text(&user["username"]))
}

/// The next page GitLab names, empty on the last one.
fn next_page(headers: &http_client::http::HeaderMap) -> Option<String> {
    header(headers, "x-next-page")
        .filter(|page| !page.is_empty())
        .map(str::to_string)
}

fn check_state(status: &str) -> CheckState {
    match status {
        "success" => CheckState::Passed,
        "failed" | "canceled" => CheckState::Failed,
        "skipped" | "manual" => CheckState::Skipped,
        _ => CheckState::Running,
    }
}

fn job_check(job: &Value) -> Check {
    let mut state = check_state(&text(&job["status"]));
    let mut name = text(&job["name"]);
    if state == CheckState::Failed && job["allow_failure"] == json!(true) {
        state = CheckState::Skipped;
        name = format!("{name} (allowed to fail)");
    }
    Check {
        name,
        state,
        url: optional(&job["target_url"]).or_else(|| optional(&job["web_url"])),
    }
}

fn changed_file(file: &Value) -> ChangedFile {
    let path = text(&file["new_path"]);
    let previous = text(&file["old_path"]);
    let flag = |name: &str| file[name] == json!(true);
    let change = if flag("new_file") {
        FileChange::Added
    } else if flag("deleted_file") {
        FileChange::Removed
    } else if flag("renamed_file") {
        FileChange::Renamed
    } else {
        FileChange::Modified
    };
    let patch = text(&file["diff"]);
    let diff = if flag("too_large") || flag("collapsed") && patch.is_empty() {
        FileDiff::TooLarge
    } else if patch.starts_with("Binary files") {
        FileDiff::Binary
    } else if patch.is_empty() {
        FileDiff::NoText
    } else {
        FileDiff::Patch(patch)
    };
    ChangedFile {
        previous_path: (previous != path && !previous.is_empty()).then_some(previous),
        path,
        change,
        diff,
    }
}

/// How a merge request can be merged. The way commits reach the branch is the
/// project's setting; only squashing is chosen per merge.
fn merge_methods(squash_option: &str) -> Vec<MergeMethod> {
    match squash_option {
        "never" => vec![MergeMethod::Project],
        "always" => vec![MergeMethod::Squash],
        "default_on" => vec![MergeMethod::Squash, MergeMethod::Project],
        _ => vec![MergeMethod::Project, MergeMethod::Squash],
    }
}

fn blocker(merge_request: &Value) -> Option<String> {
    if merge_request["has_conflicts"] == json!(true) {
        return Some("It has conflicts.".to_string());
    }
    match merge_request["detailed_merge_status"].as_str()? {
        "mergeable" | "unchecked" | "checking" | "preparing" | "not_open" => None,
        status => Some(format!("GitLab says: {}.", status.replace('_', " "))),
    }
}

impl GitLab {
    /// A project is named by its whole path, which the url crate encodes into
    /// one segment.
    fn url(&self, project: &ProjectPath, rest: &[&str], query: &[(&str, &str)]) -> HostResult<Url> {
        let project = project.to_string();
        let mut segments = vec!["projects", project.as_str()];
        segments.extend(rest);
        self.api.url(&segments, query)
    }

    async fn me(&self) -> HostResult<Account> {
        if let Some(viewer) = self.viewer.get() {
            return Ok(viewer.clone());
        }
        let user = self.api.get(self.api.url(&["user"], &[])?).await?;
        let viewer = Account {
            id: self.api.number(&user["id"])?.to_string(),
            username: text(&user["username"]),
            name: person(&user),
        };
        Ok(self.viewer.get_or_init(|| viewer).clone())
    }

    /// The pages of a list, and whether there are more than are read.
    async fn every_page(&self, mut url: Url) -> HostResult<(Vec<Value>, bool)> {
        let mut found = Vec::new();
        url.query_pairs_mut().append_pair("page", "1");
        for _ in 0..MAX_PAGES {
            let (items, headers) = self.api.get_page(url.clone()).await?;
            found.extend(self.api.items(&items)?.iter().cloned());
            let Some(next) = next_page(&headers) else {
                return Ok((found, false));
            };
            let kept: Vec<(String, String)> = url
                .query_pairs()
                .filter(|(name, _)| name != "page")
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(kept)
                .append_pair("page", &next);
        }
        Ok((found, true))
    }

    async fn merge_request(&self, project: &ProjectPath, number: u64) -> HostResult<Value> {
        let url = self.url(project, &["merge_requests", &number.to_string()], &[])?;
        self.api.get(url).await
    }

    fn summary(&self, merge_request: &Value) -> HostResult<ReviewSummary> {
        Ok(ReviewSummary {
            number: self.api.number(&merge_request["iid"])?,
            title: text(&merge_request["title"]),
            state: state_of(&merge_request["state"]),
            draft: merge_request["draft"] == json!(true),
            author: person(&merge_request["author"]),
            updated_at: text(&merge_request["updated_at"]),
            source_branch: optional(&merge_request["source_branch"]),
            target_branch: optional(&merge_request["target_branch"]),
        })
    }

    async fn reviews(
        &self,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostResult<Page<ReviewSummary>> {
        let state = match query.state {
            ReviewState::Open => "opened",
            ReviewState::Merged => "merged",
            ReviewState::Closed => "closed",
        };
        let size = PAGE_SIZE.to_string();
        let page = cursor.as_deref().unwrap_or("1");
        let mut parameters = vec![
            ("state", state),
            ("order_by", "updated_at"),
            ("per_page", size.as_str()),
            ("page", page),
        ];
        let username;
        match query.scope {
            ReviewScope::All => {}
            ReviewScope::Mine => parameters.push(("scope", "created_by_me")),
            ReviewScope::ToReview => {
                username = self.me().await?.username;
                parameters.push(("reviewer_username", &username));
            }
        }
        let url = self.url(&project, &["merge_requests"], &parameters)?;
        let (found, headers) = self.api.get_page(url).await?;
        Ok(Page {
            items: self
                .api
                .items(&found)?
                .iter()
                .map(|one| self.summary(one))
                .collect::<HostResult<_>>()?,
            next: next_page(&headers),
        })
    }

    async fn review(&self, project: ProjectPath, number: u64) -> HostResult<ReviewDetail> {
        let number_text = number.to_string();
        let merge_request = self.merge_request(&project, number).await?;
        let approvals_url = self.url(
            &project,
            &["merge_requests", &number_text, "approvals"],
            &[],
        )?;
        let project_url = self.url(&project, &[], &[])?;
        let (approvals, settings, viewer) = futures::join!(
            self.api.get(approvals_url),
            self.api.get(project_url),
            self.me(),
        );
        // Some servers give approvals to paid tiers only.
        let approvals = match approvals {
            Ok(approvals) => approvals,
            Err(HostError::NotFound { .. } | HostError::Forbidden { .. }) => Value::Null,
            Err(error) => return Err(error),
        };
        let settings = settings?;
        let viewer = viewer?;

        let approved: Vec<&Value> = approvals["approved_by"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| &entry["user"])
            .collect();
        let has_approved = |user: &Value| approved.iter().any(|one| one["id"] == user["id"]);
        let asked: Vec<&Value> = merge_request["reviewers"]
            .as_array()
            .into_iter()
            .flatten()
            .collect();
        let mut reviewers: Vec<Reviewer> = asked
            .iter()
            .map(|user| Reviewer {
                name: person(user),
                verdict: if has_approved(user) {
                    Verdict::Approved
                } else {
                    Verdict::Waiting
                },
            })
            .collect();
        reviewers.extend(
            approved
                .iter()
                .filter(|user| !asked.iter().any(|one| one["id"] == user["id"]))
                .map(|user| Reviewer {
                    name: person(user),
                    verdict: Verdict::Approved,
                }),
        );
        let required = approvals["approvals_required"].as_u64().unwrap_or(0);
        let count = match (approved.len(), required) {
            (0, 0) => None,
            (count, 0) => Some(format!("Approvals: {count}")),
            (count, required) => Some(format!("{count} of {required} required approvals")),
        };
        let summary = self.summary(&merge_request)?;
        let can_merge = summary.state == ReviewState::Open
            && merge_request["user"]["can_merge"] != json!(false);
        Ok(ReviewDetail {
            approved_by_me: approved.iter().any(|one| {
                one["id"]
                    .as_u64()
                    .is_some_and(|id| id.to_string() == viewer.id)
            }),
            approvals: count,
            blocker: (summary.state == ReviewState::Open)
                .then(|| blocker(&merge_request))
                .flatten(),
            merge_methods: if can_merge {
                merge_methods(&text(&settings["squash_option"]))
            } else {
                Vec::new()
            },
            description: text(&merge_request["description"]),
            head: text(&merge_request["sha"]),
            web_url: text(&merge_request["web_url"]),
            reviewers,
            summary,
        })
    }

    fn comment(&self, note: &Value) -> HostResult<Comment> {
        let position = &note["position"];
        let place = optional(&position["new_path"])
            .or_else(|| optional(&position["old_path"]))
            .map(|path| {
                match position["new_line"]
                    .as_u64()
                    .or_else(|| position["old_line"].as_u64())
                {
                    Some(line) => format!("{path}:{line}"),
                    None => path,
                }
            });
        Ok(Comment {
            id: self.api.number(&note["id"])?.to_string(),
            author: person(&note["author"]),
            body: text(&note["body"]),
            created_at: text(&note["created_at"]),
            place,
        })
    }

    async fn comments(
        &self,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostResult<Page<Comment>> {
        let size = PAGE_SIZE.to_string();
        let url = self.url(
            &project,
            &["merge_requests", &number.to_string(), "notes"],
            &[
                ("sort", "asc"),
                ("order_by", "created_at"),
                ("per_page", &size),
                ("page", cursor.as_deref().unwrap_or("1")),
            ],
        )?;
        let (notes, headers) = self.api.get_page(url).await?;
        Ok(Page {
            items: self
                .api
                .items(&notes)?
                .iter()
                .filter(|note| note["system"] != json!(true))
                .map(|note| self.comment(note))
                .collect::<HostResult<_>>()?,
            next: next_page(&headers),
        })
    }

    /// The pipeline, then what reported on the head commit; the pipeline's
    /// own jobs when the commit has no statuses that can be read.
    async fn checks(&self, project: ProjectPath, number: u64) -> HostResult<Vec<Check>> {
        let merge_request = self.merge_request(&project, number).await?;
        let pipeline = &merge_request["head_pipeline"];
        let mut checks = Vec::new();
        let mut has_more = false;
        if let Some(id) = pipeline["id"].as_u64() {
            checks.push(Check {
                name: format!("Pipeline #{id}"),
                state: check_state(&text(&pipeline["status"])),
                url: optional(&pipeline["web_url"]),
            });
        }
        // A fork's statuses are on the fork, which may be private.
        let source = merge_request["source_project_id"].as_u64();
        let head = optional(&merge_request["sha"]);
        if let (Some(source), Some(head)) = (source, head) {
            let url = self.api.url(
                &[
                    "projects",
                    &source.to_string(),
                    "repository",
                    "commits",
                    &head,
                    "statuses",
                ],
                &[("per_page", "100")],
            )?;
            match self.every_page(url).await {
                Ok((statuses, more)) => {
                    checks.extend(statuses.iter().map(job_check));
                    has_more = more;
                }
                Err(HostError::NotFound { .. } | HostError::Forbidden { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        if checks.len() == 1
            && let (Some(id), Some(of)) = (pipeline["id"].as_u64(), pipeline["project_id"].as_u64())
        {
            let url = self.api.url(
                &[
                    "projects",
                    &of.to_string(),
                    "pipelines",
                    &id.to_string(),
                    "jobs",
                ],
                &[("per_page", "100")],
            )?;
            let (jobs, more) = self.every_page(url).await?;
            checks.extend(jobs.iter().map(job_check));
            has_more = more;
        }
        if has_more {
            checks.insert(0, Check::more_on_the_host());
        }
        Ok(checks)
    }

    async fn files(
        &self,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostResult<Page<ChangedFile>> {
        let size = PAGE_SIZE.to_string();
        let url = self.url(
            &project,
            &["merge_requests", &number.to_string(), "diffs"],
            &[
                ("per_page", &size),
                ("page", cursor.as_deref().unwrap_or("1")),
            ],
        )?;
        let (files, headers) = self.api.get_page(url).await?;
        Ok(Page {
            items: self.api.items(&files)?.iter().map(changed_file).collect(),
            next: next_page(&headers),
        })
    }

    async fn project_id(&self, project: &ProjectPath) -> HostResult<u64> {
        let found = self.api.get(self.url(project, &[], &[])?).await?;
        self.api.number(&found["id"])
    }

    fn link(&self, merge_request: &Value, already_open: bool) -> HostResult<ReviewLink> {
        Ok(ReviewLink {
            number: self.api.number(&merge_request["iid"])?,
            url: text(&merge_request["web_url"]),
            already_open,
        })
    }

    async fn open_review(
        &self,
        project: ProjectPath,
        source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostResult<Option<ReviewLink>> {
        let source = match &source_project {
            Some(source) => Some(self.project_id(source).await?),
            None => None,
        };
        let url = self.url(
            &project,
            &["merge_requests"],
            &[
                ("state", "opened"),
                ("source_branch", &source_branch),
                ("target_branch", &target_branch),
            ],
        )?;
        let found = self.api.get(url).await?;
        // A fork can have a branch of the same name.
        self.api
            .items(&found)?
            .iter()
            .find(|one| match source {
                Some(source) => one["source_project_id"].as_u64() == Some(source),
                None => one["source_project_id"] == one["target_project_id"],
            })
            .map(|one| self.link(one, true))
            .transpose()
    }

    async fn create_review(
        &self,
        project: ProjectPath,
        review: NewReview,
    ) -> HostResult<ReviewLink> {
        let title = if review.draft {
            format!("Draft: {}", review.title)
        } else {
            review.title
        };
        let mut body = json!({
            "title": title,
            "description": review.description,
            "source_branch": review.source_branch,
            "target_branch": review.target_branch,
        });
        // A merge request is made where its branch is.
        let made_in = match &review.source_project {
            Some(source) => {
                body["target_project_id"] = json!(self.project_id(&project).await?);
                source.clone()
            }
            None => project,
        };
        let url = self.url(&made_in, &["merge_requests"], &[])?;
        let made = self.api.write(Method::POST, url, Some(body)).await?;
        self.link(&made, false)
    }

    async fn add_comment(
        &self,
        project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostResult<Comment> {
        let url = self.url(
            &project,
            &["merge_requests", &number.to_string(), "notes"],
            &[],
        )?;
        let note = self
            .api
            .write(Method::POST, url, Some(json!({ "body": body })))
            .await?;
        self.comment(&note)
    }

    async fn add_line_comment(
        &self,
        project: ProjectPath,
        number: u64,
        head: String,
        comment: LineComment,
    ) -> HostResult<()> {
        let merge_request = self.merge_request(&project, number).await?;
        let refs = &merge_request["diff_refs"];
        if refs["head_sha"].as_str() != Some(head.as_str()) {
            return Err(head_moved(self.api.kind));
        }
        let previous = comment.previous_path.as_ref().unwrap_or(&comment.path);
        let mut position = json!({
            "position_type": "text",
            "base_sha": refs["base_sha"],
            "start_sha": refs["start_sha"],
            "head_sha": refs["head_sha"],
            "old_path": previous,
            "new_path": comment.path,
        });
        // GitLab places a comment by the numbers the line has: both for a
        // line left as it was.
        if let Some(line) = comment.old_line {
            position["old_line"] = json!(line);
        }
        if let Some(line) = comment.new_line {
            position["new_line"] = json!(line);
        }
        let url = self.url(
            &project,
            &["merge_requests", &number.to_string(), "discussions"],
            &[],
        )?;
        let body = json!({ "body": comment.body, "position": position });
        self.api.write(Method::POST, url, Some(body)).await?;
        Ok(())
    }

    /// GitLab answers 401 to an account that may not approve, with a token
    /// that reads fine.
    fn not_allowed(&self, error: HostError) -> HostError {
        match error {
            HostError::SecretRejected { .. } => self
                .api
                .transport
                .rejected("this account is not allowed to do that, or has already done it"),
            error => error,
        }
    }

    async fn approval(
        &self,
        project: ProjectPath,
        number: u64,
        action: &str,
        body: Option<Value>,
    ) -> HostResult<()> {
        let url = self.url(
            &project,
            &["merge_requests", &number.to_string(), action],
            &[],
        )?;
        match self.api.write(Method::POST, url, body).await {
            Ok(_) => Ok(()),
            // The status GitLab gives a `sha` that is no longer the head.
            Err(HostError::Rejected { message, .. }) if message.contains("SHA") => {
                Err(head_moved(self.api.kind))
            }
            Err(error) => Err(self.not_allowed(error)),
        }
    }

    async fn merge(
        &self,
        project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostResult<MergeOutcome> {
        if head.is_empty() {
            return Err(invalid(
                "GitLab named no head commit, so nothing was merged.",
            ));
        }
        let url = self.url(
            &project,
            &["merge_requests", &number.to_string(), "merge"],
            &[],
        )?;
        let body = json!({ "sha": head, "squash": method == MergeMethod::Squash });
        match self.api.write(Method::PUT, url, Some(body)).await {
            Ok(merged) if merged["state"] == json!("merged") => Ok(MergeOutcome::Merged),
            Ok(_) => Ok(MergeOutcome::Started),
            Err(HostError::Rejected { message, .. }) if message.contains("SHA") => {
                Err(head_moved(self.api.kind))
            }
            Err(error) => Err(self.not_allowed(error)),
        }
    }

    async fn close(&self, project: ProjectPath, number: u64) -> HostResult<()> {
        let url = self.url(&project, &["merge_requests", &number.to_string()], &[])?;
        let body = json!({ "state_event": "close" });
        self.api.write(Method::PUT, url, Some(body)).await?;
        Ok(())
    }
}

impl CodeHost for GitLab {
    fn viewer(self: Arc<Self>) -> HostFuture<Account> {
        async move { self.me().await }.boxed()
    }

    fn project(self: Arc<Self>, project: ProjectPath) -> HostFuture<ProjectInfo> {
        async move {
            let found = self.api.get(self.url(&project, &[], &[])?).await?;
            Ok(ProjectInfo {
                default_branch: optional(&found["default_branch"]),
                web_url: text(&found["web_url"]),
            })
        }
        .boxed()
    }

    fn reviews(
        self: Arc<Self>,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostFuture<Page<ReviewSummary>> {
        async move { GitLab::reviews(&self, project, query, cursor).await }.boxed()
    }

    fn review(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<ReviewDetail> {
        async move { GitLab::review(&self, project, number).await }.boxed()
    }

    fn comments(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostFuture<Page<Comment>> {
        async move { GitLab::comments(&self, project, number, cursor).await }.boxed()
    }

    fn checks(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<Vec<Check>> {
        async move { GitLab::checks(&self, project, number).await }.boxed()
    }

    fn files(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostFuture<Page<ChangedFile>> {
        async move { GitLab::files(&self, project, number, cursor).await }.boxed()
    }

    fn open_review(
        self: Arc<Self>,
        project: ProjectPath,
        source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostFuture<Option<ReviewLink>> {
        async move {
            GitLab::open_review(&self, project, source_project, source_branch, target_branch).await
        }
        .boxed()
    }

    fn create_review(
        self: Arc<Self>,
        project: ProjectPath,
        review: NewReview,
    ) -> HostFuture<ReviewLink> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { GitLab::create_review(&self, project, review).await })
            .boxed()
    }

    fn add_comment(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostFuture<Comment> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { GitLab::add_comment(&self, project, number, body).await })
            .boxed()
    }

    fn add_line_comment(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        head: String,
        comment: LineComment,
    ) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(
                async move { GitLab::add_line_comment(&self, project, number, head, comment).await },
            )
            .boxed()
    }

    fn approve(self: Arc<Self>, project: ProjectPath, number: u64, head: String) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move {
                if head.is_empty() {
                    return Err(invalid(
                        "GitLab named no head commit, so nothing was approved.",
                    ));
                }
                self.approval(project, number, "approve", Some(json!({ "sha": head })))
                    .await
            })
            .boxed()
    }

    fn unapprove(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { self.approval(project, number, "unapprove", None).await })
            .boxed()
    }

    fn merge(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostFuture<MergeOutcome> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { GitLab::merge(&self, project, number, method, head).await })
            .boxed()
    }

    fn close(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { GitLab::close(&self, project, number).await })
            .boxed()
    }
}
