//! Starting the agents of tasks, at once or when what they wait for is there,
//! each in a checkout of its own when asked for.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use agent_toolkit::orchestration::{self, Condition, Outcome, TabId, Worktree};
use anyhow::{Context as _, Result, bail, ensure};
use futures::{FutureExt as _, select_biased};
use git::repository::CreateWorktreeTarget;
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, WeakEntity};
use project::{git_store::Repository, project_settings::ProjectSettings};
use settings::Settings as _;
use workspace::Workspace;

use super::{ModelChoice, Orchestration, change, ledger, settle_failed_start, tab_id};
use crate::{
    agents_settings::AgentsSettings, checkout_notes::CheckoutNotesStore,
    permission_bypass::BypassHost,
};

/// How many names are tried for a new branch before giving up. An automation
/// makes one at every run, and nothing deletes them for the user.
const MAX_BRANCH_NAMES: usize = 100_000;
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
    pub(super) model: ModelChoice,
    /// The checkout made for this task or for an earlier try of it, which a
    /// further try works in again.
    pub(super) worktree: Option<Worktree>,
    /// The task that tries this one again, once there is one.
    pub(super) retried_as: Option<u64>,
}

/// A checkout made for an agent, and the repository it belongs to, which is
/// asked for further ones branching off it.
#[derive(Clone)]
pub(crate) struct Checkout {
    pub(crate) worktree: Worktree,
    pub(super) repository: WeakEntity<Repository>,
}

/// What it takes to try `task` again: what it was given, what it has to wait
/// for now, and what the user has to have decided.
pub(super) fn again(
    coordinator: TabId,
    task: u64,
    note: Option<&str>,
    cx: &App,
) -> Result<(Plan, Vec<u64>, Option<Condition>)> {
    let orchestration = cx
        .try_global::<Orchestration>()
        .context("You started no agent yet")?;
    let earlier = orchestration.ledger.task(coordinator, task)?;
    match earlier.outcome {
        Outcome::Running => bail!("Task {task} is still running; end it with stop_agent first"),
        Outcome::Waiting => bail!("Task {task} has not started yet"),
        Outcome::Succeeded { .. } => {
            bail!("Task {task} succeeded; give a further task with start_agent")
        }
        Outcome::Failed { .. } | Outcome::Ended | Outcome::Stopped | Outcome::Skipped { .. } => {}
    }
    // Its checkout may not be there yet, and another would be made.
    ensure!(
        !orchestration.starting.contains(&task),
        "Task {task} is still being stopped; try again in a moment"
    );
    let mut plan = orchestration.plans.get(&task).cloned().with_context(|| {
        format!("What task {task} was given is no longer known; start it anew with start_agent")
    })?;
    if let Some(next) = plan.retried_as {
        bail!("Task {task} was tried again already, as task {next}; retry that one");
    }
    let after: Vec<u64> = earlier
        .after
        .iter()
        .map(|id| latest_try(&orchestration.plans, *id))
        .collect();
    for id in &after {
        let before = orchestration
            .ledger
            .task(coordinator, *id)
            .with_context(|| {
                format!("Task {task} waited for task {id}, which is no longer known")
            })?;
        ensure!(
            !before.outcome.settled() || matches!(before.outcome, Outcome::Succeeded { .. }),
            "Task {task} waited for task {id}, which did not succeed: retry task {id} first"
        );
    }
    if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
        plan.task = format!(
            "{}\n\nThis was tried before. What to do differently this time:\n{note}",
            plan.task
        );
        orchestration::check_length(&plan.task)?;
    }
    Ok((plan, after, earlier.only_if.clone()))
}

fn latest_try(plans: &HashMap<u64, Plan>, mut task: u64) -> u64 {
    // A later try has a higher number, so this ends.
    while let Some(next) = plans
        .get(&task)
        .and_then(|plan| plan.retried_as)
        .filter(|next| *next > task)
    {
        task = next;
    }
    task
}

