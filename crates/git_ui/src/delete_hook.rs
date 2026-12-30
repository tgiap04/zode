//! The `delete_worktree` tasks a project runs in a worktree before it is
//! removed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, bail};
use collections::HashSet;
use futures::FutureExt as _;
use git::repository::Worktree;
use gpui::{App, AsyncWindowContext, Entity, Global, PromptLevel, WeakEntity};
use i18n::{error_text, t, tr};
use project::git_store::Repository;
use task::{HideStrategy, RevealStrategy, SpawnInTerminal, TaskId};
use terminal::Terminal;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

/// How long the tasks have, all of them together.
pub(crate) const TIME_LIMIT: Duration = Duration::from_secs(60);

/// The lines of a failed task's terminal that the question repeats.
const OUTPUT_LINES: usize = 12;

/// The worktrees whose tasks are running, so that a second removal of one does
/// not run them again beside the first.
#[derive(Clone, Default)]
struct Removing(Rc<RefCell<HashSet<PathBuf>>>);

impl Global for Removing {}

/// Takes the worktree off that list however the removal ends, also when its
/// window is closed.
struct RemovalUnderWay {
    removing: Removing,
    checkout: PathBuf,
}

impl RemovalUnderWay {
    /// `None` when another removal of it is under way.
    fn begin(checkout: &Path, cx: &mut App) -> Option<Self> {
        let removing = cx.default_global::<Removing>().clone();
        let is_new = removing.0.borrow_mut().insert(checkout.to_path_buf());
        is_new.then(|| Self {
            removing,
            checkout: checkout.to_path_buf(),
        })
    }
}

impl Drop for RemovalUnderWay {
    fn drop(&mut self) {
        self.removing.0.borrow_mut().remove(&self.checkout);
    }
}

/// Leave to remove a worktree. Held until Git has answered, so that a second
/// removal does not run the tasks again meanwhile.
#[must_use]
pub(crate) struct Removal {
    _under_way: Option<RemovalUnderWay>,
}

struct Failure {
    task: String,
    reason: FailureReason,
    output: Vec<String>,
}

/// Whether the removal of the worktree at `checkout`, without force, may go on:
/// it may once its tasks have passed, or the user says to remove it all the same.
/// An error is Git's reason to refuse it, found before any task ran.
/// `worktrees` are the repository's. Everything asked before a removal is still
/// asked; this only ever adds a question.
pub(crate) async fn before_removal(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    checkout: &Path,
    worktrees: &[Worktree],
    cx: &mut AsyncWindowContext,
) -> Result<Option<Removal>> {
    // There is no folder to run anything in.
    if worktrees
        .iter()
        .any(|worktree| worktree.path == checkout && worktree.is_prunable)
    {
        return Ok(Some(Removal { _under_way: None }));
    }
    let main_checkout = worktrees
        .iter()
        .find(|worktree| worktree.is_main)
        .map(|worktree| worktree.path.clone());
    let others: Vec<PathBuf> = worktrees
        .iter()
        .map(|worktree| worktree.path.clone())
        .collect();
    let Ok(tasks) = workspace.read_with(cx, |workspace, cx| {
        workspace.delete_worktree_tasks(checkout, main_checkout.as_deref(), &others, cx)
    }) else {
        return Ok(None);
    };
    if tasks.is_empty() {
        return Ok(Some(Removal { _under_way: None }));
    }

    let Some(under_way) = cx.update(|_, cx| RemovalUnderWay::begin(checkout, cx))? else {
        workspace.update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<Removing>(),
                    tr!(
                        "{checkout} is already being removed",
                        checkout = checkout.display()
                    ),
                ),
                cx,
            );
        })?;
        return Ok(None);
    };

    // What the tasks shut down is still needed when Git would keep the
    // worktree.
    let refusal = repository
        .update(cx, |repository, _| {
            repository.check_worktree_removal(checkout.to_path_buf())
        })
        .await?;
    match refusal {
        Ok(None) => {}
        Ok(Some(refusal)) => bail!(refusal),
        Err(error) => {
            let detail = tr!(
                "Zode could not check whether Git would remove {path}: {error}\n\nRemoving it \
                 runs its delete_worktree tasks first, and Git may still refuse afterwards.",
                path = checkout.display(),
                error = error_text(&error)
            );
            if !ask(&detail, cx).await {
                return Ok(None);
            }
        }
    }

    let may_go = match run(workspace, checkout, tasks, cx).await {
        None => true,
        Some(failure) => ask(&failure.describe(checkout), cx).await,
    };
    Ok(may_go.then_some(Removal {
        _under_way: Some(under_way),
    }))
}

