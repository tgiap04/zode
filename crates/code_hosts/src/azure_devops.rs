//! Azure DevOps' Git REST API 6.0, with a personal access token. An address is
//! an organization, or a collection of an own server.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use futures::FutureExt as _;
use gpui::BackgroundExecutor;
use http_client::{HttpClient, Method};
use issue_trackers::{Access, Secret};
use serde_json::{Value, json};
use url::Url;

use crate::api::{Api, Credential, PAGE_SIZE, optional, text};
use crate::connection::Connection;
use crate::error::{HostError, HostResult, head_moved, invalid};
use crate::host::{CodeHost, HostFuture};
use crate::model::{
    Account, ChangedFile, Check, CheckState, Comment, FileChange, FileDiff, MergeMethod,
    MergeOutcome, NewReview, Page, ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery, ReviewScope,
    ReviewState, ReviewSummary, Reviewer, Verdict,
};
use crate::remote::ProjectPath;
use crate::unified_diff::local_patch;

const API_VERSION: &str = "6.0";
/// The longest description Azure DevOps takes.
const MAX_DESCRIPTION_CHARACTERS: usize = 4_000;
/// Comparing two versions of a bigger file takes too long to be worth it, and
/// its diff would be too long to draw.
const MAX_BLOB_BYTES: usize = 500_000;
const FILES_PAGE_SIZE: usize = 100;
/// The policy that limits how a pull request may be completed.
const MERGE_STRATEGY_POLICY: &str = "fa4e907d-c16b-4a4c-9dfa-4916e5d171ab";

struct AzureDevOps {
    api: Api,
    viewer: OnceLock<Account>,
}

