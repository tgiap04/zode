//! Cleaning up a repository's worktrees that are done with: their branch's
//! remote is gone, which is what deleting a merged pull request's branch
//! leaves, or nobody has committed or checked anything out in them for a
//! month.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use agent_ui::{BackgroundAgents, is_inside};
use anyhow::Result;
use git::repository::{Branch, UpstreamTracking, Worktree as GitWorktree};
use gpui::{App, AsyncWindowContext, Context, Entity, PromptButton, WeakEntity, Window};
use i18n::{t, tr, tr_plural, translate};
use project::{
    Project,
    git_store::{Repository, RepositoryId},
};
use terminal::{TaskStatus, Terminal};
use util::paths::PathStyle;
use workspace::{MultiWorkspace, Workspace};

use super::{
    BranchPanel,
    checkout_deletion::{IGNORED_FILES_GO, is_on_same_machine, kept_agents},
    tree::{AgentEntry, RepoData, worktree_label},
};
use crate::branch_service::process_branches;
use crate::worktree_size::FolderSize;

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
/// tab open in it or a terminal working in it, or one whose directory is
/// already gone (`git worktree prune`'s job, not a removal's).
pub(crate) fn stale_worktrees(
    repo: &RepoData,
    now: i64,
    last_activity: &HashMap<PathBuf, i64>,
    terminal_directories: &[PathBuf],
) -> Vec<StaleWorktree> {
    repo.worktrees
        .iter()
        .filter(|worktree| {
            !worktree.is_main
                && !worktree.is_bare
                && !worktree.is_prunable
                && worktree.path.as_path() != &*repo.path
                && !has_open_agent(repo, &worktree.path)
                && !terminal_directories
                    .iter()
                    .any(|directory| is_inside(directory, &worktree.path))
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

/// Where the processes of this app's terminals are, as far as it can be told.
#[derive(Default)]
struct TerminalFolders {
    known: Vec<PathBuf>,
    /// A terminal that may be in any of the checkouts is open.
    may_be_anywhere: bool,
}

/// Looks at the terminals of every window: a CLI started in a plain terminal
/// uses a checkout as much as an agent tab.
fn terminal_folders(
    workspace: &WeakEntity<Workspace>,
    checkouts: &[GitWorktree],
    window: &Window,
    cx: &App,
) -> TerminalFolders {
    let mut folders = TerminalFolders::default();
    let Some(panel_workspace) = workspace.upgrade() else {
        return folders;
    };
    let project = panel_workspace.read(cx).project().clone();
    let mut workspaces: Vec<Entity<Workspace>> = vec![panel_workspace];
    // This window cannot be read through its handle while it is being updated.
    if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
        workspaces.extend(multi_workspace.read(cx).workspaces().cloned());
    }
    for handle in cx.windows() {
        let Some(handle) = handle.downcast::<MultiWorkspace>() else {
            continue;
        };
        if let Ok(multi_workspace) = handle.read(cx) {
            workspaces.extend(multi_workspace.workspaces().cloned());
        }
    }
    for workspace in &workspaces {
        let workspace = workspace.read(cx);
        let other = workspace.project();
        let path_style = other.read(cx).path_style(cx);
        let terminals = other
            .read(cx)
            .local_terminal_handles()
            .iter()
            .filter_map(WeakEntity::upgrade)
            .chain(crate::delete_hook::terminals_in(workspace, cx));
        for terminal in terminals {
            let terminal = terminal.read(cx);
            // A task that ended leaves its tab, with nothing running in it. A
            // mirror's process is on the computer it mirrors.
            if terminal
                .task()
                .is_some_and(|task| task.status != TaskStatus::Running)
                || terminal.mirrors_another_computer()
            {
                continue;
            }
            match folder_of(terminal, path_style) {
                Some(folder) => folders.known.push(folder),
                None => {
                    folders.may_be_anywhere |= has_open(&project, other, checkouts, cx);
                }
            }
        }
    }
    folders
}

/// The folder a terminal's process is in, or where it was started when that
/// cannot be read, as of one on a remote host.
fn folder_of(terminal: &Terminal, path_style: PathStyle) -> Option<PathBuf> {
    terminal
        .working_directory()
        .filter(|folder| !folder.as_os_str().is_empty())
        .or_else(|| {
            let task_folder = terminal
                .task()
                .and_then(|task| task.spawned_task.cwd.clone());
            [task_folder, terminal.started_in().map(Path::to_path_buf)]
                .into_iter()
                .flatten()
                .find(|folder| path_style.is_absolute(&folder.to_string_lossy()))
        })
}

/// Whether `other` is `project`, or has one of its checkouts open too.
fn has_open(
    project: &Entity<Project>,
    other: &Entity<Project>,
    checkouts: &[GitWorktree],
    cx: &App,
) -> bool {
    if project == other {
        return true;
    }
    if !is_on_same_machine(project, other, cx) {
        return false;
    }
    let other = other.read(cx);
    let has_folder_in_one = other.visible_worktrees(cx).any(|folder| {
        let folder = folder.read(cx).abs_path();
        checkouts
            .iter()
            .any(|checkout| is_inside(&folder, &checkout.path))
    });
    has_folder_in_one
        || other.repositories(cx).values().any(|repository| {
            let directory = &repository.read(cx).work_directory_abs_path;
            checkouts
                .iter()
                .any(|checkout| checkout.path.as_path() == &**directory)
        })
}

/// Those of `checkouts` in which the agent host runs an agent, in a tab or
/// not. The host is of this machine, so only a local project's are looked for.
async fn kept_agent_checkouts(
    is_local: bool,
    checkouts: &[PathBuf],
    cx: &mut AsyncWindowContext,
) -> Result<Vec<PathBuf>> {
    let mut busy = Vec::new();
    if is_local {
        for checkout in checkouts {
            let agents = BackgroundAgents::in_checkout(checkout.clone(), checkouts);
            if !kept_agents(&agents, cx).await?.is_empty() {
                busy.push(checkout.clone());
            }
        }
    }
    Ok(busy)
}

/// [`stale_worktrees`] with the terminals open now and the checkouts in `busy`
/// left out. None is offered while a terminal may be in any of them, which the
/// second value says when it held some back.
fn offered_worktrees(
    workspace: &WeakEntity<Workspace>,
    repo: &RepoData,
    now: i64,
    last_activity: &HashMap<PathBuf, i64>,
    busy: Vec<PathBuf>,
    window: &Window,
    cx: &App,
) -> (Vec<StaleWorktree>, bool) {
    let mut terminals = terminal_folders(workspace, &repo.worktrees, window, cx);
    terminals.known.extend(busy);
    let stale = stale_worktrees(repo, now, last_activity, &terminals.known);
    if terminals.may_be_anywhere {
        (Vec::new(), !stale.is_empty())
    } else {
        (stale, false)
    }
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
    describe_with_sizes(stale, &[])
}

/// `sizes` is in the order of `stale`, or empty when they were not asked for.
fn describe_with_sizes(stale: &[StaleWorktree], sizes: &[FolderSize]) -> String {
    let mut detail = String::new();
    for (index, worktree) in stale.iter().enumerate() {
        let why = match worktree.reason {
            StaleReason::UpstreamGone => t("its remote branch is gone").to_string(),
            StaleReason::Idle { days } => tr!("untouched for {days} days", days),
        };
        detail.push_str(&format!("• {} — {why}", worktree.label));
        if let Some(size) = sizes.get(index) {
            detail.push_str(&tr!(", takes {size}", size = size.label()));
        }
        detail.push('\n');
    }
    detail.push_str(t(
        "\nTheir branches are kept. A worktree with uncommitted changes is refused \
         by git and stays.",
    ));
    detail.push('\n');
    detail.push_str(translate(IGNORED_FILES_GO));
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
        let weak_workspace = self.workspace.clone();
        // A checkout on another machine is not on the disk that would be read.
        let can_measure = workspace.read(cx).project().read(cx).is_local();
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
            let busy = match kept_agent_checkouts(can_measure, &checkouts, cx).await {
                Ok(busy) => busy,
                Err(error) => {
                    log::warn!("cleaning up worktrees: {error:#}");
                    let why = i18n::Message::top_of(&error).shown().to_string();
                    weak_workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_toast(
                                workspace::Toast::new(
                                    workspace::notifications::NotificationId::unique::<
                                        StaleWorktree,
                                    >(),
                                    why,
                                ),
                                cx,
                            );
                        })
                        .ok();
                    return;
                }
            };
            let mut last_activity = HashMap::default();
            for checkout in checkouts {
                if let Some(active) = last_activity_of(fs.as_ref(), &checkout).await {
                    last_activity.insert(checkout, active);
                }
            }
            let now = now();
            let Ok(prompt) = panel.update_in(cx, |panel, window, cx| {
                let (stale, held_back) = panel
                    .repos
                    .iter()
                    .find(|repo| repo.id == id)
                    .map(|repo| {
                        let workspace = &panel.workspace;
                        offered_worktrees(workspace, repo, now, &last_activity, busy, window, cx)
                    })
                    .unwrap_or_default();
                if stale.is_empty() {
                    let why = if held_back {
                        t(
                            "No worktrees to clean up while a terminal is open whose folder Zode \
                           does not know. Close it and try again",
                        )
                    } else {
                        t(
                            "No worktrees to clean up: none has a gone remote branch or has \
                           gone a month untouched",
                        )
                    };
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_toast(
                            workspace::Toast::new(
                                workspace::notifications::NotificationId::unique::<StaleWorktree>(),
                                why,
                            ),
                            cx,
                        );
                    });
                    return None;
                }
                let remove_label = tr_plural!(
                    stale.len(),
                    "Remove {count} Worktree",
                    "Remove {count} Worktrees"
                );
                let mut answers = vec![PromptButton::new(remove_label.clone())];
                answers.extend(can_measure.then(|| PromptButton::new(t("Show Sizes"))));
                answers.push(PromptButton::cancel(t("Cancel")));
                let answer = window.prompt(
                    gpui::PromptLevel::Warning,
                    t("Clean up worktrees?"),
                    Some(&describe(&stale)),
                    &answers,
                    cx,
                );
                Some((answer, stale, remove_label))
            }) else {
                return;
            };
            let Some((answer, stale, remove_label)) = prompt else {
                return;
            };
            match answer.await.ok() {
                Some(0) => {}
                Some(1) if can_measure => {
                    let folders = stale.iter().map(|worktree| worktree.path.clone()).collect();
                    let Some(sizes) = crate::worktree_size::measure(
                        &weak_workspace,
                        fs.clone(),
                        folders,
                        t("the worktrees").into(),
                        cx,
                    )
                    .await
                    else {
                        return;
                    };
                    let Ok(answer) = cx.update(|window, cx| {
                        window.prompt(
                            gpui::PromptLevel::Warning,
                            t("Clean up worktrees?"),
                            Some(&describe_with_sizes(&stale, &sizes)),
                            &[
                                PromptButton::new(remove_label),
                                gpui::PromptButton::cancel(t("Cancel")),
                            ],
                            cx,
                        )
                    }) else {
                        return;
                    };
                    if answer.await.ok() != Some(0) {
                        return;
                    }
                }
                _ => return,
            }
            let mut kept = Vec::new();
            for worktree in stale {
                // The list may have stood in the question for hours, and the
                // tasks of the worktrees before this one take their time.
                let before_tasks =
                    still_stale(&panel, &repo, fs.as_ref(), id, &worktree.path, cx).await;
                let result = match before_tasks {
                    Ok(None) => {
                        kept.push(worktree.label);
                        continue;
                    }
                    Ok(Some(worktrees)) => {
                        match crate::delete_hook::before_removal(
                            &weak_workspace,
                            &repo,
                            &worktree.path,
                            &worktrees,
                            cx,
                        )
                        .await
                        {
                            Ok(None) => continue,
                            Ok(Some(_removal)) => {
                                // The tasks and the question after them take a
                                // while too.
                                match still_stale(
                                    &panel,
                                    &repo,
                                    fs.as_ref(),
                                    id,
                                    &worktree.path,
                                    cx,
                                )
                                .await
                                {
                                    Ok(None) => {
                                        kept.push(worktree.label);
                                        continue;
                                    }
                                    Ok(Some(_)) => {
                                        let receiver = repo.update(cx, |repo, _| {
                                            repo.remove_worktree(worktree.path.clone(), false)
                                        });
                                        let Ok(result) = receiver.await else { return };
                                        result
                                    }
                                    Err(error) => Err(error),
                                }
                            }
                            Err(refusal) => Err(refusal),
                        }
                    }
                    Err(error) => Err(error),
                };
                panel
                    .update_in(cx, |panel, window, cx| {
                        if result.is_ok() {
                            panel.prune_checkout_state(&worktree.path, cx);
                        }
                        panel.report_failure(
                            gpui::Task::ready(result),
                            format!("worktree remove {}", worktree.label),
                            window,
                            cx,
                        );
                    })
                    .ok();
            }
            if !kept.is_empty() {
                weak_workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_toast(
                            workspace::Toast::new(
                                workspace::notifications::NotificationId::unique::<StaleWorktree>(),
                                tr!(
                                    "Kept, as they are in use again: {names}",
                                    names = kept.join(", ")
                                ),
                            ),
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

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// The worktrees of the repository as Git lists them now, when the one at
/// `path` still looks finished.
async fn still_stale(
    panel: &WeakEntity<BranchPanel>,
    repository: &Entity<Repository>,
    fs: &dyn fs::Fs,
    id: RepositoryId,
    path: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Vec<GitWorktree>>> {
    let worktrees = repository
        .update(cx, |repository, _| repository.worktrees())
        .await??;
    let branches = repository
        .update(cx, |repository, _| repository.branches())
        .await??;
    let last_activity: HashMap<PathBuf, i64> = last_activity_of(fs, path)
        .await
        .map(|active| (path.to_path_buf(), active))
        .into_iter()
        .collect();
    let checkouts: Vec<PathBuf> = worktrees
        .iter()
        .map(|worktree| worktree.path.clone())
        .collect();
    let is_local = panel.read_with(cx, |panel, cx| {
        panel
            .workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local())
    })?;
    let busy = kept_agent_checkouts(is_local, &checkouts, cx).await?;
    let is_stale = panel.update_in(cx, |panel, window, cx| {
        let repos = panel.collect_repos(cx);
        let Some(mut repo) = repos.into_iter().find(|repo| repo.id == id) else {
            return false;
        };
        repo.branches = process_branches(&branches.into());
        repo.worktrees = worktrees.clone().into();
        offered_worktrees(
            &panel.workspace,
            &repo,
            now(),
            &last_activity,
            busy,
            window,
            cx,
        )
        .0
        .iter()
        .any(|worktree| worktree.path == path)
    })?;
    Ok(is_stale.then_some(worktrees))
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
        let stale = stale_worktrees(&repo, NOW, &HashMap::new(), &[]);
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
        let stale = stale_worktrees(&repo, NOW, &last_activity, &[]);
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
        assert!(stale_worktrees(&repo, NOW, &HashMap::new(), &[]).is_empty());
    }

    #[test]
    fn a_detached_checkout_has_no_branch_to_judge_and_stays() {
        let mut detached = worktree("/wt/detached", "x", false);
        detached.ref_name = None;
        let repo = repo(vec![detached], vec![]);
        assert!(stale_worktrees(&repo, NOW, &HashMap::new(), &[]).is_empty());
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
        assert!(
            detail.contains(
                "Files Git ignores in a removed worktree, such as a copied .env or local \
                 databases, are deleted with it."
            ),
            "{detail}"
        );
    }

    #[test]
    fn a_checkout_with_a_terminal_in_it_is_in_use() {
        let repo = repo(
            vec![
                worktree("/wt/here", "here", false),
                worktree("/wt/below", "below", false),
                worktree("/wt/old", "old", false),
            ],
            vec![
                branch("here", Some(UpstreamTracking::Gone), 1),
                branch("below", Some(UpstreamTracking::Gone), 1),
                branch("old", Some(UpstreamTracking::Gone), 1),
            ],
        );
        let terminals = [
            PathBuf::from("/wt/here"),
            PathBuf::from("/wt/below/src/deep"),
            // Beside a checkout, and above all of them: inside none.
            PathBuf::from("/wt/old-2"),
            PathBuf::from("/wt"),
        ];
        let stale = stale_worktrees(&repo, NOW, &HashMap::new(), &terminals);
        assert_eq!(
            stale
                .iter()
                .map(|worktree| worktree.label.as_str())
                .collect::<Vec<_>>(),
            ["old"]
        );
    }

    /// Windows takes either case for the same folder, and a shell keeps the
    /// one that was typed.
    #[cfg(windows)]
    #[test]
    fn a_terminal_is_found_in_its_checkout_whatever_case_was_typed() {
        let repo = repo(
            vec![worktree("C:/Work/wt/Feature", "feature", false)],
            vec![branch("feature", Some(UpstreamTracking::Gone), 1)],
        );
        let terminals = [PathBuf::from("c:\\work\\wt\\feature\\src")];
        assert!(stale_worktrees(&repo, NOW, &HashMap::new(), &terminals).is_empty());
    }
}
