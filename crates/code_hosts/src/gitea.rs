//! The API of Gitea, which Forgejo shares, with an access token.

use std::sync::{Arc, OnceLock};

use futures::FutureExt as _;
use gpui::BackgroundExecutor;
use http_client::{HttpClient, Method};
use i18n::t;
use issue_trackers::{Secret, header};
use serde_json::{Value, json};
use url::Url;

use crate::api::{Api, Credential, MAX_PAGES, PAGE_SIZE, optional, text};
use crate::connection::Connection;
use crate::error::{HostError, HostResult, head_moved, invalid};
use crate::host::{CodeHost, HostFuture};
use crate::model::{
    Account, ChangedFile, Check, CheckState, Comment, LineComment, MergeMethod, MergeOutcome,
    NewReview, Page, ProjectInfo, ReviewDetail, ReviewLink, ReviewQuery, ReviewScope, ReviewState,
    ReviewSummary, Reviewer, Verdict,
};
use crate::remote::ProjectPath;
use crate::unified_diff::split_diff;

/// Each review with line comments costs a request.
const MAX_REVIEWS_READ_FOR_COMMENTS: usize = 30;
/// The default of Gitea's `WORK_IN_PROGRESS_PREFIXES`, which is how a draft
/// is made.
const DRAFT_PREFIX: &str = "WIP: ";

struct Gitea {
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
        authorization: format!("token {}", secret.expose()),
        encoded: None,
    };
    let api = Api::new(
        connection,
        &secret,
        credential,
        &["api", "v1"],
        None,
        http_client,
        executor,
    )?;
    Ok(Arc::new(Gitea {
        api,
        viewer: OnceLock::new(),
    }))
}

fn person(user: &Value) -> String {
    optional(&user["full_name"]).unwrap_or_else(|| text(&user["login"]))
}

fn strategy(method: MergeMethod) -> Option<(&'static str, &'static str)> {
    match method {
        MergeMethod::MergeCommit => Some(("merge", "allow_merge_commits")),
        MergeMethod::Rebase => Some(("rebase", "allow_rebase")),
        MergeMethod::RebaseMerge => Some(("rebase-merge", "allow_rebase_explicit")),
        MergeMethod::Squash => Some(("squash", "allow_squash_merge")),
        MergeMethod::FastForward => Some(("fast-forward-only", "allow_fast_forward_only_merge")),
        MergeMethod::Project => None,
    }
}

/// The ways the repository allows, its default first.
fn merge_methods(repository: &Value) -> Vec<MergeMethod> {
    if repository["permissions"]["push"] == json!(false) {
        return Vec::new();
    }
    let mut methods: Vec<MergeMethod> = [
        MergeMethod::MergeCommit,
        MergeMethod::Rebase,
        MergeMethod::RebaseMerge,
        MergeMethod::Squash,
        MergeMethod::FastForward,
    ]
    .into_iter()
    .filter(|method| {
        strategy(*method).is_some_and(|(_, allowed)| repository[allowed] == json!(true))
    })
    .collect();
    let preferred = repository["default_merge_style"].as_str();
    methods.sort_by_key(|method| strategy(*method).map(|(name, _)| name) != preferred);
    methods
}

/// Each person's standing verdict, in the order they first reviewed. A comment
/// after an approval does not take the approval away.
fn verdicts(reviews: &[Value]) -> Vec<(u64, String, Verdict)> {
    let mut verdicts: Vec<(u64, String, Verdict)> = Vec::new();
    for review in reviews {
        let verdict = match review["state"].as_str() {
            Some("APPROVED") => Verdict::Approved,
            Some("REQUEST_CHANGES") => Verdict::ChangesRequested,
            Some("COMMENT") => Verdict::Commented,
            _ => continue,
        };
        if review["dismissed"] == json!(true) {
            continue;
        }
        let user = review["user"]["id"].as_u64().unwrap_or_default();
        match verdicts.iter_mut().find(|(known, ..)| *known == user) {
            Some((_, _, known)) if verdict != Verdict::Commented => *known = verdict,
            Some(_) => {}
            None => verdicts.push((user, person(&review["user"]), verdict)),
        }
    }
    verdicts
}

