//! Cleaning up a repository's worktrees that are done with: their branch's
//! remote is gone, which is what deleting a merged pull request's branch
//! leaves, or nobody has committed or checked anything out in them for a
//! month.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use git::repository::{Branch, UpstreamTracking, Worktree as GitWorktree};
use gpui::{Context, Window};
use project::git_store::RepositoryId;

use super::{
    BranchPanel,
    tree::{AgentEntry, RepoData, worktree_label},
};

/// How long a checkout may go untouched, by commit or by its own git
/// directory, before it counts as left behind.
const IDLE_DAYS: i64 = 30;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StaleReason {
    UpstreamGone,
    Idle { days: i64 },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StaleWorktree {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    pub(crate) reason: StaleReason,
}

/// The checkouts of `repo` that look finished, as of `now` (Unix seconds).
///
/// Never the main checkout, the one this window stands in, one with an agent
/// tab open in it, or one whose directory is already gone (`git worktree
/// prune`'s job, not a removal's).
pub(crate) fn stale_worktrees(
    repo: &RepoData,
    now: i64,
    last_activity: &HashMap<PathBuf, i64>,
) -> Vec<StaleWorktree> {
    repo.worktrees
        .iter()
        .filter(|worktree| {
            !worktree.is_main
                && !worktree.is_bare
                && !worktree.is_prunable
                && worktree.path.as_path() != &*repo.path
                && !has_open_agent(repo, &worktree.path)
        })
        .filter_map(|worktree| {
            let branch = branch_of(&repo.branches, worktree)?;
            let active = last_activity.get(&worktree.path).copied();
            let reason = stale_reason(branch, active, now)?;
            Some(StaleWorktree {
                path: worktree.path.clone(),
                label: worktree_label(worktree),
                reason,
            })
        })
        .collect()
}

fn has_open_agent(repo: &RepoData, path: &Path) -> bool {
    repo.agents.get(path).is_some_and(|agents| {
        agents
            .iter()
            .any(|agent| matches!(agent, AgentEntry::Open { .. }))
    })
}

fn branch_of<'a>(branches: &'a [Branch], worktree: &GitWorktree) -> Option<&'a Branch> {
    let ref_name = worktree.ref_name.as_ref()?;
    branches.iter().find(|branch| &branch.ref_name == ref_name)
}

fn stale_reason(branch: &Branch, active: Option<i64>, now: i64) -> Option<StaleReason> {
    if branch
        .upstream
        .as_ref()
        .is_some_and(|upstream| matches!(upstream.tracking, UpstreamTracking::Gone))
    {
        return Some(StaleReason::UpstreamGone);
    }
    let committed = branch.most_recent_commit.as_ref()?.commit_timestamp;
    let touched = active.map_or(committed, |active| active.max(committed));
    let days = (now - touched) / (24 * 60 * 60);
    (days >= IDLE_DAYS).then_some(StaleReason::Idle { days })
}

fn describe(stale: &[StaleWorktree]) -> String {
    let mut detail = String::new();
    for worktree in stale {
        let why = match worktree.reason {
            StaleReason::UpstreamGone => "its remote branch is gone".to_string(),
            StaleReason::Idle { days } => format!("untouched for {days} days"),
        };
        detail.push_str(&format!("• {} — {why}\n", worktree.label));
    }
    detail.push_str(
        "\nTheir branches are kept. A worktree with uncommitted changes is refused \
         by git and stays.",
    );
    detail
}