async fn run(
    workspace: &WeakEntity<Workspace>,
    checkout: &Path,
    tasks: Vec<SpawnInTerminal>,
    cx: &mut AsyncWindowContext,
) -> Option<Failure> {
    let name = checkout
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut time_is_up = cx.background_executor().timer(TIME_LIMIT).fuse();
    for mut task in tasks {
        task.label = format!("{} ({name})", task.label);
        task.full_label = format!("{} ({name})", task.full_label);
        // Stays open when it fails, so that its output can be read.
        task.hide = HideStrategy::OnSuccess;
        task.reveal = RevealStrategy::NoFocus;
        task.use_new_terminal = false;
        task.allow_concurrent_runs = true;
        // The worktree about to go is the one on this machine.
        task.executor = None;
        let id = task.id.clone();
        let label = task.label.clone();

        let spawned = workspace.update_in(cx, |workspace, window, cx| {
            workspace.spawn_in_terminal(task, window, cx)
        });
        let status = match spawned {
            Ok(spawned) => {
                let mut spawned = spawned.fuse();
                futures::select_biased! {
                    status = spawned => Some(status),
                    _ = time_is_up => None,
                }
            }
            Err(error) => Some(Some(Err(error))),
        };
        let timed_out = status.is_none();
        let reason = match status {
            Some(Some(Ok(status))) if status.success() => continue,
            Some(Some(Ok(status))) => match status.code() {
                Some(code) => FailureReason::ExitCode(code),
                None => FailureReason::Signal,
            },
            Some(Some(Err(error))) => FailureReason::NotRun(error_text(&error)),
            Some(None) => FailureReason::Unfinished,
            None => FailureReason::TimedOut,
        };
        let output = workspace
            .update(cx, |workspace, cx| {
                let terminals = terminals_of(workspace, &id, cx);
                if timed_out {
                    for terminal in &terminals {
                        terminal.update(cx, |terminal, _| terminal.kill_active_task());
                    }
                }
                terminals
                    .last()
                    .map(|terminal| terminal.read(cx).last_n_non_empty_lines(OUTPUT_LINES))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        return Some(Failure {
            task: label,
            reason,
            output,
        });
    }
    None
}

fn terminals_of(workspace: &Workspace, task: &TaskId, cx: &App) -> Vec<Entity<Terminal>> {
    terminals_in(workspace, cx)
        .into_iter()
        .filter(|terminal| {
            terminal
                .read(cx)
                .task()
                .is_some_and(|state| &state.spawned_task.id == task)
        })
        .collect()
}

/// The terminals in the workspace's panes and in its terminal panel.
pub(crate) fn terminals_in(workspace: &Workspace, cx: &App) -> Vec<Entity<Terminal>> {
    let docked = workspace
        .panel::<TerminalPanel>(cx)
        .map(|panel| {
            panel
                .read(cx)
                .panes()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    workspace
        .panes()
        .iter()
        .chain(&docked)
        .flat_map(|pane| {
            pane.read(cx)
                .items()
                .filter_map(|item| item.act_as::<TerminalView>(cx))
                .collect::<Vec<_>>()
        })
        .map(|view| view.read(cx).terminal().clone())
        .collect()
}

enum FailureReason {
    ExitCode(i32),
    Signal,
    NotRun(String),
    Unfinished,
    TimedOut,
}

impl Failure {
    fn describe(&self, checkout: &Path) -> String {
        let task = &self.task;
        let path = checkout.display();
        let mut detail = match &self.reason {
            FailureReason::ExitCode(code) => tr!(
                "The task \u{201c}{task}\u{201d} failed with exit code {code} in {path}.",
                task,
                code,
                path
            ),
            FailureReason::Signal => tr!(
                "The task \u{201c}{task}\u{201d} was ended by a signal in {path}.",
                task,
                path
            ),
            FailureReason::NotRun(error) => tr!(
                "The task \u{201c}{task}\u{201d} could not be run: {error} in {path}.",
                task,
                error,
                path
            ),
            FailureReason::Unfinished => tr!(
                "The task \u{201c}{task}\u{201d} did not finish in {path}.",
                task,
                path
            ),
            FailureReason::TimedOut => tr!(
                "The task \u{201c}{task}\u{201d} was stopped after {seconds} seconds in {path}.",
                task,
                seconds = TIME_LIMIT.as_secs(),
                path
            ),
        };
        if !self.output.is_empty() {
            detail.push_str("\n\n");
            detail.push_str(&self.output.join("\n"));
        }
        detail
    }
}

async fn ask(detail: &str, cx: &mut AsyncWindowContext) -> bool {
    let Ok(answer) = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            t("Remove the worktree anyway?"),
            Some(detail),
            &[
                gpui::PromptButton::new(t("Remove Anyway")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        )
    }) else {
        return false;
    };
    answer.await.ok() == Some(0)
}

#[cfg(test)]
pub(crate) mod fake_tasks {
    use std::cell::{Cell, RefCell};
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt as _;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt as _;
    use std::process::ExitStatus;
    use std::rc::Rc;

    use gpui::{App, Task, Window};
    use task::SpawnInTerminal;
    use workspace::TerminalProvider;

    /// The tasks file of a project with one task to run before a removal.
    pub(crate) const TASKS_JSON: &str =
        r#"[{"label": "down", "command": "stop", "hooks": ["delete_worktree"]}]"#;

    #[derive(Clone, Copy)]
    pub(crate) enum Run {
        Ends(i32),
        Never,
    }

    #[derive(Clone)]
    pub(crate) struct Tasks {
        pub(crate) run: Rc<Cell<Run>>,
        pub(crate) spawned: Rc<RefCell<Vec<SpawnInTerminal>>>,
    }

    impl TerminalProvider for Tasks {
        fn spawn(
            &self,
            task: SpawnInTerminal,
            _window: &mut Window,
            cx: &mut App,
        ) -> Task<Option<anyhow::Result<ExitStatus>>> {
            self.spawned.borrow_mut().push(task);
            match self.run.get() {
                Run::Ends(code) => Task::ready(Some(Ok(exit_status(code)))),
                Run::Never => cx.background_executor().spawn(std::future::pending()),
            }
        }
    }

    fn exit_status(code: i32) -> ExitStatus {
        // Unix keeps the exit code in the second byte of the raw status.
        #[cfg(unix)]
        let status = ExitStatus::from_raw(code << 8);
        #[cfg(windows)]
        let status = ExitStatus::from_raw(code as u32);
        status
    }

    impl Tasks {
        pub(crate) fn new(run: Run) -> Self {
            Self {
                run: Rc::new(Cell::new(run)),
                spawned: Rc::default(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{Entity, TestAppContext, VisualTestContext};
    use workspace::MultiWorkspace;

    use super::fake_tasks::{Run, TASKS_JSON, Tasks};
    use super::*;
    use crate::worktree_service::folder_of_checkouts::{directory, open, repository};

    async fn project_with_a_delete_task(
        run: Run,
        cx: &mut TestAppContext,
    ) -> (Tasks, Entity<MultiWorkspace>, &mut VisualTestContext) {
        let (fs, window, cx) = open(cx).await;
        fs.insert_tree(
            directory(".zode"),
            serde_json::json!({ "tasks.json": TASKS_JSON }),
        )
        .await;
        cx.run_until_parked();
        let tasks = Tasks::new(run);
        let provider = tasks.clone();
        window.update(cx, |window, cx| {
            window
                .workspace()
                .update(cx, |workspace, _| workspace.set_terminal_provider(provider))
        });
        (tasks, window, cx)
    }

    /// `/work` holds the tasks, so it stands as the main checkout here.
    fn worktrees() -> Vec<Worktree> {
        [("", true), ("api-fix", false)]
            .map(|(name, is_main)| Worktree {
                path: directory(name),
                ref_name: None,
                sha: "abc".into(),
                is_main,
                is_bare: false,
                is_prunable: false,
            })
            .into()
    }

    fn remove(
        checkout: PathBuf,
        window: &Entity<MultiWorkspace>,
        cx: &mut VisualTestContext,
    ) -> Rc<Cell<Option<bool>>> {
        let answer = Rc::new(Cell::new(None));
        let workspace = window.read_with(cx, |window, _| window.workspace().downgrade());
        let repository = repository("api", window, cx);
        cx.update(|window, cx| {
            let answer = answer.clone();
            window
                .spawn(cx, async move |cx| {
                    let go_on =
                        before_removal(&workspace, &repository, &checkout, &worktrees(), cx).await;
                    answer.set(go_on.ok().map(|removal| removal.is_some()));
                })
                .detach();
        });
        cx.run_until_parked();
        answer
    }

    #[gpui::test]
    async fn a_task_that_passes_lets_the_removal_go_on(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Ends(0), cx).await;
        let answer = remove(directory("api-fix"), &window, cx);
        assert_eq!(answer.get(), Some(true));
        assert!(!cx.has_pending_prompt());
        let spawned = tasks.spawned.borrow();
        assert_eq!(spawned.len(), 1);
        assert_eq!(spawned[0].cwd, Some(directory("api-fix")));
        assert_eq!(spawned[0].label, "down (api-fix)");
    }

    #[gpui::test]
    async fn a_task_that_fails_asks_before_anything_is_removed(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Ends(3), cx).await;
        for (button, go_on) in [("Cancel", false), ("Remove Anyway", true)] {
            let answer = remove(directory("api-fix"), &window, cx);
            assert_eq!(answer.get(), None, "nothing is decided yet");
            let (_, detail) = cx.pending_prompt().expect("the user is asked");
            assert!(detail.contains("down (api-fix)"), "{detail}");
            assert!(detail.contains("exit code 3"), "{detail}");
            cx.simulate_prompt_answer(button);
            cx.run_until_parked();
            assert_eq!(answer.get(), Some(go_on), "{button}");
        }
        assert_eq!(tasks.spawned.borrow().len(), 2);
    }

    #[gpui::test]
    async fn a_task_that_never_ends_is_given_up_after_a_minute(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Never, cx).await;
        let answer = remove(directory("api-fix"), &window, cx);
        cx.executor()
            .advance_clock(TIME_LIMIT - Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt(), "it still has a second");

        // A second removal of the same worktree waits for the first.
        let again = remove(directory("api-fix"), &window, cx);
        assert_eq!(again.get(), Some(false));
        let told = window.read_with(cx, |window, cx| {
            let workspace = window.workspace().read(cx);
            workspace
                .notification_ids()
                .contains(&NotificationId::unique::<Removing>())
        });
        assert!(told, "the user is told why nothing happens");
        assert_eq!(tasks.spawned.borrow().len(), 1);

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("the user is asked");
        assert!(detail.contains("60 seconds"), "{detail}");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(answer.get(), Some(false));

        tasks.run.set(Run::Ends(0));
        let answer = remove(directory("api-fix"), &window, cx);
        assert_eq!(answer.get(), Some(true), "it can be tried again");
    }

    #[gpui::test]
    async fn the_tasks_do_not_run_again_while_git_removes_the_worktree(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Ends(0), cx).await;
        let workspace = window.read_with(cx, |window, _| window.workspace().downgrade());
        let repository = repository("api", &window, cx);
        let removal = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let checkout = directory("api-fix");
                before_removal(&workspace, &repository, &checkout, &worktrees(), cx).await
            })
        });
        let removal = removal.await.expect("nothing to refuse");
        assert!(removal.is_some());
        let again = remove(directory("api-fix"), &window, cx);
        assert_eq!(again.get(), Some(false));
        assert_eq!(tasks.spawned.borrow().len(), 1);
        drop(removal);
        let again = remove(directory("api-fix"), &window, cx);
        assert_eq!(again.get(), Some(true));
    }

    #[gpui::test]
    async fn a_worktree_already_gone_has_nothing_to_run_in(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Ends(3), cx).await;
        let workspace = window.read_with(cx, |window, _| window.workspace().downgrade());
        let repository = repository("api", &window, cx);
        let mut worktrees = worktrees();
        worktrees[1].is_prunable = true;
        let gone = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let checkout = directory("api-fix");
                before_removal(&workspace, &repository, &checkout, &worktrees, cx).await
            })
        });
        assert!(gone.await.expect("nothing to refuse").is_some());
        assert!(tasks.spawned.borrow().is_empty());
    }

    fn fake_fs(window: &Entity<MultiWorkspace>, cx: &mut VisualTestContext) -> Arc<fs::FakeFs> {
        window.read_with(cx, |window, cx| {
            let project = window.workspace().read(cx).project().read(cx);
            project.fs().as_fake()
        })
    }

    #[gpui::test]
    async fn no_task_runs_for_a_worktree_git_would_keep(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Ends(0), cx).await;
        let git_dir = directory("api/.git");
        let changed = fake_fs(&window, cx).with_git_state(&git_dir, false, |state| {
            state
                .worktree_removal_refusals
                .insert(directory("api-fix"), "contains modified files".into());
        });
        changed.expect("the repository is there");
        let workspace = window.read_with(cx, |window, _| window.workspace().downgrade());
        let repository = repository("api", &window, cx);
        let checked = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let checkout = directory("api-fix");
                before_removal(&workspace, &repository, &checkout, &worktrees(), cx).await
            })
        });
        let refusal = checked.await.err().expect("Git would refuse");
        assert_eq!(refusal.to_string(), "contains modified files");
        assert!(tasks.spawned.borrow().is_empty());
        assert!(!cx.has_pending_prompt());
    }

    #[gpui::test]
    async fn a_worktree_that_cannot_be_checked_is_asked_about_first(cx: &mut TestAppContext) {
        let (tasks, window, cx) = project_with_a_delete_task(Run::Ends(0), cx).await;
        let git_dir = directory("api/.git");
        let changed = fake_fs(&window, cx).with_git_state(&git_dir, false, |state| {
            state.simulated_removal_check_error = Some("the host is too old".into());
        });
        changed.expect("the repository is there");
        for (button, go_on, runs) in [("Cancel", false, 0), ("Remove Anyway", true, 1)] {
            let answer = remove(directory("api-fix"), &window, cx);
            assert_eq!(answer.get(), None, "nothing is decided yet");
            let (_, detail) = cx.pending_prompt().expect("the user is asked");
            assert!(detail.contains("the host is too old"), "{detail}");
            assert!(tasks.spawned.borrow().is_empty(), "nothing ran yet");
            cx.simulate_prompt_answer(button);
            cx.run_until_parked();
            assert_eq!(answer.get(), Some(go_on), "{button}");
            assert_eq!(tasks.spawned.borrow().len(), runs, "{button}");
        }
    }

    #[gpui::test]
    async fn a_worktree_can_be_removed_after_its_window_closed_midway(cx: &mut TestAppContext) {
        let (_tasks, window, cx) = project_with_a_delete_task(Run::Never, cx).await;
        remove(directory("api-fix"), &window, cx);
        let under_way = |cx: &mut VisualTestContext| {
            cx.cx
                .update(|cx| cx.default_global::<Removing>().0.borrow().len())
        };
        assert_eq!(under_way(cx), 1);
        cx.update(|window, _| window.remove_window());
        cx.executor().advance_clock(TIME_LIMIT);
        cx.executor().run_until_parked();
        assert_eq!(under_way(cx), 0);
    }
}
