//! Opening a pull request for the branch a checkout is on: where it goes, the
//! push it may need first, and the request itself. The form is in
//! `create_modal`.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use askpass::AskPassDelegate;
use futures::channel::oneshot;
use git_ui::branch_panel::linked_issue;
use git_ui::pull_request_host::{
    LinkedIssue, OpenedPullRequest, PullRequestHost, PullRequestText, push_branch, remote_head,
};
use github::check_log_tail::clean_text;
use github::{
    GithubBackend, GithubError, NewPullRequest, PullRequestLink, RepositoryId, parse_github_remote,
};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, SharedString, Task, Window};
use i18n::{mark, tr};
use project::Project;
use project::git_store::Repository;
use workspace::Workspace;
use zode_actions::IssueReference;

use crate::github_view::{AuthState, DetailKey, GithubView};
use crate::github_view_session::{
    SessionStamp, current_session_backend, is_live_session, report_if_revoked,
    session_ended_message,
};
use crate::pull_requests::create_modal::CreatePullRequestDialog;
use crate::pull_requests::pr_checkout::find_checkout_target;
use crate::pull_requests::pr_detail_view::open_pull_request_detail;
use crate::untrusted_text::reveal_hidden_characters;

fn is_same(one: &RepositoryId, other: &RepositoryId) -> bool {
    one.full_name().eq_ignore_ascii_case(&other.full_name())
}

/// Where the branch checked out is on GitHub, and where it can be merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Route {
    pub head: RepositoryId,
    pub branch: String,
    /// The first is what GitHub's own page offers: the repository a fork was
    /// made from, when there is one.
    pub bases: Vec<RepositoryId>,
    pub needs_push: bool,
}

pub(crate) fn route(repository: &Repository) -> Option<Route> {
    let head = remote_head(repository).ok()?;
    let head_repository = parse_github_remote(head.url.as_deref()?)?;
    let mut bases: Vec<RepositoryId> = Vec::new();
    for url in [
        &repository.remote_upstream_url,
        &repository.remote_origin_url,
    ] {
        if let Some(base) = url.as_deref().and_then(parse_github_remote)
            && !bases.iter().any(|known| is_same(known, &base))
        {
            bases.push(base);
        }
    }
    Some(Route {
        head: head_repository,
        branch: head.branch.to_string(),
        bases,
        needs_push: head.needs_push(),
    })
}

impl Route {
    /// Whether this would merge a branch into itself.
    pub(crate) fn is_own_base(&self, base: &RepositoryId, base_branch: &str) -> bool {
        is_same(&self.head, base) && self.branch == base_branch
    }

    /// Puts `base` first, if it is one of the places the branch can go.
    pub(crate) fn prefer(&mut self, base: &RepositoryId) {
        if let Some(index) = self.bases.iter().position(|known| is_same(known, base)) {
            self.bases[..=index].rotate_right(1);
        }
    }

    /// Whether opening a pull request would first push to the branch everyone
    /// starts from, given the default branch of the repository it is in.
    pub(crate) fn pushes_to_default(&self, default_branch: &str) -> bool {
        self.needs_push && self.branch == default_branch
    }

    /// How GitHub is told which branch it is, and in which repository when the
    /// owner alone does not say.
    fn head_for(&self, base: &RepositoryId) -> (String, Option<String>) {
        if is_same(&self.head, base) {
            return (self.branch.clone(), None);
        }
        let owner = self.head.owner();
        let repository = owner
            .eq_ignore_ascii_case(base.owner())
            .then(|| self.head.name().to_string());
        (format!("{owner}:{}", self.branch), repository)
    }
}

/// Why a branch that is its repository's default one is not pushed.
pub(crate) fn default_branch_problem(route: &Route) -> String {
    tr!(
        "{branch} is the default branch of {head}, and Zode does not push to it for a pull request. Make a \
         branch for the change first.",
        branch = route.branch,
        head = route.head
    )
}

/// The words after which GitHub closes an issue on merging.
const CLOSING_WORDS: [&str; 9] = [
    "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
];

/// How a pull request in `base` names `issue`.
pub(crate) fn issue_reference(issue: &LinkedIssue, base: &RepositoryId) -> String {
    match &issue.reference {
        IssueReference::GitHub { repository, number }
            if repository.eq_ignore_ascii_case(&base.full_name()) =>
        {
            format!("#{number}")
        }
        reference => full_reference(reference),
    }
}