impl BranchPanel {
    /// Lists this repository's finished worktrees and removes them once the
    /// reader agrees. Each goes through a non-force `git worktree remove`, so
    /// one holding uncommitted work is refused and reported, never lost.
    pub(crate) fn confirm_clean_up_worktrees(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository(id, cx) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let fs = workspace.read(cx).project().read(cx).fs().clone();
        let checkouts: Vec<PathBuf> = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| {
                repo.worktrees
                    .iter()
                    .map(|worktree| worktree.path.clone())
                    .collect()
            })
            .unwrap_or_default();
        cx.spawn_in(window, async move |panel, cx| {
            let mut last_activity = HashMap::default();
            for checkout in checkouts {
                if let Some(active) = last_activity_of(fs.as_ref(), &checkout).await {
                    last_activity.insert(checkout, active);
                }
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs() as i64);
            let Ok(prompt) = panel.update_in(cx, |panel, window, cx| {
                let stale = panel
                    .repos
                    .iter()
                    .find(|repo| repo.id == id)
                    .map(|repo| stale_worktrees(repo, now, &last_activity))
                    .unwrap_or_default();
                if stale.is_empty() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_toast(
                            workspace::Toast::new(
                                workspace::notifications::NotificationId::unique::<StaleWorktree>(),
                                "No worktrees to clean up: none has a gone remote branch or has \
                                 gone a month untouched",
                            ),
                            cx,
                        );
                    });
                    return None;
                }
                let remove_label = format!(
                    "Remove {} Worktree{}",
                    stale.len(),
                    if stale.len() == 1 { "" } else { "s" }
                );
                let answer = window.prompt(
                    gpui::PromptLevel::Warning,
                    "Clean up worktrees?",
                    Some(&describe(&stale)),
                    &[remove_label.as_str(), "Cancel"],
                    cx,
                );
                Some((answer, stale))
            }) else {
                return;
            };
            let Some((answer, stale)) = prompt else {
                return;
            };
            if answer.await.ok() != Some(0) {
                return;
            }
            for worktree in stale {
                let receiver = repo.update(cx, |repo, _| {
                    repo.remove_worktree(worktree.path.clone(), false)
                });
                let Ok(result) = receiver.await else { return };
                panel
                    .update_in(cx, |panel, window, cx| {
                        if result.is_ok() {
                            panel.prune_checkout_state(&worktree.path, cx);
                        }
                        panel.report_failure(
                            gpui::Task::ready(result),
                            format!("git worktree remove {}", worktree.label),
                            window,
                            cx,
                        );
                    })
                    .ok();
            }
            panel.update(cx, |panel, cx| panel.mark_stale(cx)).ok();
        })
        .detach();
    }
}

