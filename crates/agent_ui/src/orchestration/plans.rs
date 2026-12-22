//! Starting the agents of tasks, at once or when what they wait for is there,
//! each in a checkout of its own when asked for.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use agent_toolkit::orchestration::{self, TabId, Worktree};
use anyhow::{Context as _, Result};
use futures::{FutureExt as _, select_biased};
use git::repository::CreateWorktreeTarget;
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, WeakEntity};
use project::{git_store::Repository, project_settings::ProjectSettings};
use settings::Settings as _;
use workspace::Workspace;

use super::{Orchestration, change, ledger, settle_failed_start, tab_id};
use crate::{
    agents_settings::AgentsSettings, checkout_notes::CheckoutNotesStore,
    permission_bypass::BypassHost,
};

/// How many names are tried for a new branch before giving up.
const MAX_BRANCH_NAMES: usize = 100;
const MAX_SLUG_CHARS: usize = 40;
/// Minutes for a large repository, and an end for a Git that hangs.
const CHECKOUT_WITHIN: Duration = Duration::from_secs(10 * 60);

/// All that starting a task's agent takes, kept until it is time.
#[derive(Clone)]
pub(super) struct Plan {
    pub(super) coordinator: TabId,
    pub(super) workspace: WeakEntity<Workspace>,
    pub(super) window: AnyWindowHandle,
    pub(super) agent: String,
    pub(super) title: String,
    pub(super) task: String,
    pub(super) directory: Option<PathBuf>,
    pub(super) own_worktree: bool,
}

/// A checkout made for a task, and the repository it belongs to, which is
/// asked for further ones branching off it.
#[derive(Clone)]
pub(super) struct Checkout {
    pub(super) worktree: Worktree,
    pub(super) repository: WeakEntity<Repository>,
}

/// Starts `task`'s agent. The task fails when that does.
pub(super) async fn start(task: u64, plan: Plan, cx: &mut AsyncApp) -> Result<()> {
    let started = try_start(task, plan, cx).await;
    if let Err(error) = &started {
        cx.update(|cx| settle_failed_start(task, &format!("{error:#}"), cx));
    }
    started
}

async fn try_start(task: u64, plan: Plan, cx: &mut AsyncApp) -> Result<()> {
    // It may have waited since the user turned this off.
    anyhow::ensure!(
        cx.update(|cx| AgentsSettings::current(cx).orchestration),
        "The user turned this off"
    );
    let mut directory = plan.directory.clone();
    if plan.own_worktree {
        let (worktree, inside) = make_worktree(task, &plan, cx).await?;
        directory = Some(inside);
        cx.update(|cx| change(cx, |ledger| ledger.set_worktree(task, worktree)));
    }
    if !plan.own_worktree {
        // Agents it starts in turn are to know the checkout they are in.
        cx.update(|cx| {
            if let Some(checkout) = checkout_around(directory.as_deref(), cx) {
                super::orchestration(cx).checkouts.insert(task, checkout);
            }
        });
    }
    // It may have been stopped while its checkout was made.
    anyhow::ensure!(is_wanted(task, cx), "It was stopped before it started");
    let background = cx.update(|cx| ledger(cx, |ledger| ledger.background(task)));
    let prompt = orchestration::worker_prompt(&plan.task, &background);
    let opened = cx.update_window(plan.window, |_, window, cx| {
        window.spawn(cx, async move |cx| {
            crate::first_prompt::open_with_prompt(
                &plan.workspace,
                &plan.agent,
                &plan.title,
                directory,
                prompt,
                cx,
            )
            .await
        })
    })?;
    let view = opened.await?;
    let worker = view.entity_id();
    let wanted = is_wanted(task, cx);
    cx.update(|cx| {
        change(cx, |ledger| ledger.bind(task, tab_id(worker)));
        cx.observe_release(&view, move |_, cx| super::on_agent_gone(worker, cx))
            .detach();
        // Not only when its coordinator asks, which it may never do.
        cx.observe(&view, move |view, cx| {
            if let Some(failure) = view.read(cx).failed_to_start() {
                settle_failed_start(task, &failure, cx);
            }
        })
        .detach();
        // It may have failed before anything watched it.
        if let Some(failure) = view.read(cx).failed_to_start() {
            settle_failed_start(task, &failure, cx);
        }
        // Stopped while its tab was opening.
        if !wanted {
            super::stop_worker(&view, cx);
        }
    });
    Ok(())
}