/// Starts `task`'s agent. The task fails when that does.
pub(super) async fn start(task: u64, plan: Plan, cx: &mut AsyncApp) -> Result<()> {
    let on_its_way = cx.update(|cx| {
        super::orchestration(cx).starting.insert(task);
        crate::automations::OnItsWay::note(cx)
    });
    let started = try_start(task, plan, cx).await;
    drop(on_its_way);
    cx.update(|cx| super::orchestration(cx).starting.remove(&task));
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
        directory = Some(inside.clone());
        cx.update(|cx| {
            if let Some(kept) = super::orchestration(cx).plans.get_mut(&task) {
                kept.directory = Some(inside);
                kept.own_worktree = false;
                kept.worktree = Some(worktree.clone());
            }
            change(cx, |ledger| ledger.set_worktree(task, worktree))
        });
    } else if let Some(worktree) = &plan.worktree {
        // A terminal given a folder that is not there starts somewhere else.
        let inside = directory.as_deref().unwrap_or(&worktree.path);
        ensure!(
            exists(inside, &plan.workspace, cx).await,
            "The worktree it was tried in is gone: {}",
            worktree.path.display()
        );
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
                plan.model.clone(),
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
    let orchestration = cx.try_global::<Orchestration>()?;
    orchestration
        .checkouts
        .values()
        .chain(orchestration.tab_checkouts.values())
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

/// What a new checkout starts from, and the folder it is to stand in for.
struct BranchPoint {
    repository: Entity<Repository>,
    /// What the new branch starts at; `None` for `HEAD`.
    from: Option<String>,
    /// The root of the checkout `directory` is in.
    root: PathBuf,
    directory: Option<PathBuf>,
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
    let at = BranchPoint {
        repository,
        from,
        root,
        directory: plan.directory.clone(),
    };
    let (checkout, inside) = add_worktree(&plan.workspace, at, &plan.title, cx).await?;
    let worktree = checkout.worktree.clone();
    cx.update(|cx| super::orchestration(cx).checkouts.insert(task, checkout));
    Ok((worktree, inside))
}

/// A new checkout of the repository `project` is in, on a new branch named
/// after `title`, from its `HEAD` or from the branch `base`. Returns it with
/// the folder in it that matches `project`.
pub(crate) async fn add_project_worktree(
    workspace: &WeakEntity<Workspace>,
    project: &Path,
    base: Option<&str>,
    title: &str,
    cx: &mut AsyncApp,
) -> Result<(Checkout, PathBuf)> {
    // A project opened just now does not know its repositories yet.
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.project().read(cx).wait_for_initial_scan(cx)
        })?
        .await;
    let (repository, root) = workspace
        .read_with(cx, |workspace, cx| {
            repository_around(workspace, Some(project), cx)
        })?
        .context("A worktree needs a Git repository, and this folder is in none")?;
    let from = match base {
        None => None,
        Some(base) => {
            let branches = repository
                .update(cx, |repository, _| repository.branches())
                .await??;
            let branch = branches
                .iter()
                .find(|branch| branch.name() == base)
                .with_context(|| format!("There is no branch {base}"))?;
            // By its commit where that is known: a branch made from a remote
            // one by name would track it, and a push could go there.
            Some(match &branch.most_recent_commit {
                Some(commit) => commit.sha.to_string(),
                None => branch.ref_name.to_string(),
            })
        }
    };
    let at = BranchPoint {
        repository,
        from,
        root,
        directory: Some(project.to_path_buf()),
    };
    add_worktree(workspace, at, title, cx).await
}

