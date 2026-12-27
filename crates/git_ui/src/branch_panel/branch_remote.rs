//! Fetch, pull and push for one local branch, from its row's menu.
//!
//! The rows list branches no checkout has out, so a pull cannot merge: a merge
//! needs a working tree. It fetches the branch's remote and moves the branch
//! up to what it tracks only when that is a fast-forward, the way
//! `git fetch origin feature:feature` would, and refuses otherwise.

use anyhow::{Context as _, anyhow};
use git::repository::{Branch, FetchOptions, Remote, UpstreamTracking};
use gpui::{Task, Window};
use i18n::{tr, tr_message};
use project::git_store::RepositoryId;
use ui::prelude::*;

use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::remote::{RemoteOp, report_success};
use crate::git_panel::show_error_toast;
use crate::remote_output::RemoteAction;

/// What a pull may do to a branch that is not checked out.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FastForward {
    /// Move the branch to this commit of its upstream.
    To(SharedString),
    UpToDate,
    /// The branch has commits its upstream does not, so only a merge or a
    /// rebase in a checkout can bring the two together.
    Diverged {
        ahead: u32,
    },
    NoUpstream,
    /// The upstream is gone from the remote, or was not read.
    UpstreamMissing,
}

impl FastForward {
    /// Why the pull failed, when it did; nothing to do is not a failure.
    pub(crate) fn refusal(&self, branch: &str) -> Option<String> {
        match self {
            FastForward::To(_) | FastForward::UpToDate => None,
            FastForward::Diverged { ahead } => Some(tr!(
                "{branch} has {ahead} commit(s) its remote does not, so it cannot be fast-forwarded. Switch to it to merge.",
                branch,
                ahead
            )),
            FastForward::NoUpstream => Some(tr!("{branch} has no upstream to pull from.", branch)),
            FastForward::UpstreamMissing => Some(tr!(
                "The branch {branch} tracks is gone from its remote.",
                branch
            )),
        }
    }
}

/// Decides, from a fresh `git branch` listing taken after the fetch, whether
/// the local `branch` can move to its upstream without losing a commit.
pub(crate) fn fast_forward_target(branch: &str, branches: &[Branch]) -> FastForward {
    let local_ref = format!("refs/heads/{branch}");
    let Some(local) = branches
        .iter()
        .find(|candidate| candidate.ref_name.as_ref() == local_ref)
    else {
        return FastForward::NoUpstream;
    };
    let Some(upstream) = &local.upstream else {
        return FastForward::NoUpstream;
    };
    let UpstreamTracking::Tracked(status) = upstream.tracking else {
        return FastForward::UpstreamMissing;
    };
    if status.ahead > 0 {
        return FastForward::Diverged {
            ahead: status.ahead,
        };
    }
    if status.behind == 0 {
        return FastForward::UpToDate;
    }
    branches
        .iter()
        .find(|candidate| candidate.ref_name == upstream.ref_name)
        .and_then(|remote| remote.most_recent_commit.as_ref())
        .map_or(FastForward::UpstreamMissing, |commit| {
            FastForward::To(commit.sha.clone())
        })
}

/// The checkout that has `local_ref` out, if any does.
fn checkout_with_branch<'a>(
    local_ref: &str,
    worktrees: &'a [git::repository::Worktree],
) -> Option<&'a std::path::Path> {
    worktrees
        .iter()
        .find(|worktree| worktree.ref_name.as_ref().map(|name| name.as_ref()) == Some(local_ref))
        .map(|worktree| worktree.path.as_path())
}

impl BranchPanel {
    /// The local branch the row stands for, as the last listing read it.
    fn local_branch(&self, id: RepositoryId, branch: &str) -> Option<Branch> {
        self.repos
            .iter()
            .find(|repo| repo.id == id)?
            .local_branches
            .iter()
            .find(|candidate| candidate.name() == branch)
            .cloned()
    }

    /// Whether `branch` tracks a remote: fetching and pulling need one.
    pub(crate) fn branch_has_upstream(&self, id: RepositoryId, branch: &str) -> bool {
        self.local_branch(id, branch)
            .and_then(|branch| branch.upstream)
            .is_some_and(|upstream| upstream.is_remote())
    }

