//! Bitbucket Cloud's REST API 2.0, with an account's email and API token.

use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use futures::FutureExt as _;
use gpui::BackgroundExecutor;
use http_client::{HttpClient, Method};
use issue_trackers::{Access, Secret};
use serde_json::{Value, json};
use url::Url;

use crate::api::{Api, Credential, MAX_PAGES, PAGE_SIZE, optional, text};
use crate::connection::Connection;
use crate::error::{HostResult, head_moved, invalid};
use crate::host::{CodeHost, HostFuture};
use crate::model::{
    Account, ChangedFile, Check, CheckState, Comment, MergeMethod, MergeOutcome, NewReview, Page,
    ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery, ReviewScope, ReviewState, ReviewSummary,
    Reviewer, Verdict,
};
use crate::remote::ProjectPath;
use crate::unified_diff::split_diff;

struct Bitbucket {
    api: Api,
    viewer: OnceLock<Account>,
}

pub(crate) fn host(
    connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> HostResult<Arc<dyn CodeHost>> {
    let email = connection
        .email
        .as_deref()
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .ok_or_else(|| invalid("Bitbucket needs the email of the account."))?;
    let basic =
        base64::engine::general_purpose::STANDARD.encode(format!("{email}:{}", secret.expose()));
    let credential = Credential {
        authorization: format!("Basic {basic}"),
        encoded: Some(basic),
    };
    let api = Api::new(
        connection,
        &secret,
        credential,
        &["2.0"],
        None,
        http_client,
        executor,
    )?;
    Ok(Arc::new(Bitbucket {
        api,
        viewer: OnceLock::new(),
    }))
}

fn state_of(state: &Value) -> ReviewState {
    match state.as_str() {
        Some("MERGED") => ReviewState::Merged,
        Some("DECLINED" | "SUPERSEDED") => ReviewState::Closed,
        _ => ReviewState::Open,
    }
}

fn person(user: &Value) -> String {
    optional(&user["display_name"]).unwrap_or_else(|| text(&user["nickname"]))
}

fn strategy(method: MergeMethod) -> Option<&'static str> {
    match method {
        MergeMethod::MergeCommit => Some("merge_commit"),
        MergeMethod::Squash => Some("squash"),
        MergeMethod::FastForward => Some("fast_forward"),
        MergeMethod::Project | MergeMethod::Rebase | MergeMethod::RebaseMerge => None,
    }
}

/// The ways a branch allows, its default first.
fn merge_methods(branch: &Value) -> Vec<MergeMethod> {
    let all = [
        MergeMethod::MergeCommit,
        MergeMethod::Squash,
        MergeMethod::FastForward,
    ];
    let allowed = branch["merge_strategies"].as_array();
    let mut methods: Vec<MergeMethod> = all
        .into_iter()
        .filter(|method| {
            allowed
                .is_none_or(|allowed| allowed.iter().any(|one| one.as_str() == strategy(*method)))
        })
        .collect();
    let preferred = branch["default_merge_strategy"].as_str();
    methods.sort_by_key(|method| strategy(*method) != preferred);
    methods
}

/// Text inside the quotes of a query.
fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

impl Bitbucket {
    fn url(&self, project: &ProjectPath, rest: &[&str], query: &[(&str, &str)]) -> HostResult<Url> {
        let mut segments = vec!["repositories"];
        segments.extend(project.segments());
        segments.extend(rest);
        self.api.url(&segments, query)
    }

    fn pull_request_url(
        &self,
        project: &ProjectPath,
        number: u64,
        rest: &[&str],
    ) -> HostResult<Url> {
        let number = number.to_string();
        let mut segments = vec!["pullrequests", number.as_str()];
        segments.extend(rest);
        self.url(project, &segments, &[])
    }

    /// The address of the next page Bitbucket sent. It is asked only when it
    /// is on the same server, so the secret cannot be led elsewhere.
    fn page_url(&self, next: &str) -> HostResult<Url> {
        Url::parse(next)
            .ok()
            .filter(|url| url.origin() == self.api.base().origin())
            .ok_or_else(|| {
                self.api
                    .transport
                    .unexpected("the address of the next page is not Bitbucket's")
            })
    }

    async fn page(&self, url: Url) -> HostResult<(Vec<Value>, Option<String>)> {
        let mut page = self.api.get(url).await?;
        let next = optional(&page["next"]);
        match page["values"].take() {
            Value::Array(values) => Ok((values, next)),
            _ => Err(self.api.transport.unexpected("a list was expected")),
        }
    }

