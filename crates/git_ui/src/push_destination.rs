//! Where a push of a branch goes when it tracks a remote branch of another
//! name, as `git checkout -b fix origin/main` leaves it.

use anyhow::Result;
use git::repository::{PushOptions, pull_request_branch};
use gpui::{AsyncWindowContext, Entity, PromptButton, PromptLevel};
use i18n::{t, tr};
use project::git_store::Repository;
use util::ResultExt as _;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PushDestination {
    pub(crate) remote: String,
    pub(crate) branch: String,
    pub(crate) options: Option<PushOptions>,
}

/// Asks before `branch` is pushed to a remote branch of another name, unless
/// Git itself is set up to push it there. `None` when the user called it off.
pub(crate) async fn confirm(
    repository: &Entity<Repository>,
    branch: &str,
    planned: PushDestination,
    cx: &mut AsyncWindowContext,
) -> Result<Option<PushDestination>> {
    if planned.branch == branch {
        return Ok(Some(planned));
    }
    let PushDestination {
        remote,
        branch: remote_branch,
        options,
    } = &planned;
    // Not being able to tell is a reason to ask.
    let push_ref = repository
        .update(cx, |repository, _| {
            repository.push_settings(branch.to_string(), remote.clone())
        })
        .await?
        .log_err()
        .and_then(|settings| settings.push_ref);
    if push_ref.as_deref() == Some(format!("refs/remotes/{remote}/{remote_branch}").as_str()) {
        return Ok(Some(planned));
    }

    let default_branch = repository
        .update(cx, |repository, _| repository.default_branch(false))
        .await?
        .log_err()
        .flatten();

    let force = matches!(options, Some(PushOptions::Force));
    let [first, second] = choices(
        &planned,
        branch,
        default_branch.as_ref().map(|name| name.as_ref()),
        force,
    );
    let answer = cx.prompt(
        PromptLevel::Warning,
        &if force {
            tr!(
                "Force push {branch} to {remote}/{remote_branch}?",
                branch,
                remote,
                remote_branch
            )
        } else {
            tr!(
                "Push {branch} to {remote}/{remote_branch}?",
                branch,
                remote,
                remote_branch
            )
        },
        Some(&tr!(
            "{branch} tracks {remote}/{remote_branch}, a branch of another name, and its commits \
             would go there. Pushing to {remote}/{branch} instead makes that the branch it tracks.",
            branch,
            remote,
            remote_branch
        )),
        &[
            PromptButton::new(first.0),
            PromptButton::new(second.0),
            PromptButton::cancel(t("Cancel")),
        ],
    );
    Ok(match answer.await.ok() {
        Some(0) => Some(first.1),
        Some(1) => Some(second.1),
        _ => None,
    })
}

/// The branch's own name on the remote and the branch it tracks, the likelier
/// first: that is what a stray Return takes, so it is never the branch
/// everybody's work ends up in.
fn choices(
    planned: &PushDestination,
    branch: &str,
    default_branch: Option<&str>,
    force: bool,
) -> [(String, PushDestination); 2] {
    let remote = &planned.remote;
    let own_name = (
        tr!("Push to {remote}/{branch}", remote, branch),
        PushDestination {
            remote: remote.clone(),
            branch: branch.to_string(),
            options: Some(PushOptions::SetUpstream),
        },
    );
    let tracked = (
        if force {
            tr!(
                "Force push to {remote}/{branch}",
                remote,
                branch = planned.branch
            )
        } else {
            tr!("Push to {remote}/{branch}", remote, branch = planned.branch)
        },
        planned.clone(),
    );
    let is_default = default_branch == Some(planned.branch.as_str())
        || matches!(planned.branch.as_str(), "main" | "master");
    if !is_default && pull_request_branch(branch) == Some(planned.branch.as_str()) {
        [tracked, own_name]
    } else {
        [own_name, tracked]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_branch_of_a_checked_out_pull_request_comes_first() {
        for (branch, tracked, first) in [
            ("pr-12-login", "login", "Push to origin/login"),
            (
                "pr-12-login-page",
                "login-page",
                "Push to origin/login-page",
            ),
            ("login", "main", "Push to origin/login"),
            ("pr-12-login", "main", "Push to origin/pr-12-login"),
            ("pr-x-login", "login", "Push to origin/pr-x-login"),
            ("pr-12-main", "main", "Push to origin/pr-12-main"),
            ("pr-12-develop", "develop", "Push to origin/pr-12-develop"),
        ] {
            let planned = PushDestination {
                remote: "origin".into(),
                branch: tracked.into(),
                options: None,
            };
            let choices = choices(&planned, branch, Some("develop"), false);
            assert_eq!(choices[0].0, first);
            for (label, destination) in choices {
                assert_eq!(label, format!("Push to origin/{}", destination.branch));
                let is_own = destination.branch == branch;
                assert_eq!(destination.options.is_some(), is_own, "{label}");
            }
        }
    }
}