async fn add_worktree(
    workspace: &WeakEntity<Workspace>,
    at: BranchPoint,
    title: &str,
    cx: &mut AsyncApp,
) -> Result<(Checkout, PathBuf)> {
    let BranchPoint {
        repository,
        from,
        root,
        directory,
    } = at;
    let mut taken = local_branches(&repository, cx).await?;
    let (branch, path, claim) = loop {
        let (branch, path) = cx.update(|cx| -> Result<_> {
            let setting = &ProjectSettings::get_global(cx).git.worktree_directory;
            let repository = repository.read(cx);
            for branch in branch_names(title) {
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
        let claim = Claim::new(path.clone(), cx);
        // One that gave its claim back since `taken` was read has a branch
        // that is not in it.
        taken = local_branches(&repository, cx).await?;
        if !taken.contains(&branch) {
            break (branch, path, claim);
        }
    };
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
    drop(claim);
    // Git makes the branch before the files, and may fail between the two.
    made.with_context(|| {
        format!(
            "making a worktree on the new branch {branch}, which may be left behind, as may {}",
            path.display()
        )
    })?;
    let host = workspace.read_with(cx, |workspace, cx| {
        BypassHost::for_project(workspace.project().read(cx), cx)
    });
    if let Ok(Some(host)) = host {
        cx.update(|cx| {
            let anchor = repository.read(cx).original_repo_abs_path.clone();
            CheckoutNotesStore::global(cx).update(cx, |notes, cx| {
                notes.start(&host, &path, &anchor, |notes| notes.set_note(title), cx)
            });
        });
    }
    let inside = directory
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
    let inside = if inside == worktree.path || exists(&inside, workspace, cx).await {
        inside
    } else {
        worktree.path
    };
    Ok((checkout, inside))
}

async fn local_branches(
    repository: &Entity<Repository>,
    cx: &mut AsyncApp,
) -> Result<HashSet<String>> {
    Ok(repository
        .update(cx, |repository, _| repository.branches())
        .await??
        .iter()
        .map(|branch| branch.name().to_string())
        .collect())
}

/// A worktree path kept for the one making it, until this is dropped: when
/// making it has ended, one way or the other, or nobody waits for it any more.
struct Claim {
    path: PathBuf,
    cx: AsyncApp,
}

impl Claim {
    fn new(path: PathBuf, cx: &mut AsyncApp) -> Self {
        cx.update(|cx| super::orchestration(cx).claimed.insert(path.clone()));
        Self {
            path,
            cx: cx.clone(),
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.path);
        // Not here and now: a task may be dropped in the middle of an update.
        self.cx
            .spawn(async move |cx| {
                cx.update(|cx| {
                    super::orchestration(cx).claimed.remove(&path);
                })
            })
            .detach();
    }
}

async fn exists(directory: &Path, workspace: &WeakEntity<Workspace>, cx: &mut AsyncApp) -> bool {
    let found = workspace.read_with(cx, |workspace, cx| {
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
    match orchestration.ledger.task_of(tab) {
        Some(task) => orchestration.checkouts.get(&task.id).cloned(),
        None => orchestration.tab_checkouts.get(&tab).cloned(),
    }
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
    use gpui::{Task, TestAppContext};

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
        assert_eq!(branch_names("a").nth(999).unwrap(), "agent-a-1000");
    }

    /// A project that is one repository, kept in memory.
    struct Project {
        workspace: Entity<Workspace>,
        fs: std::sync::Arc<fs::FakeFs>,
        root: PathBuf,
        _folder: tempfile::TempDir,
    }

    async fn project(cx: &mut TestAppContext) -> Project {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            crate::init(cx);
        });
        cx.executor().allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("app");
        std::fs::create_dir(&root).unwrap();
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(&root, serde_json::json!({ ".git": {} }))
            .await;
        let project = project::Project::test(fs.clone(), [root.as_path()], cx).await;
        let window =
            cx.add_window(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi, _| multi.workspace().clone())
            .unwrap();
        cx.run_until_parked();
        Project {
            workspace,
            fs,
            root,
            _folder: folder,
        }
    }

    /// Makes a worktree for a task called "x", and gives the name of its branch.
    fn make(project: &Project, cx: &mut TestAppContext) -> Task<Result<String>> {
        let workspace = project.workspace.downgrade();
        let root = project.root.clone();
        cx.spawn(async move |mut cx| {
            let (checkout, _) = add_project_worktree(&workspace, &root, None, "x", &mut cx).await?;
            Ok(checkout.worktree.branch)
        })
    }

    fn claims(cx: &mut TestAppContext) -> usize {
        cx.update(|cx| {
            cx.try_global::<Orchestration>()
                .map_or(0, |orchestration| orchestration.claimed.len())
        })
    }

    /// Starts one and stops Git before it gets to the checkout.
    fn made_by_a_git_that_hangs(
        project: &Project,
        cx: &mut TestAppContext,
    ) -> (Task<Result<String>>, impl Sized + use<>) {
        let making = make(project, cx);
        while claims(cx) == 0 {
            assert!(cx.executor().tick(), "no path was claimed");
        }
        let repository = project.workspace.read_with(cx, |workspace, cx| {
            repository_around(workspace, None, cx).unwrap().0
        });
        // Git does one thing at a time, so this holds back what comes after.
        let hangs = repository.update(cx, |repository, _| {
            repository.send_job(None, |_, _| futures::future::pending::<()>())
        });
        cx.run_until_parked();
        (making, hangs)
    }

    #[gpui::test]
    async fn a_path_is_claimed_only_while_its_worktree_is_made(cx: &mut TestAppContext) {
        let project = project(cx).await;
        assert_eq!(make(&project, cx).await.unwrap(), "agent-x");
        cx.run_until_parked();
        assert_eq!(claims(cx), 0);
        assert_eq!(make(&project, cx).await.unwrap(), "agent-x-2");
    }

    #[gpui::test]
    async fn a_task_that_failed_can_be_tried_under_the_same_name(cx: &mut TestAppContext) {
        let project = project(cx).await;
        let failing = |message: Option<&str>| {
            project
                .fs
                .with_git_state(&project.root.join(".git"), true, |state| {
                    state.simulated_create_worktree_error = message.map(str::to_string);
                })
                .unwrap();
        };
        failing(Some("disk full"));
        for _ in 0..2 {
            let error = make(&project, cx).await.unwrap_err();
            assert!(format!("{error:#}").contains("disk full"), "{error:#}");
            cx.run_until_parked();
        }
        assert_eq!(claims(cx), 0);
        failing(None);
        assert_eq!(make(&project, cx).await.unwrap(), "agent-x");
    }

    #[gpui::test]
    async fn a_git_that_takes_too_long_gives_the_path_back(cx: &mut TestAppContext) {
        let project = project(cx).await;
        let (making, _hangs) = made_by_a_git_that_hangs(&project, cx);
        cx.executor()
            .advance_clock(CHECKOUT_WITHIN + Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(claims(cx), 0);
        let error = making.await.unwrap_err();
        assert!(
            format!("{error:#}").contains("Git took too long"),
            "{error:#}"
        );
    }

    #[gpui::test]
    async fn a_task_dropped_while_git_works_gives_the_path_back(cx: &mut TestAppContext) {
        let project = project(cx).await;
        let (making, _hangs) = made_by_a_git_that_hangs(&project, cx);
        drop(making);
        cx.run_until_parked();
        assert_eq!(claims(cx), 0);
    }

    #[gpui::test(iterations = 10)]
    async fn two_made_at_once_never_get_the_same_path(cx: &mut TestAppContext) {
        let project = project(cx).await;
        let first = make(&project, cx);
        let second = make(&project, cx);
        let mut branches = [first.await.unwrap(), second.await.unwrap()];
        branches.sort();
        assert_eq!(branches, ["agent-x", "agent-x-2"]);
        cx.run_until_parked();
        assert_eq!(claims(cx), 0);
    }

    /// The branches are read before the other one made its own, and the other
    /// one's claim is gone by the time they are looked at.
    #[gpui::test]
    async fn branches_read_too_early_do_not_give_one_path_twice(cx: &mut TestAppContext) {
        let project = project(cx).await;
        let workspace = project.workspace.downgrade();
        let mut late_cx = cx.to_async();
        // So that its first poll gets as far as asking for the branches.
        let scanned = project.workspace.read_with(cx, |workspace, cx| {
            let scan = workspace.project().read(cx).wait_for_initial_scan(cx);
            scan.now_or_never().is_some()
        });
        assert!(scanned);
        let mut late = std::pin::pin!(add_project_worktree(
            &workspace,
            &project.root,
            None,
            "x",
            &mut late_cx
        ));
        assert!((&mut late).now_or_never().is_none());
        assert_eq!(make(&project, cx).await.unwrap(), "agent-x");
        cx.run_until_parked();
        let (checkout, _) = late.await.unwrap();
        assert_eq!(checkout.worktree.branch, "agent-x-2");
    }
}