fn full_reference(reference: &IssueReference) -> String {
    match reference {
        IssueReference::GitHub { repository, number } => format!("{repository}#{number}"),
        IssueReference::Tracker { key, .. } => clean_text(key),
    }
}

/// Whether merging a pull request on GitHub can close `issue`.
pub(crate) fn can_close(issue: &LinkedIssue) -> bool {
    matches!(issue.reference, IssueReference::GitHub { .. })
}

/// Where `body`, in lowercase, names `issue`.
fn mentions(body: &str, issue: &LinkedIssue, base: &RepositoryId) -> Vec<usize> {
    let full = full_reference(&issue.reference);
    [issue_reference(issue, base), full, issue.url.clone()]
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .flat_map(|name| {
            body.match_indices(&name)
                .filter(|(start, _)| {
                    // `#12` is not in `#123`, nor in `octo/other#12`.
                    let is_part_of_name = |character: char| {
                        character.is_ascii_alphanumeric() || "-_./".contains(character)
                    };
                    !body[start + name.len()..].starts_with(|next: char| next.is_ascii_digit())
                        && !body[..*start].ends_with(is_part_of_name)
                })
                .map(|(start, _)| start)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `body` without its comments and code, in which GitHub reads no references.
fn without_comments_and_code(body: &str) -> String {
    let mut rest = body;
    let mut shown = String::new();
    while let Some((before, comment)) = rest.split_once("<!--") {
        shown.push_str(before);
        rest = comment.split_once("-->").map_or("", |(_, after)| after);
    }
    shown.push_str(rest);

    let mut text = String::new();
    let mut is_code = false;
    for line in shown.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            is_code = !is_code;
        } else if !is_code {
            // Every second part is between backticks.
            text.extend(line.split('`').step_by(2));
            text.push('\n');
        }
    }
    text
}

/// Whether merging a pull request with `body` into `base` may close `issue`.
/// Also true of a few ways to write it that GitHub might pass over.
pub(crate) fn closes(body: &str, issue: &LinkedIssue, base: &RepositoryId) -> bool {
    if !can_close(issue) {
        return false;
    }
    let body = body.to_ascii_lowercase();
    mentions(&body, issue, base).into_iter().any(|start| {
        let before = body[..start].trim_end();
        let before = before.strip_suffix(':').unwrap_or(before);
        let word = before
            .rsplit(|character: char| !character.is_alphanumeric())
            .next();
        word.is_some_and(|word| CLOSING_WORDS.contains(&word))
    })
}

/// `body` with the line that ties the pull request to `issue`, unless what is
/// asked for is in it already. One GitHub cannot close is only referred to, by
/// its key: the tracker's address is not for whoever reads the repository.
pub(crate) fn body_with_issue(
    body: &str,
    issue: &LinkedIssue,
    close: bool,
    base: &RepositoryId,
) -> String {
    let close = close && can_close(issue);
    let is_there = if close {
        without_comments_and_code(body)
            .lines()
            .any(|line| closes(line, issue, base))
    } else {
        !mentions(&body.to_ascii_lowercase(), issue, base).is_empty()
    };
    if is_there {
        return body.to_string();
    }
    let reference = issue_reference(issue, base);
    let word = if close { "Fixes" } else { "Refs" };
    let body = body.trim_end();
    let gap = if body.is_empty() { "" } else { "\n\n" };
    format!("{body}{gap}{word} {reference}\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Created(PullRequestLink),
    /// The branch had one into the same base, which was left as it is.
    AlreadyOpen(PullRequestLink),
}

/// The open pull request from `route`'s branch into `base_branch`.
pub(crate) async fn existing(
    backend: &Arc<dyn GithubBackend>,
    route: &Route,
    base: &RepositoryId,
    base_branch: &str,
) -> Result<Option<PullRequestLink>, GithubError> {
    let open = backend
        .open_pull_requests_for(base, &route.head, &route.branch)
        .await?;
    Ok(open.into_iter().find(|link| link.base == base_branch))
}

/// Pushes what is not pushed and opens the pull request, or gives the one
/// that is there. `route` is what the user was shown: a branch switched since,
/// or a remote pointed elsewhere, is not used in its place.
pub(crate) async fn send(
    signed_in: SignedIn,
    repository: Entity<Repository>,
    route: Route,
    base: RepositoryId,
    pull_request: NewPullRequest,
    askpass: AskPassDelegate,
    cx: &mut AsyncApp,
) -> Result<Sent> {
    let backend = signed_in.backend;
    if let Some(found) = existing(&backend, &route, &base, &pull_request.base).await? {
        return Ok(Sent::AlreadyOpen(found));
    }
    let (head, current) = repository.read_with(cx, |repository, _| {
        anyhow::Ok((remote_head(repository)?, self::route(repository)))
    })?;
    if head.branch != route.branch {
        bail!(
            "The checkout is on {} now, not on {}. Open the form again for it.",
            head.branch,
            route.branch
        );
    }
    let Some(current) = current.filter(|current| is_same(&current.head, &route.head)) else {
        bail!(
            "The branch does not go to {} any more. Open the form again.",
            route.head
        );
    };
    if current.needs_push {
        let default_branch = backend.default_branch(&current.head).await?;
        if current.pushes_to_default(&default_branch) {
            bail!(default_branch_problem(&current));
        }
    }
    push_branch(&repository, head, false, askpass, cx).await?;
    // The push may have waited for a password while the user signed out.
    if !cx.update(|cx| is_live_session(&signed_in.session, cx)) {
        bail!(session_ended_message("dialog"));
    }
    let (head, head_repository) = route.head_for(&base);
    let pull_request = NewPullRequest {
        head,
        head_repository,
        ..pull_request
    };
    let base_branch = pull_request.base.clone();
    match backend.create_pull_request(&base, pull_request).await {
        Ok(link) => Ok(Sent::Created(link)),
        // GitHub may have made it before the answer was lost.
        Err(error @ GithubError::OutcomeUnknown { .. }) => {
            match existing(&backend, &route, &base, &base_branch).await {
                Ok(Some(link)) => Ok(Sent::Created(link)),
                _ => Err(error.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// What a form writes with. The GitHub tab holds the sign-in; when none is
/// open, `holder` stands for it until something needs the tab.
#[derive(Clone)]
pub(crate) struct SignedIn {
    pub backend: Arc<dyn GithubBackend>,
    pub session: SessionStamp,
    pub holder: Option<Entity<GithubView>>,
}

/// The workspace's sign-in, looked for as the GitHub tab does when it opens.
/// `None` when there is none.
pub(crate) fn signed_in(workspace: &Entity<Workspace>, cx: &mut App) -> Task<Option<SignedIn>> {
    if let Some((backend, session)) = current_session_backend(workspace.read(cx), cx) {
        return Task::ready(Some(SignedIn {
            backend,
            session,
            holder: None,
        }));
    }
    let open = workspace.read(cx).items_of_type::<GithubView>(cx).next();
    let is_open = open.is_some();
    let view = open.unwrap_or_else(|| {
        let project = workspace.read(cx).project().clone();
        cx.new(|cx| {
            let mut view = GithubView::new(project, cx);
            view.connect(cx);
            view
        })
    });
    let (settled, wait) = oneshot::channel();
    let mut settled = Some(settled);
    let subscription = cx.observe(&view, move |view, cx| {
        if !matches!(view.read(cx).auth(), AuthState::Checking)
            && let Some(settled) = settled.take()
        {
            settled.send(()).ok();
        }
    });
    cx.spawn(async move |cx| {
        if view.read_with(cx, |view, _| matches!(view.auth(), AuthState::Checking)) {
            wait.await.ok();
        }
        drop(subscription);
        let (backend, session) = view.read_with(cx, |view, _| {
            let AuthState::SignedIn(session) = view.auth() else {
                return None;
            };
            Some((session.backend.clone(), view.session_stamp()?))
        })?;
        Some(SignedIn {
            backend,
            session,
            holder: (!is_open).then_some(view),
        })
    })
}

const NOT_SIGNED_IN: &str = mark("Sign in to GitHub in Zode's GitHub tab first");

/// Ends the sign-in everywhere when GitHub says it is no longer good.
fn report_failure<T>(result: &Result<T>, signed_in: &SignedIn, cx: &mut AsyncApp) {
    if let Err(error) = result
        && let Some(error) = error.downcast_ref::<GithubError>()
    {
        cx.update(|cx| report_if_revoked(error, &signed_in.session, cx));
    }
}

/// The form to show.
struct FormRequest {
    repository: Entity<Repository>,
    /// Offered first, when the branch can go there.
    base: Option<RepositoryId>,
    issue: Option<LinkedIssue>,
    write_with_agent: bool,
}

/// `false` when nobody is signed in, or the branch is not on GitHub.
fn open_form(
    workspace: Entity<Workspace>,
    asked: FormRequest,
    window: &mut Window,
    cx: &mut App,
) -> Task<bool> {
    let signed_in = signed_in(&workspace, cx);
    window.spawn(cx, async move |cx| {
        let Some(signed_in) = signed_in.await else {
            return false;
        };
        cx.update(|window, cx| {
            let Some(mut route) = route(asked.repository.read(cx)) else {
                return false;
            };
            if let Some(base) = &asked.base {
                route.prefer(base);
            }
            workspace.update(cx, |workspace, cx| {
                // Asked for twice while the sign-in was looked for: a second
                // toggle would close the first one's form.
                if workspace
                    .active_modal::<CreatePullRequestDialog>(cx)
                    .is_some()
                {
                    return;
                }
                let handle = cx.entity().downgrade();
                let project = workspace.project().clone();
                workspace.toggle_modal(window, cx, |window, cx| {
                    let mut dialog = CreatePullRequestDialog::new(
                        signed_in,
                        handle,
                        project,
                        asked.repository,
                        route,
                        asked.issue,
                        window,
                        cx,
                    );
                    if asked.write_with_agent && !dialog.has_draft() {
                        dialog.write_with_agent(window, cx);
                    }
                    dialog
                });
            });
            true
        })
        .unwrap_or(false)
    })
}

/// The repository branches are pushed to, and the one their pull requests are
/// opened in: the same unless there is a fork's `upstream`.
fn head_and_base(repository: &Repository) -> Option<(RepositoryId, RepositoryId)> {
    let parse = |url: &Option<String>| url.as_deref().and_then(parse_github_remote);
    let origin = parse(&repository.remote_origin_url);
    let upstream = parse(&repository.remote_upstream_url);
    let head = origin.clone().or_else(|| upstream.clone())?;
    Some((head, upstream.or(origin)?))
}

/// Registered with `git_ui`, whose "Create Pull Request" asks for the form.
pub(crate) struct GithubPullRequests;

impl PullRequestHost for GithubPullRequests {
    fn target(&self, repository: &Repository) -> Option<SharedString> {
        let base = route(repository)?.bases.into_iter().next()?;
        Some(base.to_string().into())
    }

    fn branch_pull_requests(
        &self,
        workspace: &Workspace,
        repository: &Repository,
        branches: Vec<String>,
        cx: &App,
    ) -> Option<Task<Result<HashMap<String, github::BranchPullRequest>>>> {
        let (head, base) = head_and_base(repository)?;
        // Only a tab already signed in: nothing here signs anybody in.
        let (backend, session) = current_session_backend(workspace, cx)?;
        let lookup = backend.branch_pull_requests(&base, &head, branches);
        Some(cx.spawn(async move |cx| {
            let found = lookup.await;
            if let Err(error) = &found {
                cx.update(|cx| report_if_revoked(error, &session, cx));
            }
            Ok(found?
                .into_iter()
                .map(|(branch, mut pull_request)| {
                    pull_request.title = reveal_hidden_characters(&pull_request.title).into_owned();
                    (branch, pull_request)
                })
                .collect())
        }))
    }

    fn open_pull_request(
        &self,
        workspace: &mut Workspace,
        repository: Entity<Repository>,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some((_, base)) = head_and_base(repository.read(cx)) else {
            return;
        };
        match current_session_backend(workspace, cx) {
            Some((backend, session)) => {
                let key = DetailKey {
                    repository: base,
                    number,
                };
                open_pull_request_detail(workspace, backend, session, key, window, cx);
            }
            // The tab was closed since the card was drawn.
            None => cx.open_url(&format!(
                "https://github.com/{}/pull/{number}",
                base.full_name()
            )),
        }
    }

    fn open_form(
        &self,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        issue: Option<LinkedIssue>,
        write_with_agent: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<bool> {
        let asked = FormRequest {
            repository,
            base: None,
            issue,
            write_with_agent,
        };
        open_form(workspace, asked, window, cx)
    }

    fn check(
        &self,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let signed_in = signed_in(&workspace, cx);
        cx.spawn(async move |cx| {
            let signed_in = signed_in.await.context(NOT_SIGNED_IN)?;
            let checked = destination(&signed_in, &repository, cx).await.map(|_| ());
            report_failure(&checked, &signed_in, cx);
            checked
        })
    }

    fn create(
        &self,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        text: PullRequestText,
        askpass: AskPassDelegate,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<OpenedPullRequest>> {
        let signed_in = signed_in(&workspace, cx);
        cx.spawn(async move |cx| {
            let signed_in = signed_in.await.context(NOT_SIGNED_IN)?;
            let sent = create(&signed_in, repository, text, askpass, cx).await;
            report_failure(&sent, &signed_in, cx);
            sent
        })
    }
}

/// Shows the form for the project's checkout of `repository`. `false` when it
/// has none.
pub(crate) fn open_form_for_checkout(
    project: &Entity<Project>,
    repository: &RepositoryId,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some((checkout, _)) = find_checkout_target(project.read(cx), repository, cx) else {
        return false;
    };
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return false;
    };
    if project.read(cx).is_via_collab() || route(checkout.read(cx)).is_none() {
        return false;
    }
    let project = project.clone();
    let base = Some(repository.clone());
    // Past the click, which holds the tab the sign-in is read from.
    window.defer(cx, move |window, cx| {
        let issue = linked_issue(&project, &checkout, cx);
        let asked = FormRequest {
            repository: checkout,
            base,
            issue,
            write_with_agent: false,
        };
        open_form(workspace, asked, window, cx).detach();
    });
    true
}

/// Where the branch checked out goes and what it is merged into there, unless
/// it is that branch itself.
pub(crate) async fn destination(
    signed_in: &SignedIn,
    repository: &Entity<Repository>,
    cx: &mut AsyncApp,
) -> Result<(Route, RepositoryId, String)> {
    let route = repository
        .read_with(cx, |repository, _| route(repository))
        .context("The branch's remote is not on GitHub")?;
    let base = route
        .bases
        .first()
        .cloned()
        .context("The branch's remote is not on GitHub")?;
    let base_branch = signed_in.backend.default_branch(&base).await?;
    if route.is_own_base(&base, &base_branch) {
        bail!("{base_branch} is the branch it would be merged into; make a branch first");
    }
    // A fork's own too: what is about to be committed is pushed there.
    if !is_same(&route.head, &base)
        && signed_in.backend.default_branch(&route.head).await? == route.branch
    {
        bail!(default_branch_problem(&route));
    }
    if !cx.update(|cx| is_live_session(&signed_in.session, cx)) {
        bail!(session_ended_message("dialog"));
    }
    Ok((route, base, base_branch))
}

async fn create(
    signed_in: &SignedIn,
    repository: Entity<Repository>,
    text: PullRequestText,
    askpass: AskPassDelegate,
    cx: &mut AsyncApp,
) -> Result<OpenedPullRequest> {
    let (route, base, base_branch) = destination(signed_in, &repository, cx).await?;
    if route.branch != text.branch.as_ref() {
        bail!(
            "The checkout is on {} now, not on {}",
            route.branch,
            text.branch
        );
    }
    let body = match &text.issue {
        Some(issue) => body_with_issue(&text.body, issue, true, &base),
        None => text.body,
    };
    let pull_request = NewPullRequest {
        title: text.title,
        body,
        head: String::new(),
        head_repository: None,
        base: base_branch,
        draft: text.draft,
    };
    let signed_in = signed_in.clone();
    let sent = send(
        signed_in,
        repository,
        route,
        base,
        pull_request,
        askpass,
        cx,
    )
    .await?;
    let (link, was_open) = match sent {
        Sent::Created(link) => (link, false),
        Sent::AlreadyOpen(link) => (link, true),
    };
    Ok(OpenedPullRequest {
        number: link.number,
        url: link.url,
        was_open,
    })
}