fn is_wanted(task: u64, cx: &mut AsyncApp) -> bool {
    cx.update(|cx| {
        ledger(cx, |ledger| {
            let mut tasks = ledger.tasks().iter();
            tasks.any(|known| known.id == task && !known.outcome.settled())
        })
    })
}

/// The checkout made for a task that `directory` is in.
fn checkout_around(directory: Option<&Path>, cx: &App) -> Option<Checkout> {
    let directory = directory?;
    cx.try_global::<Orchestration>()?
        .checkouts
        .values()
        .filter(|checkout| directory.starts_with(&checkout.worktree.path))
        .max_by_key(|checkout| checkout.worktree.path.components().count())
        .cloned()
}

/// What `HEAD` is in the linked worktree at `path`, as any other checkout of
/// its repository can name it. Blocking.
fn head_of_linked_worktree(path: &Path) -> Option<String> {
    let link = std::fs::read_to_string(path.join(".git")).ok()?;
    let directory = link.trim().strip_prefix("gitdir:")?.trim();
    let name = Path::new(directory).file_name()?.to_str()?;
    Some(format!("worktrees/{name}/HEAD"))
}

/// A new branch from where the coordinator stands, checked out on its own.
/// Returns it with the folder in it that matches the one the plan names.
async fn make_worktree(task: u64, plan: &Plan, cx: &mut AsyncApp) -> Result<(Worktree, PathBuf)> {
    let base = cx.update(|cx| checkout_of(plan.coordinator, cx));
    let (repository, from, root) = match base {
        // The project does not know the coordinator's own checkout. Where it is
        // on another machine, the branch made for it stands in for its HEAD.
        Some(base) => {
            let is_local = plan
                .workspace
                .read_with(cx, |workspace, cx| workspace.project().read(cx).is_local())?;
            let path = base.worktree.path.clone();
            let head = if is_local {
                cx.background_spawn(async move { head_of_linked_worktree(&path) })
                    .await
            } else {
                None
            };
            (
                base.repository
                    .upgrade()
                    .context("The project was closed")?,
                Some(head.unwrap_or(base.worktree.branch)),
                base.worktree.path,
            )
        }
        None => {
            let (repository, root) = plan
                .workspace
                .read_with(cx, |workspace, cx| {
                    repository_around(workspace, plan.directory.as_deref(), cx)
                })?
                .context("A worktree needs a Git repository, and this folder is in none")?;
            (repository, None, root)
        }
    };
    let taken: Vec<String> = repository
        .update(cx, |repository, _| repository.branches())
        .await??
        .iter()
        .map(|branch| branch.name().to_string())
        .collect();
    let (branch, path) = cx.update(|cx| -> Result<_> {
        let setting = &ProjectSettings::get_global(cx).git.worktree_directory;
        let repository = repository.read(cx);
        for branch in branch_names(&plan.title) {
            if taken.contains(&branch) {
                continue;
            }
            let path = repository.path_for_new_linked_worktree(&branch, setting)?;
            // Two tasks of one name started together: neither is a branch yet.
            let claimed = cx
                .try_global::<Orchestration>()
                .is_some_and(|orchestration| orchestration.claimed.contains(&path));
            if !claimed {
                return Ok((branch, path));
            }
        }
        anyhow::bail!("There are too many branches named like this task")
    })?;
    cx.update(|cx| {
        super::orchestration(cx).claimed.insert(path.clone());
    });
    let target = CreateWorktreeTarget::NewBranch {
        branch_name: branch.clone(),
        base_sha: from,
    };
    let mut made = repository
        .update(cx, |repository, cx| {
            repository.create_worktree(target, path.clone(), cx)
        })
        .fuse();
    let mut late = cx.background_executor().timer(CHECKOUT_WITHIN).fuse();
    let made = select_biased! {
        made = made => made.map_err(anyhow::Error::from).flatten(),
        _ = late => Err(anyhow::anyhow!("Git took too long")),
    };
    // Git makes the branch before the files, and may fail between the two.
    made.with_context(|| {
        format!(
            "making a worktree on the new branch {branch}, which may be left behind, as may {}",
            path.display()
        )
    })?;
    let host = plan.workspace.read_with(cx, |workspace, cx| {
        BypassHost::for_project(workspace.project().read(cx), cx)
    });
    if let Ok(Some(host)) = host {
        cx.update(|cx| {
            let anchor = repository.read(cx).original_repo_abs_path.clone();
            CheckoutNotesStore::global(cx).update(cx, |notes, cx| {
                notes.start(
                    &host,
                    &path,
                    &anchor,
                    |notes| notes.set_note(&plan.title),
                    cx,
                )
            });
        });
    }
    let inside = plan
        .directory
        .as_deref()
        .and_then(|directory| directory.strip_prefix(&root).ok())
        // An untracked folder is not in the new checkout.
        .map(|below| path.join(below))
        .unwrap_or_else(|| path.clone());
    let worktree = Worktree { path, branch };
    let checkout = Checkout {
        worktree: worktree.clone(),
        repository: repository.downgrade(),
    };
    cx.update(|cx| super::orchestration(cx).checkouts.insert(task, checkout));
    let inside = if inside == worktree.path || exists(&inside, plan, cx).await {
        inside
    } else {
        worktree.path.clone()
    };
    Ok((worktree, inside))
}