/// Whether a list goes on after a page that had `received` items and made
/// `seen` so far. Which of the two headers there is depends on the list and on
/// Gitea's version. The count is trusted over the page size, which a server may
/// cap below what was asked for.
fn goes_on(headers: &http_client::http::HeaderMap, received: usize, seen: usize) -> bool {
    if let Some(links) = header(headers, "link") {
        return received > 0 && links.contains("rel=\"next\"");
    }
    let total = header(headers, "x-total-count").and_then(|total| total.parse::<usize>().ok());
    received > 0
        && match total {
            Some(total) => seen < total,
            None => received >= PAGE_SIZE,
        }
}

/// Stands for the comments that are not listed: a row nobody wrote, at no
/// time.
fn comments_missing() -> Comment {
    Comment {
        id: "more-on-the-host".to_string(),
        author: String::new(),
        body: t("Some comments may be missing here. Open it in the browser to see them all.")
            .to_string(),
        created_at: String::new(),
        place: None,
    }
}

impl Gitea {
    /// Under `repos/{owner}/{repository}`.
    fn url(&self, project: &ProjectPath, rest: &[&str], query: &[(&str, &str)]) -> HostResult<Url> {
        let mut segments = vec!["repos"];
        segments.extend(project.segments());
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
            username: text(&user["login"]),
            name: person(&user),
        };
        Ok(self.viewer.get_or_init(|| viewer).clone())
    }

    async fn pull_request(&self, project: &ProjectPath, number: u64) -> HostResult<Value> {
        let url = self.url(project, &["pulls", &number.to_string()], &[])?;
        self.api.get(url).await
    }

    async fn list(&self, url: Url) -> HostResult<Vec<Value>> {
        let found = self.api.get(url).await?;
        Ok(self.api.items(&found)?.to_vec())
    }

    /// The pages of a list, and whether there are more than are read. `items`
    /// finds the list in an answer.
    async fn whole_list(
        &self,
        project: &ProjectPath,
        rest: &[&str],
        items: impl Fn(&Value) -> HostResult<Vec<Value>>,
    ) -> HostResult<(Vec<Value>, bool)> {
        let size = PAGE_SIZE.to_string();
        let mut found = Vec::new();
        for page in 1..=MAX_PAGES {
            let page = page.to_string();
            let url = self.url(project, rest, &[("limit", &size), ("page", &page)])?;
            let (answer, headers) = self.api.get_page(url).await?;
            let items = items(&answer)?;
            let received = items.len();
            found.extend(items);
            if !goes_on(&headers, received, found.len()) {
                return Ok((found, false));
            }
        }
        Ok((found, true))
    }

    /// The reviews, and whether there are more than are read.
    async fn reviews_of(
        &self,
        project: &ProjectPath,
        number: u64,
    ) -> HostResult<(Vec<Value>, bool)> {
        self.whole_list(
            project,
            &["pulls", &number.to_string(), "reviews"],
            |answer| Ok(self.api.items(answer)?.to_vec()),
        )
        .await
    }

    /// A pull request, or an issue of the search that stands for one.
    fn summary(&self, found: &Value) -> HostResult<ReviewSummary> {
        let pull = match &found["pull_request"] {
            Value::Null => found,
            pull => pull,
        };
        let merged = pull["merged"] == json!(true);
        Ok(ReviewSummary {
            number: self.api.number(&found["number"])?,
            title: text(&found["title"]),
            state: if merged {
                ReviewState::Merged
            } else if found["state"] == json!("closed") {
                ReviewState::Closed
            } else {
                ReviewState::Open
            },
            draft: pull["draft"] == json!(true),
            author: person(&found["user"]),
            updated_at: text(&found["updated_at"]),
            source_branch: optional(&found["head"]["ref"]),
            target_branch: optional(&found["base"]["ref"]),
        })
    }

    /// Gitea lists merged and closed together, and only its search knows who
    /// wrote or is asked to review; so pages are sifted here, and an empty one
    /// is followed by the next.
    async fn reviews(
        &self,
        project: ProjectPath,
        query: ReviewQuery,
        cursor: Option<String>,
    ) -> HostResult<Page<ReviewSummary>> {
        let mut page: usize = cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(1);
        let state = match query.state {
            ReviewState::Open => "open",
            ReviewState::Merged | ReviewState::Closed => "closed",
        };
        let size = PAGE_SIZE.to_string();
        let owner = project
            .segments()
            .next()
            .ok_or_else(|| invalid("The repository has no owner."))?;
        let name = project.to_string();
        let filter = match query.scope {
            ReviewScope::All => None,
            ReviewScope::Mine => Some("created"),
            ReviewScope::ToReview => Some("review_requested"),
        };
        let mut items = Vec::new();
        let mut more = true;
        for _ in 0..MAX_PAGES {
            let number = page.to_string();
            let url = match filter {
                None => self.url(
                    &project,
                    &["pulls"],
                    &[
                        ("state", state),
                        ("sort", "recentupdate"),
                        ("limit", &size),
                        ("page", &number),
                    ],
                )?,
                Some(filter) => self.api.url(
                    &["repos", "issues", "search"],
                    &[
                        ("type", "pulls"),
                        ("state", state),
                        ("owner", owner),
                        (filter, "true"),
                        ("limit", &size),
                        ("page", &number),
                    ],
                )?,
            };
            let (found, headers) = self.api.get_page(url).await?;
            let found = self.api.items(&found)?;
            for one in found {
                let elsewhere = filter.is_some()
                    && !one["repository"]["full_name"]
                        .as_str()
                        .is_some_and(|found| found.eq_ignore_ascii_case(&name));
                if elsewhere {
                    continue;
                }
                let summary = self.summary(one)?;
                if summary.state == query.state {
                    items.push(summary);
                }
            }
            // The pages before were as long as this one, or this is the last.
            let seen = page.saturating_mul(found.len());
            more = goes_on(&headers, found.len(), seen);
            page += 1;
            if !more || !items.is_empty() {
                break;
            }
        }
        Ok(Page {
            items,
            next: more.then(|| page.to_string()),
        })
    }

    async fn review(&self, project: ProjectPath, number: u64) -> HostResult<ReviewDetail> {
        let pull_request = self.pull_request(&project, number).await?;
        let summary = self.summary(&pull_request)?;
        let repository_url = self.url(&project, &[], &[])?;
        let (reviews, repository, viewer) = futures::join!(
            self.reviews_of(&project, number),
            self.api.get(repository_url),
            self.me(),
        );
        let (reviews, reviews_cut_short) = reviews?;
        let verdicts = verdicts(&reviews);
        let repository = repository?;
        let viewer = viewer?;
        let approvals = verdicts
            .iter()
            .filter(|(.., verdict)| *verdict == Verdict::Approved)
            .count();
        let approved_by_me = verdicts.iter().any(|(user, _, verdict)| {
            user.to_string() == viewer.id && *verdict == Verdict::Approved
        });
        let asked = pull_request["requested_reviewers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|user| {
                !verdicts
                    .iter()
                    .any(|(known, ..)| Some(*known) == user["id"].as_u64())
            })
            .map(|user| Reviewer {
                name: person(user),
                verdict: Verdict::Waiting,
            })
            .collect::<Vec<_>>();
        let mut reviewers: Vec<Reviewer> = verdicts
            .into_iter()
            .map(|(_, name, verdict)| Reviewer { name, verdict })
            .collect();
        reviewers.extend(asked);
        let open = summary.state == ReviewState::Open;
        let blocker = if !open {
            None
        } else if summary.draft {
            Some("It is a draft.".to_string())
        } else {
            (pull_request["mergeable"] == json!(false))
                .then(|| "It has conflicts, or is still being checked.".to_string())
        };
        let count = (approvals > 0).then(|| format!("Approvals: {approvals}"));
        let approvals = if reviews_cut_short {
            let note = t(
                "Not every review was read, so reviewers and approvals may be missing. Open it \
                 in the browser to see them all.",
            );
            Some(match count {
                Some(count) => format!("{count}. {note}"),
                None => note.to_string(),
            })
        } else {
            count
        };
        Ok(ReviewDetail {
            approved_by_me,
            approvals,
            reviewers,
            blocker,
            merge_methods: if open {
                merge_methods(&repository)
            } else {
                Vec::new()
            },
            description: text(&pull_request["body"]),
            head: text(&pull_request["head"]["sha"]),
            web_url: text(&pull_request["html_url"]),
            summary,
        })
    }

    fn comment(&self, comment: &Value, id: String) -> Comment {
        let place = optional(&comment["path"]).map(|path| {
            match comment["position"]
                .as_u64()
                .filter(|line| *line > 0)
                .or_else(|| comment["original_position"].as_u64())
                .filter(|line| *line > 0)
            {
                Some(line) => format!("{path}:{line}"),
                None => path,
            }
        });
        Comment {
            id,
            author: person(&comment["user"]),
            body: text(&comment["body"]),
            created_at: optional(&comment["created_at"])
                .unwrap_or_else(|| text(&comment["submitted_at"])),
            place,
        }
    }

    /// The conversation, what reviews said, and what they said about lines.
    async fn comments(&self, project: ProjectPath, number: u64) -> HostResult<Page<Comment>> {
        let number_text = number.to_string();
        let url = self.url(&project, &["issues", &number_text, "comments"], &[])?;
        let (conversation, reviews) =
            futures::join!(self.list(url), self.reviews_of(&project, number));
        let mut comments: Vec<Comment> = conversation?
            .iter()
            .map(|comment| {
                let id = comment["id"].as_u64().unwrap_or_default();
                self.comment(comment, format!("comment-{id}"))
            })
            .collect();
        let (reviews, reviews_cut_short) = reviews?;
        for review in &reviews {
            if !text(&review["body"]).trim().is_empty() {
                let id = review["id"].as_u64().unwrap_or_default();
                comments.push(self.comment(review, format!("review-{id}")));
            }
        }
        let mut with_lines = reviews
            .iter()
            .filter(|review| review["comments_count"].as_u64().unwrap_or(0) > 0)
            .filter_map(|review| review["id"].as_u64());
        for review in with_lines.by_ref().take(MAX_REVIEWS_READ_FOR_COMMENTS) {
            let url = self.url(
                &project,
                &[
                    "pulls",
                    &number_text,
                    "reviews",
                    &review.to_string(),
                    "comments",
                ],
                &[],
            )?;
            comments.extend(self.list(url).await?.iter().map(|comment| {
                let id = comment["id"].as_u64().unwrap_or_default();
                self.comment(comment, format!("line-{id}"))
            }));
        }
        comments.sort_by(|one, other| one.created_at.cmp(&other.created_at));
        if reviews_cut_short || with_lines.next().is_some() {
            comments.insert(0, comments_missing());
        }
        Ok(Page {
            items: comments,
            next: None,
        })
    }

    async fn checks(&self, project: ProjectPath, number: u64) -> HostResult<Vec<Check>> {
        let pull_request = self.pull_request(&project, number).await?;
        let Some(head) = optional(&pull_request["head"]["sha"]) else {
            return Ok(Vec::new());
        };
        let (statuses, has_more) = self
            .whole_list(&project, &["commits", &head, "status"], |answer| {
                Ok(answer["statuses"].as_array().cloned().unwrap_or_default())
            })
            .await?;
        let mut checks: Vec<Check> = statuses
            .iter()
            .map(|status| Check {
                name: text(&status["context"]),
                state: match status["status"].as_str() {
                    Some("success") => CheckState::Passed,
                    Some("failure" | "error") => CheckState::Failed,
                    Some("warning" | "skipped") => CheckState::Skipped,
                    _ => CheckState::Running,
                },
                // Gitea Actions gives a path on its own server.
                url: optional(&status["target_url"])
                    .and_then(|target| self.api.base().join(&target).ok())
                    .map(String::from),
            })
            .collect();
        if has_more {
            checks.insert(0, Check::more_on_the_host());
        }
        Ok(checks)
    }

    async fn files(&self, project: ProjectPath, number: u64) -> HostResult<Page<ChangedFile>> {
        let url = self.url(&project, &["pulls", &format!("{number}.diff")], &[])?;
        Ok(Page {
            items: split_diff(&self.api.get_text(url).await?),
            next: None,
        })
    }

    fn link(&self, pull_request: &Value, already_open: bool) -> HostResult<ReviewLink> {
        Ok(ReviewLink {
            number: self.api.number(&pull_request["number"])?,
            url: text(&pull_request["html_url"]),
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
        let source = source_project
            .unwrap_or_else(|| project.clone())
            .to_string();
        let size = PAGE_SIZE.to_string();
        let mut seen = 0;
        for page in 1..=MAX_PAGES {
            let url = self.url(
                &project,
                &["pulls"],
                &[
                    ("state", "open"),
                    ("limit", &size),
                    ("page", &page.to_string()),
                ],
            )?;
            let (found, headers) = self.api.get_page(url).await?;
            let found = self.api.items(&found)?;
            seen += found.len();
            let wanted = found.iter().find(|one| {
                one["head"]["ref"].as_str() == Some(source_branch.as_str())
                    && one["base"]["ref"].as_str() == Some(target_branch.as_str())
                    && one["head"]["repo"]["full_name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&source))
            });
            if let Some(wanted) = wanted {
                return self.link(wanted, true).map(Some);
            }
            if !goes_on(&headers, found.len(), seen) {
                break;
            }
        }
        Ok(None)
    }

    async fn create_review(
        &self,
        project: ProjectPath,
        review: NewReview,
    ) -> HostResult<ReviewLink> {
        let title = if review.draft {
            format!("{DRAFT_PREFIX}{}", review.title)
        } else {
            review.title
        };
        // A branch of a fork is named with its owner.
        let head = match review
            .source_project
            .as_ref()
            .and_then(|fork| fork.segments().next())
        {
            Some(owner) => format!("{owner}:{}", review.source_branch),
            None => review.source_branch,
        };
        let body = json!({
            "title": title,
            "body": review.description,
            "head": head,
            "base": review.target_branch,
        });
        let url = self.url(&project, &["pulls"], &[])?;
        let made = self.api.write(Method::POST, url, Some(body)).await?;
        self.link(&made, false)
    }

    async fn add_comment(
        &self,
        project: ProjectPath,
        number: u64,
        body: String,
    ) -> HostResult<Comment> {
        let url = self.url(&project, &["issues", &number.to_string(), "comments"], &[])?;
        let made = self
            .api
            .write(Method::POST, url, Some(json!({ "body": body })))
            .await?;
        let id = self.api.number(&made["id"])?;
        Ok(self.comment(&made, format!("comment-{id}")))
    }

    /// Gitea takes a review of an older commit and marks it outdated, so the
    /// head is read just before.
    async fn submit_review(
        &self,
        project: ProjectPath,
        number: u64,
        head: String,
        mut review: Value,
    ) -> HostResult<()> {
        let pull_request = self.pull_request(&project, number).await?;
        if head.is_empty() || pull_request["head"]["sha"].as_str() != Some(head.as_str()) {
            return Err(head_moved(self.api.kind));
        }
        review["commit_id"] = json!(head);
        let url = self.url(&project, &["pulls", &number.to_string(), "reviews"], &[])?;
        self.api.write(Method::POST, url, Some(review)).await?;
        Ok(())
    }

    async fn unapprove(&self, project: ProjectPath, number: u64) -> HostResult<()> {
        let (reviews, viewer) = futures::join!(self.reviews_of(&project, number), self.me());
        let viewer = viewer?;
        let (reviews, reviews_cut_short) = reviews?;
        let mine: Vec<u64> = reviews
            .iter()
            .filter(|review| {
                review["state"] == json!("APPROVED")
                    && review["user"]["id"]
                        .as_u64()
                        .is_some_and(|id| id.to_string() == viewer.id)
            })
            .filter_map(|review| review["id"].as_u64())
            .collect();
        if mine.is_empty() {
            return Err(invalid(if reviews_cut_short {
                "None of the reviews read is your approval. Take it back in the browser."
            } else {
                "There is no approval of yours to take back."
            }));
        }
        for review in mine {
            let url = self.url(
                &project,
                &["pulls", &number.to_string(), "reviews", &review.to_string()],
                &[],
            )?;
            self.api.write(Method::DELETE, url, None).await?;
        }
        Ok(())
    }

    async fn merge(
        &self,
        project: ProjectPath,
        number: u64,
        method: MergeMethod,
        head: String,
    ) -> HostResult<MergeOutcome> {
        let (strategy, _) =
            strategy(method).ok_or_else(|| invalid("Gitea has no such way to merge."))?;
        if head.is_empty() {
            return Err(invalid(
                "Gitea named no head commit, so nothing was merged.",
            ));
        }
        let url = self.url(&project, &["pulls", &number.to_string(), "merge"], &[])?;
        let body = json!({ "Do": strategy, "head_commit_id": head });
        match self.api.write(Method::POST, url, Some(body)).await {
            Ok(_) => Ok(MergeOutcome::Merged),
            Err(HostError::Rejected { message, .. }) if message.contains("head out of date") => {
                Err(head_moved(self.api.kind))
            }
            Err(error) => Err(error),
        }
    }

    async fn close(&self, project: ProjectPath, number: u64) -> HostResult<()> {
        let url = self.url(&project, &["pulls", &number.to_string()], &[])?;
        self.api
            .write(Method::PATCH, url, Some(json!({ "state": "closed" })))
            .await?;
        Ok(())
    }
}

impl CodeHost for Gitea {
    fn viewer(self: Arc<Self>) -> HostFuture<Account> {
        async move { self.me().await }.boxed()
    }

    fn project(self: Arc<Self>, project: ProjectPath) -> HostFuture<ProjectInfo> {
        async move {
            let found = self.api.get(self.url(&project, &[], &[])?).await?;
            Ok(ProjectInfo {
                default_branch: optional(&found["default_branch"]),
                web_url: text(&found["html_url"]),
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
        async move { Gitea::reviews(&self, project, query, cursor).await }.boxed()
    }

    fn review(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<ReviewDetail> {
        async move { Gitea::review(&self, project, number).await }.boxed()
    }

    fn comments(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        _cursor: Option<String>,
    ) -> HostFuture<Page<Comment>> {
        async move { Gitea::comments(&self, project, number).await }.boxed()
    }

    fn checks(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<Vec<Check>> {
        async move { Gitea::checks(&self, project, number).await }.boxed()
    }

    fn files(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        _cursor: Option<String>,
    ) -> HostFuture<Page<ChangedFile>> {
        async move { Gitea::files(&self, project, number).await }.boxed()
    }

    fn open_review(
        self: Arc<Self>,
        project: ProjectPath,
        source_project: Option<ProjectPath>,
        source_branch: String,
        target_branch: String,
    ) -> HostFuture<Option<ReviewLink>> {
        async move {
            Gitea::open_review(&self, project, source_project, source_branch, target_branch).await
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
            .queued(async move { Gitea::create_review(&self, project, review).await })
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
            .queued(async move { Gitea::add_comment(&self, project, number, body).await })
            .boxed()
    }

    fn add_line_comment(
        self: Arc<Self>,
        project: ProjectPath,
        number: u64,
        head: String,
        comment: LineComment,
    ) -> HostFuture<()> {
        // A line of the new file, or one the change removed.
        let old_line = match comment.new_line {
            Some(_) => 0,
            None => comment.old_line.unwrap_or(0),
        };
        let review = json!({
            "event": "COMMENT",
            "comments": [{
                "path": comment.path,
                "body": comment.body,
                "new_position": comment.new_line.unwrap_or(0),
                "old_position": old_line,
            }],
        });
        let transport = self.api.transport.clone();
        transport
            .queued(async move { self.submit_review(project, number, head, review).await })
            .boxed()
    }

    fn approve(self: Arc<Self>, project: ProjectPath, number: u64, head: String) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move {
                self.submit_review(project, number, head, json!({ "event": "APPROVED" }))
                    .await
            })
            .boxed()
    }

    fn unapprove(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { Gitea::unapprove(&self, project, number).await })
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
            .queued(async move { Gitea::merge(&self, project, number, method, head).await })
            .boxed()
    }

    fn close(self: Arc<Self>, project: ProjectPath, number: u64) -> HostFuture<()> {
        let transport = self.api.transport.clone();
        transport
            .queued(async move { Gitea::close(&self, project, number).await })
            .boxed()
    }
}