    pub(crate) fn run_branch_op(
        &mut self,
        id: RepositoryId,
        branch: String,
        op: RemoteOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_running(op) {
            return;
        }
        let (Some(repo), Some(local)) = (self.repository(id, cx), self.local_branch(id, &branch))
        else {
            return;
        };
        let task = match op {
            RemoteOp::Fetch | RemoteOp::Pull => {
                let Some(remote) = local
                    .upstream
                    .as_ref()
                    .and_then(|upstream| upstream.remote_name())
                    .map(|name| Remote {
                        name: name.to_string().into(),
                    })
                else {
                    return;
                };
                let listed_tip = local
                    .most_recent_commit
                    .as_ref()
                    .map(|commit| commit.sha.to_string());
                self.spawn_branch_fetch(
                    repo,
                    branch,
                    listed_tip,
                    remote,
                    op == RemoteOp::Pull,
                    window,
                    cx,
                )
            }
            RemoteOp::Push => {
                let Some(task) = self.spawn_push(repo, Some(local), window, cx) else {
                    return;
                };
                task
            }
        };
        self.track_remote_op(op, task, cx);
    }

    /// `listed_tip` is the commit the row showed for `branch` when the pull
    /// was asked for: a branch that has moved since is left alone.
    fn spawn_branch_fetch(
        &self,
        repo: gpui::Entity<project::git_store::Repository>,
        branch: String,
        listed_tip: Option<String>,
        remote: Remote,
        then_fast_forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        let askpass = self.askpass(
            if then_fast_forward {
                "git pull"
            } else {
                "git fetch"
            },
            window,
            cx,
        );
        let workspace = self.workspace.clone();
        let guarded_update = self
            .git_store(cx)
            .is_some_and(|git_store| git_store.read(cx).is_local());
        cx.spawn(async move |panel, cx| {
            let output = repo
                .update(cx, |repo, cx| {
                    repo.fetch(FetchOptions::Remote(remote.clone()), askpass, cx)
                })
                .await??;
            if !then_fast_forward {
                report_success(
                    panel,
                    workspace,
                    &repo,
                    RemoteAction::Fetch(Some(remote)),
                    output,
                    cx,
                );
                return Ok(());
            }

            let branches = repo.update(cx, |repo, _| repo.branches()).await??;
            match fast_forward_target(&branch, &branches) {
                FastForward::To(commit) => {
                    let local_ref = format!("refs/heads/{branch}");
                    let tip = branches
                        .iter()
                        .find(|candidate| candidate.ref_name.as_ref() == local_ref)
                        .and_then(|local| local.most_recent_commit.as_ref())
                        .map(|commit| commit.sha.to_string())
                        .with_context(|| tr_message!("{branch} has no commit to move from", branch))?;
                    // The fetch can take long enough for the branch to get a
                    // commit, or be checked out, meanwhile.
                    if listed_tip.as_ref().is_some_and(|listed| *listed != tip) {
                        return Err(anyhow!(
                            tr_message!("{branch} moved while its remote was being fetched, so it was left where it is. Pull again to fast-forward it.", branch)));
                    }
                    let worktrees = repo.update(cx, |repo, _| repo.worktrees()).await??;
                    if let Some(checkout) = checkout_with_branch(&local_ref, &worktrees) {
                        return Err(anyhow!(
                            tr_message!("{branch} is checked out at {checkout}, so moving it here would leave that checkout's files behind its branch. Pull there instead.", branch, checkout = checkout.display())));
                    }
                    let update = repo.update(cx, |repo, _| {
                        if guarded_update {
                            repo.update_ref_from(local_ref, commit.to_string(), tip)
                        } else {
                            // The remote request carries no old value: the
                            // re-reads just above are the guard there.
                            repo.update_ref(local_ref, commit.to_string())
                        }
                    });
                    update.await?.with_context(|| {
                        format!(
                            "{branch} was not moved to its upstream: it changed after the fetch"
                        )
                    })?;
                }
                FastForward::UpToDate => {}
                refused => {
                    return Err(anyhow!(refused.refusal(&branch).unwrap_or_default()));
                }
            }
            report_success(
                panel,
                workspace,
                &repo,
                RemoteAction::Pull(remote),
                output,
                cx,
            );
            Ok(())
        })
    }