    async fn me(&self) -> HostResult<Account> {
        if let Some(viewer) = self.viewer.get() {
            return Ok(viewer.clone());
        }
        let user = self.api.get(self.api.url(&["user"], &[])?).await?;
        let viewer = Account {
            id: optional(&user["uuid"])
                .ok_or_else(|| self.api.transport.unexpected("the account has no id"))?,
            username: text(&user["nickname"]),
            name: person(&user),
        };
        Ok(self.viewer.get_or_init(|| viewer).clone())
    }

    async fn pull_request(&self, project: &ProjectPath, number: u64) -> HostResult<Value> {
        self.api
            .get(self.pull_request_url(project, number, &[])?)
            .await
    }

    fn summary(&self, pull_request: &Value) -> HostResult<ReviewSummary> {
        Ok(ReviewSummary {
            number: self.api.number(&pull_request["id"])?,
            title: text(&pull_request["title"]),
            state: state_of(&pull_request["state"]),
            draft: pull_request["draft"] == json!(true),
            author: person(&pull_request["author"]),
            updated_at: text(&pull_request["updated_on"]),
            source_branch: optional(&pull_request["source"]["branch"]["name"]),
            target_branch: optional(&pull_request["destination"]["branch"]["name"]),
        })
    }

    async fn reviews(
        &self,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostResult<Page<ReviewSummary>> {
        let url = match cursor {
            Some(next) => self.page_url(&next)?,
            None => {
                let states: &[&str] = match query.state {
                    ReviewState::Open => &["OPEN"],
                    ReviewState::Merged => &["MERGED"],
                    ReviewState::Closed => &["DECLINED", "SUPERSEDED"],
                };
                let size = PAGE_SIZE.to_string();
                let mut parameters: Vec<(&str, &str)> =
                    states.iter().map(|state| ("state", *state)).collect();
                parameters.push(("pagelen", &size));
                parameters.push(("sort", "-updated_on"));
                let filter = match query.scope {
                    ReviewScope::All => None,
                    ReviewScope::Mine => Some("author.uuid"),
                    ReviewScope::ToReview => Some("reviewers.uuid"),
                };
                let search;
                if let Some(field) = filter {
                    search = format!("{field}=\"{}\"", quoted(&self.me().await?.id));
                    parameters.push(("q", &search));
                }
                self.url(&project, &["pullrequests"], &parameters)?
            }
        };
        let (values, next) = self.page(url).await?;
        Ok(Page {
            items: values
                .iter()
                .map(|one| self.summary(one))
                .collect::<HostResult<_>>()?,
            next,
        })
    }

    async fn review(&self, project: ProjectPath, number: u64) -> HostResult<ReviewDetail> {
        let pull_request = self.pull_request(&project, number).await?;
        let summary = self.summary(&pull_request)?;
        let branch_url = summary
            .target_branch
            .as_deref()
            .filter(|_| summary.state == ReviewState::Open)
            .map(|branch| self.url(&project, &["refs", "branches", branch], &[]))
            .transpose()?;
        let branch = async {
            match branch_url {
                Some(url) => Some(self.api.get(url).await),
                None => None,
            }
        };
        let (branch, viewer) = futures::join!(branch, self.me());
        let viewer = viewer?;
        // A branch that cannot be read leaves every way on offer; Bitbucket
        // refuses one it does not allow.
        let merge_methods = branch
            .map(|branch| merge_methods(&branch.unwrap_or(Value::Null)))
            .unwrap_or_default();

        let participants: Vec<&Value> = pull_request["participants"]
            .as_array()
            .into_iter()
            .flatten()
            .collect();
        let verdict = |participant: &Value| {
            if participant["approved"] == json!(true) {
                Some(Verdict::Approved)
            } else if participant["state"] == json!("changes_requested") {
                Some(Verdict::ChangesRequested)
            } else {
                (participant["role"] == json!("REVIEWER")).then_some(Verdict::Waiting)
            }
        };
        let approvals = participants
            .iter()
            .filter(|one| one["approved"] == json!(true))
            .count();
        Ok(ReviewDetail {
            approved_by_me: participants.iter().any(|one| {
                one["approved"] == json!(true) && one["user"]["uuid"] == json!(viewer.id)
            }),
            approvals: (approvals > 0).then(|| format!("Approvals: {approvals}")),
            reviewers: participants
                .iter()
                .filter_map(|one| {
                    Some(Reviewer {
                        verdict: verdict(one)?,
                        name: person(&one["user"]),
                    })
                })
                .collect(),
            blocker: (summary.draft && summary.state == ReviewState::Open)
                .then(|| "It is a draft.".to_string()),
            merge_methods,
            description: text(&pull_request["description"]),
            head: text(&pull_request["source"]["commit"]["hash"]),
            web_url: text(&pull_request["links"]["html"]["href"]),
            summary,
        })
    }

    fn comment(&self, comment: &Value) -> HostResult<Comment> {
        let inline = &comment["inline"];
        let place = optional(&inline["path"]).map(|path| {
            match inline["to"].as_u64().or_else(|| inline["from"].as_u64()) {
                Some(line) => format!("{path}:{line}"),
                None => path,
            }
        });
        Ok(Comment {
            id: self.api.number(&comment["id"])?.to_string(),
            author: person(&comment["user"]),
            body: text(&comment["content"]["raw"]),
            created_at: text(&comment["created_on"]),
            place,
        })
    }

    async fn comments(
        &self,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostResult<Page<Comment>> {
        let url = match cursor {
            Some(next) => self.page_url(&next)?,
            None => {
                let mut url = self.pull_request_url(&project, number, &["comments"])?;
                url.query_pairs_mut()
                    .append_pair("pagelen", &PAGE_SIZE.to_string())
                    .append_pair("sort", "created_on");
                url
            }
        };
        let (values, next) = self.page(url).await?;
        Ok(Page {
            items: values
                .iter()
                .filter(|one| one["deleted"] != json!(true))
                .map(|one| self.comment(one))
                .collect::<HostResult<_>>()?,
            next,
        })
    }

    async fn checks(&self, project: ProjectPath, number: u64) -> HostResult<Vec<Check>> {
        let mut url = self.pull_request_url(&project, number, &["statuses"])?;
        url.query_pairs_mut().append_pair("pagelen", "100");
        let mut checks = Vec::new();
        let mut has_more = false;
        for _ in 0..MAX_PAGES {
            let (values, next) = self.page(url).await?;
            checks.extend(values.iter().map(|status| Check {
                name: optional(&status["name"]).unwrap_or_else(|| text(&status["key"])),
                state: match status["state"].as_str() {
                    Some("SUCCESSFUL") => CheckState::Passed,
                    Some("FAILED") => CheckState::Failed,
                    Some("STOPPED") => CheckState::Skipped,
                    _ => CheckState::Running,
                },
                url: optional(&status["url"]),
            }));
            has_more = next.is_some();
            match next {
                Some(next) => url = self.page_url(&next)?,
                None => break,
            }
        }
        if has_more {
            checks.insert(0, Check::more_on_the_host());
        }
        Ok(checks)
    }

    /// Bitbucket answers the diff of a pull request with a redirect to the
    /// diff of its two commits.
    async fn files(&self, project: ProjectPath, number: u64) -> HostResult<Page<ChangedFile>> {
        let url = self.pull_request_url(&project, number, &["diff"])?;
        let answer = self.api.transport.read_through_own_redirect(&url).await?;
        let diff = self.api.check(Access::Read, answer)?.body;
        Ok(Page {
            items: split_diff(&diff),
            next: None,
        })
    }

    fn link(&self, pull_request: &Value, already_open: bool) -> HostResult<ReviewLink> {
        Ok(ReviewLink {
            number: self.api.number(&pull_request["id"])?,
            url: text(&pull_request["links"]["html"]["href"]),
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
        let search = format!(
            "source.branch.name=\"{}\" AND destination.branch.name=\"{}\" AND state=\"OPEN\"",
            quoted(&source_branch),
            quoted(&target_branch)
        );
        let url = self.url(&project, &["pullrequests"], &[("q", &search)])?;
        let (values, _) = self.page(url).await?;
        let source = source_project.unwrap_or(project).to_string();
        values
            .iter()
            .find(|one| {
                one["source"]["repository"]["full_name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&source))
            })
            .map(|one| self.link(one, true))
            .transpose()
    }

    async fn create_review(
        &self,
        project: ProjectPath,
        review: NewReview,
    ) -> HostResult<ReviewLink> {
        let mut source = json!({ "branch": { "name": review.source_branch } });
        if let Some(fork) = &review.source_project {
            source["repository"] = json!({ "full_name": fork.to_string() });
        }
        let body = json!({
            "title": review.title,
            "description": review.description,
            "draft": review.draft,
            "source": source,
            "destination": { "branch": { "name": review.target_branch } },
        });
        let url = self.url(&project, &["pullrequests"], &[])?;
        let made = self.api.write(Method::POST, url, Some(body)).await?;
        self.link(&made, false)
    }

    async fn add_comment(
        &self,
        project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostResult<Comment> {
        let url = self.pull_request_url(&project, number, &["comments"])?;
        let body = json!({ "content": { "raw": body } });
        let made = self.api.write(Method::POST, url, Some(body)).await?;
        self.comment(&made)
    }

    /// Bitbucket takes no commit with a verdict or a merge, so the head is
    /// read just before.
    async fn expect_head(&self, project: &ProjectPath, number: u64, head: &str) -> HostResult<()> {
        let pull_request = self.pull_request(project, number).await?;
        let now = pull_request["source"]["commit"]["hash"].as_str();
        if head.is_empty() || now != Some(head) {
            return Err(head_moved(self.api.kind));
        }
        Ok(())
    }

    async fn approve(&self, project: ProjectPath, number: u64, head: String) -> HostResult<()> {
        self.expect_head(&project, number, &head).await?;
        let url = self.pull_request_url(&project, number, &["approve"])?;
        self.api.write(Method::POST, url, None).await?;
        Ok(())
    }

    async fn merge(
        &self,
        project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostResult<MergeOutcome> {
        let strategy =
            strategy(method).ok_or_else(|| invalid("Bitbucket has no such way to merge."))?;
        self.expect_head(&project, number, &head).await?;
        let url = self.pull_request_url(&project, number, &["merge"])?;
        let body = json!({ "merge_strategy": strategy });
        let answer = self
            .api
            .transport
            .send(Access::Write, Method::POST, &url, Some(&body))
            .await?;
        // A large merge is accepted and finished later.
        let status = self.api.check(Access::Write, answer)?.status;
        Ok(if status == 202 {
            MergeOutcome::Started
        } else {
            MergeOutcome::Merged
        })
    }
}

impl CodeHost for Bitbucket {
    fn viewer(self: Arc<Self>) -> HostFuture<Account> {
        async move { self.me().await }.boxed()
    }

    fn project(self: Arc<Self>, project: ProjectPath) -> HostFuture<ProjectInfo> {
        async move {
            let found = self.api.get(self.url(&project, &[], &[])?).await?;
            Ok(ProjectInfo {
                default_branch: optional(&found["mainbranch"]["name"]),
                web_url: text(&found["links"]["html"]["href"]),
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
        async move { Bitbucket::reviews(&self, project, query, cursor).await }.boxed()
    }

    fn review(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<ReviewDetail> {
        async move { Bitbucket::review(&self, project, number).await }.boxed()
    }

    fn comments(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostFuture<Page<Comment>> {
        async move { Bitbucket::comments(&self, project, number, cursor).await }.boxed()
    }

    fn checks(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<Vec<Check>> {
        async move { Bitbucket::checks(&self, project, number).await }.boxed()
    }

    fn files(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        _cursor: Option<String>,
    ) -> HostFuture<Page<ChangedFile>> {
        async move { Bitbucket::files(&self, project, number).await }.boxed()
    }

    fn open_review(
        self: Arc<Self>,
        project: ProjectPath,
        source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostFuture<Option<ReviewLink>> {
        async move {
            Bitbucket::open_review(&self, project, source_project, source_branch, target_branch)
                .await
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
            .queued(async move { Bitbucket::create_review(&self, project, review).await })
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
            .queued(async move { Bitbucket::add_comment(&self, project, number, body).await })
            .boxed()
    }

    fn approve(self: Arc<Self>, project: ProjectPath, number: u64, head: String) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { Bitbucket::approve(&self, project, number, head).await })
            .boxed()
    }

    fn unapprove(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move {
                let url = self.pull_request_url(&project, number, &["approve"])?;
                self.api.write(Method::DELETE, url, None).await?;
                Ok(())
            })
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
            .queued(async move { Bitbucket::merge(&self, project, number, method, head).await })
            .boxed()
    }

    fn close(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move {
                let url = self.pull_request_url(&project, number, &["decline"])?;
                self.api.write(Method::POST, url, None).await?;
                Ok(())
            })
            .boxed()
    }
}
