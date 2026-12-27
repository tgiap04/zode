//! Pull requests made inside the app. `github_ui` draws and sends them, and is
//! built on this crate, so it is reached through what it registers here.

use std::collections::HashMap;
use std::rc::Rc;

pub use agent_ui::LinkedIssue;
use anyhow::{Context as _, Result, bail};
use askpass::AskPassDelegate;
use git::RemoteUrl;
use git::repository::{PushOptions, PushSettings, UpstreamTracking};
use github::BranchPullRequest;
use gpui::{App, AsyncApp, Context, Entity, Global, SharedString, Task, WeakEntity, Window};
use i18n::{mark, tr_message};
use project::Project;
use project::agent_server_store::AgentId;
use project::commit_message_generation::{
    CommitMessageRequest, PullRequestDraft, commit_message_agent_id,
    generate_pull_request_description,
};
use project::git_store::Repository;
use settings::Settings as _;
use workspace::Workspace;

use crate::branch_panel::pull_requests::PullRequestCards;
use crate::git_panel_settings::GitPanelSettings;

/// A pull request to open for the branch a repository has checked out.
pub struct PullRequestText {
    /// The branch it is for. A checkout that is on another one by the time it
    /// is opened is left alone.
    pub branch: SharedString,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// The issue the work is for, which merging it closes.
    pub issue: Option<LinkedIssue>,
}

/// A pull request that is there now, made or found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedPullRequest {
    pub number: u64,
    pub url: String,
    /// The branch already had it.
    pub was_open: bool,
}

pub trait PullRequestHost {
    /// Where a pull request of the branch checked out goes unless the user
    /// picks another place, as `owner/name`. `None` when it is not this host's.
    fn target(&self, repository: &Repository) -> Option<SharedString>;