pub(crate) fn host(
    connection: &Connection,
    secret: Secret,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> HostResult<Arc<dyn CodeHost>> {
    let basic = base64::engine::general_purpose::STANDARD.encode(format!(":{}", secret.expose()));
    let credential = Credential {
        authorization: format!("Basic {basic}"),
        encoded: Some(basic),
    };
    let api = Api::new(
        connection,
        &secret,
        credential,
        &[],
        // Without it a bad token is answered with a redirect to a sign-in
        // page.
        Some(("X-TFS-FedAuthRedirect", "Suppress")),
        http_client,
        executor,
    )?;
    Ok(Arc::new(AzureDevOps {
        api,
        viewer: OnceLock::new(),
    }))
}

fn state_of(status: &Value) -> ReviewState {
    match status.as_str() {
        Some("completed") => ReviewState::Merged,
        Some("abandoned") => ReviewState::Closed,
        _ => ReviewState::Open,
    }
}

fn branch(reference: &Value) -> Option<String> {
    let reference = optional(reference)?;
    Some(
        reference
            .strip_prefix("refs/heads/")
            .map(str::to_string)
            .unwrap_or(reference),
    )
}

/// 10 and 5 approve, -10 rejects, -5 waits for the author.
fn verdict(vote: &Value) -> Verdict {
    match vote.as_i64().unwrap_or(0) {
        1.. => Verdict::Approved,
        0 => Verdict::Waiting,
        _ => Verdict::ChangesRequested,
    }
}

fn strategy(method: MergeMethod) -> Option<(&'static str, &'static str)> {
    match method {
        MergeMethod::MergeCommit => Some(("noFastForward", "allowNoFastForward")),
        MergeMethod::Squash => Some(("squash", "allowSquash")),
        MergeMethod::Rebase => Some(("rebase", "allowRebase")),
        MergeMethod::RebaseMerge => Some(("rebaseMerge", "allowRebaseMerge")),
        MergeMethod::Project | MergeMethod::FastForward => None,
    }
}

/// The ways every merge strategy policy of the branch allows.
fn merge_methods(policies: &Value) -> Vec<MergeMethod> {
    let settings: Vec<&Value> = policies["value"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|policy| policy["isEnabled"] != json!(false))
        .map(|policy| &policy["settings"])
        .collect();
    [
        MergeMethod::MergeCommit,
        MergeMethod::Squash,
        MergeMethod::Rebase,
        MergeMethod::RebaseMerge,
    ]
    .into_iter()
    .filter(|method| {
        settings.iter().all(|settings| {
            // How an older server says "squash only".
            if settings["useSquashMerge"] == json!(true) {
                return *method == MergeMethod::Squash;
            }
            strategy(*method).is_some_and(|(_, setting)| settings[setting] == json!(true))
        })
    })
    .collect()
}

/// Every status ever posted is kept; only the latest of each check counts.
fn status_checks(statuses: &[Value]) -> Vec<Check> {
    let mut latest: BTreeMap<String, &Value> = BTreeMap::new();
    for status in statuses {
        let name = text(&status["context"]["name"]);
        let name = match optional(&status["context"]["genre"]) {
            Some(genre) => format!("{genre}/{name}"),
            None => name,
        };
        let newer = latest
            .get(&name)
            .is_none_or(|known| known["id"].as_u64() < status["id"].as_u64());
        if newer {
            latest.insert(name, status);
        }
    }
    latest
        .into_iter()
        .map(|(name, status)| Check {
            name,
            state: match status["state"].as_str() {
                Some("succeeded") => CheckState::Passed,
                Some("failed" | "error") => CheckState::Failed,
                Some("notApplicable") => CheckState::Skipped,
                _ => CheckState::Running,
            },
            url: optional(&status["targetUrl"]),
        })
        .collect()
}

fn changed_file(change: &Value) -> Option<ChangedFile> {
    let item = &change["item"];
    if item["isFolder"] == json!(true) {
        return None;
    }
    let trimmed =
        |path: &Value| optional(path).map(|path| path.trim_start_matches('/').to_string());
    let kind = text(&change["changeType"]);
    let previous_path =
        trimmed(&change["originalPath"]).or_else(|| trimmed(&change["sourceServerItem"]));
    let path = trimmed(&item["path"]).or_else(|| previous_path.clone())?;
    let change = if kind.contains("delete") {
        FileChange::Removed
    } else if kind.contains("add") {
        FileChange::Added
    } else if kind.contains("rename") {
        FileChange::Renamed
    } else {
        FileChange::Modified
    };
    let old = optional(&item["originalObjectId"]).filter(|_| change != FileChange::Added);
    let new = optional(&item["objectId"]).filter(|_| change != FileChange::Removed);
    let diff = if (old.is_some() && old == new) || (old.is_none() && new.is_none()) {
        FileDiff::NoText
    } else {
        FileDiff::Blobs { old, new }
    };
    Some(ChangedFile {
        previous_path: previous_path.filter(|previous| *previous != path),
        path,
        change,
        diff,
    })
}

impl AzureDevOps {
    fn api_url(&self, segments: &[&str], query: &[(&str, &str)]) -> HostResult<Url> {
        let mut parameters = vec![("api-version", API_VERSION)];
        parameters.extend(query);
        self.api.url(segments, &parameters)
    }

    /// Under `{project}/_apis/git/repositories/{repository}`.
    fn url(&self, project: &ProjectPath, rest: &[&str], query: &[(&str, &str)]) -> HostResult<Url> {
        let mut segments = Vec::new();
        for (index, segment) in project.segments().enumerate() {
            segments.push(segment);
            if index == 0 {
                segments.extend(["_apis", "git", "repositories"]);
            }
        }
        segments.extend(rest);
        self.api_url(&segments, query)
    }

    fn project_name<'a>(&self, project: &'a ProjectPath) -> HostResult<&'a str> {
        project
            .segments()
            .next()
            .ok_or_else(|| invalid("The repository has no project."))
    }

    /// A page of the web interface.
    fn web_url(&self, project: &ProjectPath, rest: &[&str]) -> HostResult<Url> {
        let mut segments = Vec::new();
        for (index, segment) in project.segments().enumerate() {
            segments.push(segment);
            if index == 0 {
                segments.push("_git");
            }
        }
        segments.extend(rest);
        self.api.url(&segments, &[])
    }

    async fn me(&self) -> HostResult<Account> {
        if let Some(viewer) = self.viewer.get() {
            return Ok(viewer.clone());
        }
        let url = self.api.url(
            &["_apis", "connectionData"],
            &[("api-version", "6.0-preview")],
        )?;
        let data = self.api.get(url).await?;
        let user = &data["authenticatedUser"];
        let name = text(&user["providerDisplayName"]);
        let viewer = Account {
            id: optional(&user["id"])
                .ok_or_else(|| self.api.transport.unexpected("the account has no id"))?,
            username: optional(&user["properties"]["Account"]["$value"])
                .unwrap_or_else(|| name.clone()),
            name,
        };
        Ok(self.viewer.get_or_init(|| viewer).clone())
    }

    async fn values(&self, url: Url) -> HostResult<Vec<Value>> {
        let mut answer = self.api.get(url).await?;
        match answer["value"].take() {
            Value::Array(values) => Ok(values),
            _ => Err(self.api.transport.unexpected("a list was expected")),
        }
    }

    async fn pull_request(&self, project: &ProjectPath, number: u64) -> HostResult<Value> {
        let url = self.url(project, &["pullrequests", &number.to_string()], &[])?;
        self.api.get(url).await
    }

    fn summary(&self, pull_request: &Value) -> HostResult<ReviewSummary> {
        Ok(ReviewSummary {
            number: self.api.number(&pull_request["pullRequestId"])?,
            title: text(&pull_request["title"]),
            state: state_of(&pull_request["status"]),
            draft: pull_request["isDraft"] == json!(true),
            author: text(&pull_request["createdBy"]["displayName"]),
            updated_at: optional(&pull_request["closedDate"])
                .unwrap_or_else(|| text(&pull_request["creationDate"])),
            source_branch: branch(&pull_request["sourceRefName"]),
            target_branch: branch(&pull_request["targetRefName"]),
        })
    }

    async fn reviews(
        &self,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostResult<Page<ReviewSummary>> {
        let skip: usize = cursor
            .and_then(|cursor| cursor.parse().ok())
            .unwrap_or_default();
        let status = match query.state {
            ReviewState::Open => "active",
            ReviewState::Merged => "completed",
            ReviewState::Closed => "abandoned",
        };
        let size = PAGE_SIZE.to_string();
        let skipped = skip.to_string();
        let mut parameters = vec![
            ("searchCriteria.status", status),
            ("$top", size.as_str()),
            ("$skip", skipped.as_str()),
        ];
        let filter = match query.scope {
            ReviewScope::All => None,
            ReviewScope::Mine => Some("searchCriteria.creatorId"),
            ReviewScope::ToReview => Some("searchCriteria.reviewerId"),
        };
        let account;
        if let Some(filter) = filter {
            account = self.me().await?.id;
            parameters.push((filter, &account));
        }
        let url = self.url(&project, &["pullrequests"], &parameters)?;
        let found = self.values(url).await?;
        Ok(Page {
            next: (found.len() == PAGE_SIZE).then(|| (skip + PAGE_SIZE).to_string()),
            items: found
                .iter()
                .map(|one| self.summary(one))
                .collect::<HostResult<_>>()?,
        })
    }

    async fn review(&self, project: ProjectPath, number: u64) -> HostResult<ReviewDetail> {
        let pull_request = self.pull_request(&project, number).await?;
        let summary = self.summary(&pull_request)?;
        let open = summary.state == ReviewState::Open;
        let policies_url = match (
            optional(&pull_request["repository"]["id"]),
            optional(&pull_request["targetRefName"]),
        ) {
            (Some(repository), Some(target)) if open => Some(self.api.url(
                &[
                    self.project_name(&project)?,
                    "_apis",
                    "git",
                    "policy",
                    "configurations",
                ],
                &[
                    ("repositoryId", &repository),
                    ("refName", &target),
                    ("policyType", MERGE_STRATEGY_POLICY),
                    ("api-version", "6.0-preview.1"),
                ],
            )?),
            _ => None,
        };
        let policies = async {
            match policies_url {
                Some(url) => Some(self.api.get(url).await),
                None => None,
            }
        };
        let (viewer, policies) = futures::join!(self.me(), policies);
        let viewer = viewer?;
        // Policies that cannot be read leave every way on offer; the server
        // refuses one they forbid.
        let merge_methods = if open {
            merge_methods(&policies.and_then(Result::ok).unwrap_or(Value::Null))
        } else {
            Vec::new()
        };
        let reviewers: Vec<&Value> = pull_request["reviewers"]
            .as_array()
            .into_iter()
            .flatten()
            .collect();
        let approvals = reviewers
            .iter()
            .filter(|one| verdict(&one["vote"]) == Verdict::Approved)
            .count();
        let blocker = if !open {
            None
        } else if pull_request["mergeStatus"] == json!("conflicts") {
            Some("It has conflicts.".to_string())
        } else {
            summary.draft.then(|| "It is a draft.".to_string())
        };
        Ok(ReviewDetail {
            approved_by_me: reviewers.iter().any(|one| {
                one["id"] == json!(viewer.id) && verdict(&one["vote"]) == Verdict::Approved
            }),
            approvals: (approvals > 0).then(|| format!("Approvals: {approvals}")),
            reviewers: reviewers
                .iter()
                .map(|one| Reviewer {
                    name: text(&one["displayName"]),
                    verdict: verdict(&one["vote"]),
                })
                .collect(),
            blocker,
            merge_methods,
            description: text(&pull_request["description"]),
            head: text(&pull_request["lastMergeSourceCommit"]["commitId"]),
            web_url: self
                .web_url(&project, &["pullrequest", &number.to_string()])?
                .into(),
            summary,
        })
    }

    fn comment(&self, comment: &Value, place: Option<String>) -> HostResult<Comment> {
        Ok(Comment {
            id: self.api.number(&comment["id"])?.to_string(),
            author: text(&comment["author"]["displayName"]),
            body: text(&comment["content"]),
            created_at: text(&comment["publishedDate"]),
            place,
        })
    }

    async fn comments(&self, project: ProjectPath, number: u64) -> HostResult<Page<Comment>> {
        let url = self.url(
            &project,
            &["pullRequests", &number.to_string(), "threads"],
            &[],
        )?;
        let mut comments = Vec::new();
        for thread in self.values(url).await? {
            if thread["isDeleted"] == json!(true) {
                continue;
            }
            let context = &thread["threadContext"];
            let place = optional(&context["filePath"]).map(|path| {
                let path = path.trim_start_matches('/').to_string();
                match context["rightFileStart"]["line"]
                    .as_u64()
                    .or_else(|| context["leftFileStart"]["line"].as_u64())
                {
                    Some(line) => format!("{path}:{line}"),
                    None => path,
                }
            });
            for comment in thread["comments"].as_array().into_iter().flatten() {
                // Votes and pushes are written as comments of their own kind.
                if comment["isDeleted"] == json!(true) || comment["commentType"] == json!("system")
                {
                    continue;
                }
                let mut comment = self.comment(comment, place.clone())?;
                // Ids start again in every thread.
                comment.id = format!("{}.{}", text_of_number(&thread["id"]), comment.id);
                comments.push(comment);
            }
        }
        comments.sort_by(|one, other| one.created_at.cmp(&other.created_at));
        Ok(Page {
            items: comments,
            next: None,
        })
    }

    /// The statuses posted on the pull request, and the branch policies, which
    /// is where build validation shows.
    async fn checks(&self, project: ProjectPath, number: u64) -> HostResult<Vec<Check>> {
        let pull_request = self.pull_request(&project, number).await?;
        let number_text = number.to_string();
        let statuses_url = self.url(&project, &["pullRequests", &number_text, "statuses"], &[])?;
        let owner = optional(&pull_request["repository"]["project"]["id"])
            .ok_or_else(|| self.api.transport.unexpected("the project has no id"))?;
        let artifact = format!("vstfs:///CodeReview/CodeReviewId/{owner}/{number}");
        let name = self.project_name(&project)?;
        let evaluations_url = self.api.url(
            &[name, "_apis", "policy", "evaluations"],
            &[("artifactId", &artifact), ("api-version", "6.0-preview.1")],
        )?;
        let (statuses, evaluations) =
            futures::join!(self.values(statuses_url), self.values(evaluations_url));
        let mut checks = status_checks(&statuses?);
        let evaluations = match evaluations {
            Ok(evaluations) => evaluations,
            Err(HostError::NotFound { .. } | HostError::Forbidden { .. }) => {
                checks.push(Check {
                    name: "Branch policies could not be read".to_string(),
                    state: CheckState::Skipped,
                    url: None,
                });
                return Ok(checks);
            }
            Err(error) => return Err(error),
        };
        for evaluation in &evaluations {
            let state = match evaluation["status"].as_str() {
                Some("approved") => CheckState::Passed,
                Some("rejected" | "broken") => CheckState::Failed,
                Some("running" | "queued") => CheckState::Running,
                _ => continue,
            };
            let configuration = &evaluation["configuration"];
            let url = match evaluation["context"]["buildId"].as_u64() {
                Some(build) => {
                    let mut url = self.api.url(&[name, "_build", "results"], &[])?;
                    url.query_pairs_mut()
                        .append_pair("buildId", &build.to_string());
                    Some(url.into())
                }
                None => None,
            };
            checks.push(Check {
                name: optional(&configuration["settings"]["displayName"])
                    .unwrap_or_else(|| text(&configuration["type"]["displayName"])),
                state,
                url,
            });
        }
        Ok(checks)
    }

    /// Azure DevOps lists what changed between two iterations and sends no
    /// diff; one is made from the two versions of a file when it is opened.
    async fn files(
        &self,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostResult<Page<ChangedFile>> {
        let number = number.to_string();
        let resumed = cursor.as_deref().and_then(|cursor| {
            let (iteration, skip) = cursor.split_once(':')?;
            Some((iteration.parse::<u64>().ok()?, skip.parse::<usize>().ok()?))
        });
        let (iteration, skip) = match resumed {
            Some(resumed) => resumed,
            None => {
                let url = self.url(&project, &["pullRequests", &number, "iterations"], &[])?;
                let iterations = self.values(url).await?;
                let latest = iterations
                    .iter()
                    .filter_map(|iteration| iteration["id"].as_u64())
                    .max()
                    .ok_or_else(|| self.api.transport.unexpected("there is no iteration"))?;
                (latest, 0)
            }
        };
        let size = FILES_PAGE_SIZE.to_string();
        let skip = skip.to_string();
        let url = self.url(
            &project,
            &[
                "pullRequests",
                &number,
                "iterations",
                &iteration.to_string(),
                "changes",
            ],
            &[("$compareTo", "0"), ("$top", &size), ("$skip", &skip)],
        )?;
        let changes = self.api.get(url).await?;
        Ok(Page {
            items: self
                .api
                .items(&changes["changeEntries"])?
                .iter()
                .filter_map(changed_file)
                .collect(),
            next: changes["nextSkip"]
                .as_u64()
                .filter(|next| *next > 0)
                .map(|next| format!("{iteration}:{next}")),
        })
    }

    async fn blob(&self, project: &ProjectPath, id: Option<String>) -> HostResult<String> {
        let Some(id) = id else {
            return Ok(String::new());
        };
        let url = self.url(project, &["blobs", &id], &[("$format", "octetstream")])?;
        let answer = self.api.transport.read_through_own_redirect(&url).await?;
        let blob = self.api.check(Access::Read, answer)?.body;
        if blob.contains('\0') {
            return Err(invalid("This is a binary file."));
        }
        if blob.len() > MAX_BLOB_BYTES {
            return Err(invalid("This file is too large to compare here."));
        }
        Ok(blob)
    }

    async fn open_review(
        &self,
        project: ProjectPath,
        source_branch: String,
        target_branch: String,
    ) -> HostResult<Option<ReviewLink>> {
        let source = format!("refs/heads/{source_branch}");
        let target = format!("refs/heads/{target_branch}");
        let url = self.url(
            &project,
            &["pullrequests"],
            &[
                ("searchCriteria.status", "active"),
                ("searchCriteria.sourceRefName", &source),
                ("searchCriteria.targetRefName", &target),
            ],
        )?;
        let found = self.values(url).await?;
        found
            .iter()
            .find(|one| one["forkSource"].is_null())
            .map(|one| self.link(&project, one, true))
            .transpose()
    }

    fn link(
        &self,
        project: &ProjectPath,
        pull_request: &Value,
        already_open: bool,
    ) -> HostResult<ReviewLink> {
        let number = self.api.number(&pull_request["pullRequestId"])?;
        Ok(ReviewLink {
            number,
            url: self
                .web_url(project, &["pullrequest", &number.to_string()])?
                .into(),
            already_open,
        })
    }

    async fn create_review(
        &self,
        project: ProjectPath,
        review: NewReview,
    ) -> HostResult<ReviewLink> {
        if review.source_project.is_some() {
            return Err(invalid(
                "Zode cannot open a pull request from a fork on Azure DevOps. Open it in the \
                 browser.",
            ));
        }
        if review.description.chars().count() > MAX_DESCRIPTION_CHARACTERS {
            return Err(invalid(format!(
                "Azure DevOps takes a description of {MAX_DESCRIPTION_CHARACTERS} characters at \
                 most."
            )));
        }
        let body = json!({
            "title": review.title,
            "description": review.description,
            "isDraft": review.draft,
            "sourceRefName": format!("refs/heads/{}", review.source_branch),
            "targetRefName": format!("refs/heads/{}", review.target_branch),
        });
        let url = self.url(&project, &["pullrequests"], &[])?;
        let made = self.api.write(Method::POST, url, Some(body)).await?;
        self.link(&project, &made, false)
    }

    async fn add_comment(
        &self,
        project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostResult<Comment> {
        let url = self.url(
            &project,
            &["pullRequests", &number.to_string(), "threads"],
            &[],
        )?;
        let thread = json!({
            "comments": [{ "parentCommentId": 0, "content": body, "commentType": 1 }],
            "status": 1,
        });
        let made = self.api.write(Method::POST, url, Some(thread)).await?;
        let mut comment = self.comment(&made["comments"][0], None)?;
        comment.id = format!("{}.{}", text_of_number(&made["id"]), comment.id);
        Ok(comment)
    }

    async fn expect_head(&self, project: &ProjectPath, number: u64, head: &str) -> HostResult<()> {
        let pull_request = self.pull_request(project, number).await?;
        let now = pull_request["lastMergeSourceCommit"]["commitId"].as_str();
        if head.is_empty() || now != Some(head) {
            return Err(head_moved(self.api.kind));
        }
        Ok(())
    }

    async fn vote(&self, project: &ProjectPath, number: u64, vote: i8) -> HostResult<()> {
        let account = self.me().await?.id;
        let url = self.url(
            project,
            &["pullRequests", &number.to_string(), "reviewers", &account],
            &[],
        )?;
        self.api
            .write(Method::PUT, url, Some(json!({ "vote": vote })))
            .await?;
        Ok(())
    }

    async fn update(&self, project: &ProjectPath, number: u64, change: Value) -> HostResult<Value> {
        let url = self.url(project, &["pullrequests", &number.to_string()], &[])?;
        self.api.write(Method::PATCH, url, Some(change)).await
    }

    async fn merge(
        &self,
        project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostResult<MergeOutcome> {
        let (strategy, _) =
            strategy(method).ok_or_else(|| invalid("Azure DevOps has no such way to merge."))?;
        self.expect_head(&project, number, &head).await?;
        let change = json!({
            "status": "completed",
            "lastMergeSourceCommit": { "commitId": head },
            "completionOptions": { "mergeStrategy": strategy },
        });
        let answer = self.update(&project, number, change).await?;
        // Completion runs after the request is answered.
        Ok(if answer["status"] == json!("completed") {
            MergeOutcome::Merged
        } else {
            MergeOutcome::Started
        })
    }
}

fn text_of_number(value: &Value) -> String {
    value.as_u64().unwrap_or_default().to_string()
}

impl CodeHost for AzureDevOps {
    fn viewer(self: Arc<Self>) -> HostFuture<Account> {
        async move { self.me().await }.boxed()
    }

    fn project(self: Arc<Self>, project: ProjectPath) -> HostFuture<ProjectInfo> {
        async move {
            let found = self.api.get(self.url(&project, &[], &[])?).await?;
            Ok(ProjectInfo {
                default_branch: branch(&found["defaultBranch"]),
                web_url: self.web_url(&project, &[])?.into(),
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
        async move { AzureDevOps::reviews(&self, project, query, cursor).await }.boxed()
    }

    fn review(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<ReviewDetail> {
        async move { AzureDevOps::review(&self, project, number).await }.boxed()
    }

    fn comments(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        _cursor: Option<String>,
    ) -> HostFuture<Page<Comment>> {
        async move { AzureDevOps::comments(&self, project, number).await }.boxed()
    }

    fn checks(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<Vec<Check>> {
        async move { AzureDevOps::checks(&self, project, number).await }.boxed()
    }

    fn files(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        cursor: Option<String>,
    ) -> HostFuture<Page<ChangedFile>> {
        async move { AzureDevOps::files(&self, project, number, cursor).await }.boxed()
    }

    fn file_patch(
        self: Arc<Self>,
        project: ProjectPath,
        old: Option<String>,
        new: Option<String>,
    ) -> HostFuture<String> {
        async move {
            let (old, new) = futures::join!(self.blob(&project, old), self.blob(&project, new));
            Ok(local_patch(&old?, &new?))
        }
        .boxed()
    }

    fn open_review(
        self: Arc<Self>,
        project: ProjectPath,
        source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostFuture<Option<ReviewLink>> {
        async move {
            // One from a fork cannot be opened from here, so none is looked
            // for.
            match source_project {
                Some(_) => Ok(None),
                None => {
                    AzureDevOps::open_review(&self, project, source_branch, target_branch).await
                }
            }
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
            .queued(async move { AzureDevOps::create_review(&self, project, review).await })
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
            .queued(async move { AzureDevOps::add_comment(&self, project, number, body).await })
            .boxed()
    }

    fn approve(self: Arc<Self>, project: ProjectPath, number: u64, head: String) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move {
                self.expect_head(&project, number, &head).await?;
                self.vote(&project, number, 10).await
            })
            .boxed()
    }

    fn unapprove(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { self.vote(&project, number, 0).await })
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
            .queued(async move { AzureDevOps::merge(&self, project, number, method, head).await })
            .boxed()
    }

    fn close(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move {
                self.update(&project, number, json!({ "status": "abandoned" }))
                    .await?;
                Ok(())
            })
            .boxed()
    }
}