/// When the checkout at `checkout` was last worked in, in Unix seconds: the
/// later write of its own `HEAD` and `index` in its private git directory.
///
/// Those two rather than the branch tip because a commit date says when the
/// work was written, not when the checkout was made or used -- a worktree
/// created today from an old commit is new. Git rewrites `HEAD` on every
/// checkout and commit and `index` on every checkout, add, commit and most
/// status runs, and nothing else touches either, so two stats say it.
async fn last_activity_of(fs: &dyn fs::Fs, checkout: &Path) -> Option<i64> {
    let dot_git = checkout.join(".git");
    // A linked worktree's `.git` is a file naming its directory; the main
    // checkout's is the directory itself.
    let git_dir = match fs.load(&dot_git).await {
        Ok(contents) => contents
            .trim()
            .strip_prefix("gitdir:")
            .map(|git_dir| checkout.join(git_dir.trim()))
            .unwrap_or(dot_git),
        Err(_) => dot_git,
    };
    let mut latest = None;
    for file in ["HEAD", "index"] {
        let Ok(Some(metadata)) = fs.metadata(&git_dir.join(file)).await else {
            continue;
        };
        let Ok(since_epoch) = metadata
            .mtime
            .timestamp_for_user()
            .duration_since(std::time::UNIX_EPOCH)
        else {
            continue;
        };
        latest = latest.max(Some(since_epoch.as_secs() as i64));
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::repository::{CommitSummary, Upstream, UpstreamTrackingStatus};
    use gpui::SharedString;
    use std::sync::Arc;

    const DAY: i64 = 24 * 60 * 60;
    const NOW: i64 = 1_000 * DAY;

    fn branch(name: &str, upstream: Option<UpstreamTracking>, committed_days_ago: i64) -> Branch {
        Branch {
            is_head: false,
            ref_name: format!("refs/heads/{name}").into(),
            upstream: upstream.map(|tracking| Upstream {
                ref_name: format!("refs/remotes/origin/{name}").into(),
                tracking,
            }),
            most_recent_commit: Some(CommitSummary {
                sha: "abc".into(),
                subject: "work".into(),
                commit_timestamp: NOW - committed_days_ago * DAY,
                author_name: "me".into(),
                has_parent: true,
            }),
        }
    }

    fn worktree(path: &str, name: &str, is_main: bool) -> GitWorktree {
        GitWorktree {
            path: PathBuf::from(path),
            ref_name: Some(SharedString::from(format!("refs/heads/{name}"))),
            sha: "abc".into(),
            is_main,
            is_bare: false,
            is_prunable: false,
        }
    }

    fn tracked() -> UpstreamTracking {
        UpstreamTracking::Tracked(UpstreamTrackingStatus {
            ahead: 0,
            behind: 0,
        })
    }

    fn repo(worktrees: Vec<GitWorktree>, branches: Vec<Branch>) -> RepoData {
        RepoData {
            local_branches: Vec::new(),
            branch_agents: Default::default(),
            id: RepositoryId(1),
            path: Arc::from(Path::new("/repo")),
            anchor: Arc::from(Path::new("/repo")),
            name: "repo".into(),
            current_branch: Some("main".into()),
            branches,
            worktrees: Arc::from(worktrees),
            agents: Default::default(),
        }
    }

    #[test]
    fn gone_remotes_and_month_old_branches_are_stale_and_nothing_else() {
        let repo = repo(
            vec![
                worktree("/repo", "main", true),
                worktree("/wt/merged", "merged", false),
                worktree("/wt/old", "old", false),
                worktree("/wt/active", "active", false),
                worktree("/wt/young", "young", false),
            ],
            vec![
                branch("main", None, 400),
                branch("merged", Some(UpstreamTracking::Gone), 1),
                branch("old", Some(tracked()), IDLE_DAYS),
                branch("active", Some(tracked()), 2),
                branch("young", None, IDLE_DAYS - 1),
            ],
        );
        let stale = stale_worktrees(&repo, NOW, &HashMap::new());
        assert_eq!(
            stale
                .iter()
                .map(|worktree| (worktree.label.as_str(), worktree.reason.clone()))
                .collect::<Vec<_>>(),
            [
                ("merged", StaleReason::UpstreamGone),
                ("old", StaleReason::Idle { days: IDLE_DAYS }),
            ],
            "the main checkout is never offered, however old"
        );
    }

    /// A worktree made today from a branch whose last commit is a year old
    /// is new work, not left behind.
    #[test]
    fn a_checkout_touched_lately_is_not_idle_however_old_its_commit() {
        let repo = repo(
            vec![
                worktree("/wt/fresh", "fresh", false),
                worktree("/wt/old", "old", false),
            ],
            vec![
                branch("fresh", Some(tracked()), 365),
                branch("old", Some(tracked()), 365),
            ],
        );
        let last_activity = HashMap::from([
            (PathBuf::from("/wt/fresh"), NOW - DAY),
            (PathBuf::from("/wt/old"), NOW - 40 * DAY),
        ]);
        let stale = stale_worktrees(&repo, NOW, &last_activity);
        assert_eq!(
            stale
                .iter()
                .map(|worktree| (worktree.label.as_str(), worktree.reason.clone()))
                .collect::<Vec<_>>(),
            [("old", StaleReason::Idle { days: 40 })],
            "idle counts from whichever is later, the commit or the checkout's own activity"
        );
    }

    #[test]
    fn the_checkout_in_view_and_one_already_gone_are_left_alone() {
        let mut gone = worktree("/wt/gone", "gone", false);
        gone.is_prunable = true;
        let mut repo = repo(
            vec![worktree("/wt/here", "here", false), gone],
            vec![
                branch("here", Some(UpstreamTracking::Gone), 1),
                branch("gone", Some(UpstreamTracking::Gone), 1),
            ],
        );
        repo.path = Arc::from(Path::new("/wt/here"));
        assert!(stale_worktrees(&repo, NOW, &HashMap::new()).is_empty());
    }

    #[test]
    fn a_detached_checkout_has_no_branch_to_judge_and_stays() {
        let mut detached = worktree("/wt/detached", "x", false);
        detached.ref_name = None;
        let repo = repo(vec![detached], vec![]);
        assert!(stale_worktrees(&repo, NOW, &HashMap::new()).is_empty());
    }

    #[test]
    fn the_prompt_says_why_each_goes_and_that_branches_stay() {
        let detail = describe(&[
            StaleWorktree {
                path: "/wt/a".into(),
                label: "a".into(),
                reason: StaleReason::UpstreamGone,
            },
            StaleWorktree {
                path: "/wt/b".into(),
                label: "b".into(),
                reason: StaleReason::Idle { days: 45 },
            },
        ]);
        assert!(detail.contains("• a — its remote branch is gone"));
        assert!(detail.contains("• b — untouched for 45 days"));
        assert!(detail.contains("branches are kept"));
    }
}