    /// Marks `op` in flight until `task` ends, and shows git's words if it
    /// fails.
    pub(crate) fn track_remote_op(
        &mut self,
        op: RemoteOp,
        task: Task<anyhow::Result<()>>,
        cx: &mut Context<Self>,
    ) {
        self.running_remote_ops.insert(op);
        cx.notify();
        let workspace = self.workspace.clone();
        let label = op.git_label();
        cx.spawn(async move |panel, cx| {
            let result = task.await;
            panel
                .update(cx, |panel, cx| {
                    panel.running_remote_ops.remove(&op);
                    cx.notify();
                })
                .ok();
            if let Err(error) = result
                && let Some(workspace) = workspace.upgrade()
            {
                cx.update(|cx| show_error_toast(workspace, label, error, cx));
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use git::repository::{
        Branch, CommitSummary, Upstream, UpstreamTracking, UpstreamTrackingStatus,
    };

    use super::{FastForward, fast_forward_target};

    fn local(name: &str, tracking: Option<UpstreamTracking>) -> Branch {
        Branch {
            is_head: false,
            ref_name: format!("refs/heads/{name}").into(),
            upstream: tracking.map(|tracking| Upstream {
                ref_name: format!("refs/remotes/origin/{name}").into(),
                tracking,
            }),
            most_recent_commit: None,
        }
    }

    fn remote(name: &str, sha: &str) -> Branch {
        Branch {
            is_head: false,
            ref_name: format!("refs/remotes/origin/{name}").into(),
            upstream: None,
            most_recent_commit: Some(CommitSummary {
                sha: sha.to_string().into(),
                subject: "subject".into(),
                commit_timestamp: 0,
                author_name: "author".into(),
                has_parent: true,
            }),
        }
    }

    fn tracked(ahead: u32, behind: u32) -> Option<UpstreamTracking> {
        Some(UpstreamTracking::Tracked(UpstreamTrackingStatus {
            ahead,
            behind,
        }))
    }

    #[test]
    fn a_branch_only_behind_moves_to_its_upstream() {
        let branches = [local("feature", tracked(0, 3)), remote("feature", "abc123")];
        assert_eq!(
            fast_forward_target("feature", &branches),
            FastForward::To("abc123".into())
        );
    }

    #[test]
    fn a_branch_with_its_own_commits_is_never_moved() {
        for (ahead, behind) in [(1, 0), (2, 5)] {
            let branches = [
                local("feature", tracked(ahead, behind)),
                remote("feature", "abc123"),
            ];
            assert_eq!(
                fast_forward_target("feature", &branches),
                FastForward::Diverged { ahead }
            );
        }
    }

    #[test]
    fn nothing_to_pull_leaves_the_branch() {
        let branches = [local("feature", tracked(0, 0)), remote("feature", "abc123")];
        assert_eq!(
            fast_forward_target("feature", &branches),
            FastForward::UpToDate
        );
    }

    #[test]
    fn a_missing_upstream_or_branch_is_refused() {
        assert_eq!(
            fast_forward_target("feature", &[local("feature", None)]),
            FastForward::NoUpstream
        );
        assert_eq!(
            fast_forward_target("feature", &[]),
            FastForward::NoUpstream,
            "a branch deleted since the menu opened"
        );
        assert_eq!(
            fast_forward_target("feature", &[local("feature", Some(UpstreamTracking::Gone))]),
            FastForward::UpstreamMissing
        );
        assert_eq!(
            fast_forward_target("feature", &[local("feature", tracked(0, 2))]),
            FastForward::UpstreamMissing,
            "behind, but the remote ref was not listed"
        );
    }

    #[test]
    fn a_similar_name_is_not_taken_for_the_branch() {
        let branches = [
            local("feature-2", tracked(0, 4)),
            remote("feature-2", "fff"),
            local("feature", tracked(0, 0)),
        ];
        assert_eq!(
            fast_forward_target("feature", &branches),
            FastForward::UpToDate
        );
    }

    #[test]
    fn only_a_refusal_has_words() {
        assert_eq!(FastForward::To("abc".into()).refusal("feature"), None);
        assert_eq!(FastForward::UpToDate.refusal("feature"), None);
        for refused in [
            FastForward::Diverged { ahead: 2 },
            FastForward::NoUpstream,
            FastForward::UpstreamMissing,
        ] {
            assert!(
                refused
                    .refusal("feature")
                    .is_some_and(|text| text.contains("feature")),
                "{refused:?}"
            );
        }
    }
}