    /// Shows the form for one. `false` when nobody is signed in, and nothing
    /// was shown.
    fn open_form(
        &self,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        issue: Option<LinkedIssue>,
        write_with_agent: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<bool>;

    /// Whether [`Self::create`] could open one for the branch checked out: that
    /// somebody is signed in, and it is not the branch to merge into.
    fn check(
        &self,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>>;

    /// Pushes what is not pushed yet, and opens one into the default branch of
    /// [`Self::target`].
    fn create(
        &self,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        text: PullRequestText,
        askpass: AskPassDelegate,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<OpenedPullRequest>>;

    /// The open or merged pull request of each of `branches` that has one.
    /// `None`, with nothing sent, unless somebody is signed in already.
    fn branch_pull_requests(
        &self,
        _workspace: &Workspace,
        _repository: &Repository,
        _branches: Vec<String>,
        _cx: &App,
    ) -> Option<Task<Result<HashMap<String, BranchPullRequest>>>> {
        None
    }

    /// Shows one of those.
    fn open_pull_request(
        &self,
        _workspace: &mut Workspace,
        _repository: Entity<Repository>,
        _number: u64,
        _window: &mut Window,
        _cx: &mut Context<Workspace>,
    ) {
    }
}

struct RegisteredHost(Rc<dyn PullRequestHost>);

impl Global for RegisteredHost {}

pub fn register_pull_request_host(host: Rc<dyn PullRequestHost>, cx: &mut App) {
    cx.set_global(RegisteredHost(host));
}

/// Drops what the worktree cards show of pull requests: whoever was signed in
/// no longer is.
pub fn forget_pull_requests(cx: &mut App) {
    PullRequestCards::forget(cx);
}

/// Puts something on the worktree cards for [`forget_pull_requests`] to drop.
#[cfg(any(test, feature = "test-support"))]
pub fn learn_pull_requests_for_test(cx: &mut App) {
    PullRequestCards::learn_for_test(cx);
}

#[cfg(any(test, feature = "test-support"))]
pub fn knows_pull_requests(cx: &App) -> bool {
    PullRequestCards::has_learnt(cx)
}

/// The host whether or not the branch checked out is one it can open a pull
/// request for.
pub(crate) fn registered_host(cx: &App) -> Option<Rc<dyn PullRequestHost>> {
    Some(cx.try_global::<RegisteredHost>()?.0.clone())
}

pub(crate) fn pull_request_host(
    repository: &Repository,
    cx: &App,
) -> Option<Rc<dyn PullRequestHost>> {
    let host = cx.try_global::<RegisteredHost>()?.0.clone();
    host.target(repository).is_some().then_some(host)
}

/// Where the branch a repository has checked out is on its remote, or goes
/// when it is pushed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteHead {
    pub remote: SharedString,
    /// Known for `origin` and `upstream` only.
    pub url: Option<String>,
    pub branch: SharedString,
    push: Option<Push>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Push {
    New,
    Commits,
}

impl RemoteHead {
    pub fn needs_push(&self) -> bool {
        self.push.is_some()
    }
}

/// A branch is taken to its own name on the remote, never to another it
/// tracks: `git checkout -b fix origin/develop` leaves `fix` tracking
/// `develop`, and pushing there would skip the review a pull request is for.
pub fn remote_head(repository: &Repository) -> Result<RemoteHead> {
    let branch = repository
        .branch
        .as_ref()
        .context(mark("No branch is checked out"))?;
    let name = branch.name();
    let tracked = branch.upstream.as_ref().and_then(|upstream| {
        let UpstreamTracking::Tracked(status) = upstream.tracking else {
            return None;
        };
        (upstream.branch_name() == Some(name)).then_some((upstream.remote_name()?, status))
    });
    let origin = repository.remote_origin_url.as_ref();
    let upstream = repository.remote_upstream_url.as_ref();
    let (remote, push) = match tracked {
        Some((remote, status)) => (remote, (status.ahead > 0).then_some(Push::Commits)),
        None if origin.is_some() => ("origin", Some(Push::New)),
        None if upstream.is_some() => ("upstream", Some(Push::New)),
        None => bail!(mark("This repository has no remote to push to")),
    };
    let url = match remote {
        "origin" => origin.cloned(),
        "upstream" => upstream.cloned(),
        _ => None,
    };
    Ok(RemoteHead {
        remote: SharedString::from(remote.to_string()),
        url,
        branch: SharedString::from(name.to_string()),
        push,
    })
}

/// The repository's path on its host. Not the host: it goes by another name in
/// some SSH setups.
fn place_in(url: &str) -> String {
    let path = match url.parse::<RemoteUrl>() {
        Ok(url) => url.path().to_string(),
        Err(_) => url.replace('\\', "/"),
    };
    let path = path.trim_matches('/');
    path.strip_suffix(".git").unwrap_or(path).to_lowercase()
}

/// Whether Git, left to itself, would take the branch where `head` says.
fn ensure_goes_to(head: &RemoteHead, settings: &PushSettings) -> Result<()> {
    if let Some(remote) = &settings.remote
        && remote.as_str() != head.remote.as_ref()
    {
        bail!(tr_message!(
            "Git is set up to push {branch} to {remote}, not to {other}. Push it once yourself first",
            branch = head.branch,
            remote,
            other = head.remote
        ));
    }
    if let Some(fetched) = &head.url
        && settings
            .urls
            .iter()
            .any(|url| place_in(url) != place_in(fetched))
    {
        bail!(tr_message!(
            "{remote} is pushed to another repository than it is fetched from. Push {branch} yourself first",
            remote = head.remote,
            branch = head.branch
        ));
    }
    Ok(())
}

/// Pushes `head` when its remote lacks some of it, or in any case when
/// `just_committed`: what is known of the branch may be from before that
/// commit. Never forced, and never another branch, whatever is checked out by
/// now.
pub async fn push_branch(
    repository: &Entity<Repository>,
    head: RemoteHead,
    just_committed: bool,
    askpass: AskPassDelegate,
    cx: &mut AsyncApp,
) -> Result<()> {
    let options = match head.push {
        None if !just_committed => return Ok(()),
        Some(Push::New) => Some(PushOptions::SetUpstream),
        None | Some(Push::Commits) => None,
    };
    let settings = repository
        .update(cx, |repository, _| {
            repository.push_settings(head.branch.to_string(), head.remote.to_string())
        })
        .await??;
    ensure_goes_to(&head, &settings)?;
    repository
        .update(cx, |repository, cx| {
            repository.push(
                head.branch.clone(),
                head.branch.clone(),
                head.remote.clone(),
                options,
                askpass,
                cx,
            )
        })
        .await??;
    Ok(())
}

/// Has the commit box's agent write a title and description from the
/// branch's changes. `None` when no agent is chosen there. Dropping the task
/// stops it.
pub fn write_pull_request_description(
    project: &WeakEntity<Project>,
    repository: Entity<Repository>,
    cx: &mut App,
) -> Option<Task<Result<PullRequestDraft>>> {
    let settings = GitPanelSettings::get_global(cx).commit_message.clone();
    let agent = commit_message_agent_id(settings.agent)?;
    let store = project.upgrade()?.read(cx).agent_server_store().clone();
    let request = CommitMessageRequest {
        agent: AgentId::new(agent),
        model: settings.model,
        instructions: None,
        include_recent_commits: false,
    };
    Some(cx.spawn(async move |cx| {
        generate_pull_request_description(repository, store, request, cx).await
    }))
}
