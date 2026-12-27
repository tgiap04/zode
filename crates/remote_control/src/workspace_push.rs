//! Where a push of the branch checked out goes, which a paired device is shown
//! and names back, and the push itself.
//!
//! A branch made from `origin/main` tracks it, and a plain `git push` refuses
//! to push it there. So does this: the branch goes to its own name unless Git
//! is told otherwise, and what it tracks is never where it goes for want of a
//! better answer.

use std::collections::HashMap;

use anyhow::Result;
use git::repository::pull_request_branch;
use gpui::{AsyncApp, Entity};
use project::git_store::Repository;
use remote_relay_protocol::workspace_error;

use crate::{
    file_browse::BrowseError,
    workspace_changes::{changed_since, refused},
    workspace_git::Git,
};

/// A branch of a remote, for the branch checked out here.
struct Destination {
    branch: String,
    remote: String,
    remote_branch: String,
    /// The branch tracks nothing yet, so the push makes it track this.
    is_first: bool,
}

impl Destination {
    /// As Git writes it, which is how a device shows it: `origin/feature`.
    fn shown(&self) -> String {
        format!("{}/{}", self.remote, self.remote_branch)
    }
}

fn no_remote() -> BrowseError {
    BrowseError::new(
        workspace_error::REFUSED,
        "This repository has no remote to push to.",
    )
}

fn needs_computer(message: &str) -> BrowseError {
    BrowseError::new(workspace_error::NEEDS_COMPUTER, message)
}

/// What the configuration says of pushing, by name. The last of several counts,
/// as it does to Git.
async fn settings(git: &Git) -> Result<HashMap<String, String>> {
    let output = git
        .look(&[
            "config",
            "--null",
            "--get-regexp",
            r"^(push\.default|remote\.pushdefault|branch\..*\.(remote|pushremote|merge))$",
        ])
        .await?;
    // There being none is a failure to `git config`, one that says nothing.
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_terminator('\0')
        .filter_map(|setting| setting.split_once('\n'))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect())
}

fn branch_name(reference: &str) -> Option<&str> {
    reference.strip_prefix("refs/heads/")
}

async fn destination(git: &Git, branch: &str) -> Result<Destination, BrowseError> {
    let failed = |error: anyhow::Error| refused(&error);
    let reference = format!("refs/heads/{branch}");
    let format = "--format=%(push:remotename)%00%(push:remoteref)";
    let list_remotes = ["remote"];
    let look_up_push = ["for-each-ref", format, reference.as_str()];
    let (remotes, settings, pushes) = futures::try_join!(
        git.read(&list_remotes),
        settings(git),
        git.read(&look_up_push),
    )
    .map_err(failed)?;
    let remotes = String::from_utf8_lossy(&remotes).into_owned();
    let remotes: Vec<&str> = remotes.lines().collect();
    let of_branch = |name: &str| settings.get(&format!("branch.{branch}.{name}"));
    let is_known = |remote: &&String| remotes.contains(&remote.as_str());

    let tracked_remote = of_branch("remote");
    let push_remote = of_branch("pushremote").or_else(|| settings.get("remote.pushdefault"));
    let remote = match push_remote {
        Some(remote) if is_known(&remote) => remote.clone(),
        // An address, say, which a device cannot be shown as a place it knows.
        Some(_) => {
            return Err(needs_computer(
                "This branch is pushed to a remote that has no name here. Do this on the computer.",
            ));
        }
        None => match (tracked_remote.filter(is_known), remotes.as_slice()) {
            (Some(remote), _) => remote.clone(),
            (None, [only]) => only.to_string(),
            (None, []) => return Err(no_remote()),
            (None, _) => {
                return Err(needs_computer(
                    "There is more than one remote. Push this branch once on the computer first.",
                ));
            }
        },
    };

    // What the remote's own `push` setting makes of the branch.
    let pushes = String::from_utf8_lossy(&pushes).into_owned();
    let mapped = pushes
        .trim_end()
        .split_once('\0')
        .filter(|(name, reference)| *name == remote && !reference.is_empty())
        .map(|(_, reference)| reference);
    let tracked = of_branch("merge").and_then(|reference| branch_name(reference));
    let pushes_to_tracked = matches!(
        settings.get("push.default").map(String::as_str),
        Some("upstream" | "tracking")
    );
    let remote_branch = match mapped {
        Some(reference) => branch_name(reference)
            .ok_or_else(|| {
                needs_computer(
                    "This branch is not pushed to a branch here. Do this on the computer.",
                )
            })?
            .to_string(),
        None => match tracked {
            Some(tracked) if pushes_to_tracked => {
                if tracked_remote != Some(&remote) {
                    return Err(needs_computer(
                        "This branch tracks a branch of another remote than it is pushed to. Do this on the computer.",
                    ));
                }
                tracked.to_string()
            }
            // It would make a branch beside the pull request's.
            Some(tracked) if pull_request_branch(branch) == Some(tracked) => {
                return Err(needs_computer(&format!(
                    "This branch is a pull request's, whose own branch is {remote}/{tracked}. \
                     Push it on the computer, which can push it there."
                )));
            }
            _ => branch.to_string(),
        },
    };
    Ok(Destination {
        branch: branch.to_string(),
        remote,
        remote_branch,
        is_first: of_branch("merge").is_none(),
    })
}

/// Where a push of `branch` goes, or `None` when a push would be refused.
pub(crate) async fn shown_destination(git: &Git, branch: &str) -> Option<String> {
    match destination(git, branch).await {
        Ok(destination) => Some(destination.shown()),
        Err(error) => {
            log::debug!("a push from a device would be refused: {}", error.message);
            None
        }
    }
}

/// Pushes the branch checked out to `shown`, if that is where it still goes.
/// Never by force.
pub(crate) async fn push(
    git: Git,
    repository: &Entity<Repository>,
    shown: Option<String>,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    let branch = repository
        .read_with(cx, |repository, _| {
            Some(repository.branch.as_ref()?.name().to_string())
        })
        .ok_or_else(|| BrowseError::new(workspace_error::REFUSED, "No branch is checked out."))?;
    let destination = destination(&git, &branch).await?;
    if shown != Some(destination.shown()) {
        return Err(changed_since(&format!(
            "the branch is now pushed to {}",
            destination.shown()
        )));
    }
    git.in_turn(repository, "git push", cx, async move |writing| {
        let refspec = format!(
            "refs/heads/{}:refs/heads/{}",
            destination.branch, destination.remote_branch
        );
        let mut args = vec!["push"];
        if destination.is_first {
            args.push("--set-upstream");
        }
        args.extend([destination.remote.as_str(), refspec.as_str()]);
        writing.run(&args).await
    })
    .await
}