async fn exists(directory: &Path, plan: &Plan, cx: &mut AsyncApp) -> bool {
    let found = plan.workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .resolve_abs_path(&directory.to_string_lossy(), cx)
    });
    match found {
        Ok(found) => found.await.is_some(),
        Err(_) => false,
    }
}

/// The checkout made for a task that the agent in `tab` works in, if any.
pub(super) fn checkout_of(tab: TabId, cx: &App) -> Option<Checkout> {
    let orchestration = cx.try_global::<Orchestration>()?;
    let task = orchestration.ledger.task_of(tab)?.id;
    orchestration.checkouts.get(&task).cloned()
}

/// The innermost repository of the project around `directory`, and its root.
/// The first one when no folder is known.
pub(super) fn repository_around(
    workspace: &Workspace,
    directory: Option<&Path>,
    cx: &App,
) -> Option<(Entity<Repository>, PathBuf)> {
    let repositories = workspace.project().read(cx).repositories(cx);
    let roots = repositories.values().map(|repository| {
        let root = repository.read(cx).work_directory_abs_path.to_path_buf();
        (repository.clone(), root)
    });
    match directory {
        Some(directory) => roots
            .filter(|(_, root)| directory.starts_with(root))
            .max_by_key(|(_, root)| root.components().count()),
        None => roots.min_by(|(_, a), (_, b)| a.cmp(b)),
    }
}

/// `agent-<title>`, then with `-2` and so on after it. The title is another
/// agent's text, and only what is plain in it goes into a branch and a path.
fn branch_names(title: &str) -> impl Iterator<Item = String> {
    let mut slug = String::new();
    for character in title.chars() {
        if slug.len() >= MAX_SLUG_CHARS {
            break;
        }
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() {
        "agent-task".to_string()
    } else {
        format!("agent-{slug}")
    };
    (1..=MAX_BRANCH_NAMES).map(move |number| match number {
        1 => base.clone(),
        _ => format!("{base}-{number}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_worktree_is_named_as_git_names_it() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(head_of_linked_worktree(folder.path()), None);
        std::fs::write(
            folder.path().join(".git"),
            "gitdir: /home/me/app/.git/worktrees/app2\n",
        )
        .unwrap();
        assert_eq!(
            head_of_linked_worktree(folder.path()).as_deref(),
            Some("worktrees/app2/HEAD")
        );
    }

    #[test]
    fn a_branch_is_named_after_the_task_and_nothing_else_gets_in() {
        let first = |title: &str| branch_names(title).next().unwrap();
        assert_eq!(first("Fix the login (again)!"), "agent-fix-the-login-again");
        assert_eq!(first("../../etc"), "agent-etc");
        assert_eq!(first("Sửa lỗi"), "agent-s-a-l-i");
        assert_eq!(first("修正"), "agent-task");
        assert_eq!(first(""), "agent-task");
        assert!(first(&"x".repeat(500)).len() < 60);
        assert_eq!(branch_names("a").nth(1).unwrap(), "agent-a-2");
    }
}
