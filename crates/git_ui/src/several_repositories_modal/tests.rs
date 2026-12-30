use std::path::Path;
use std::sync::Arc;

use fs::FakeFs;
use git::repository::GitOperation;
use git::status::{FileStatus, StatusCode, TrackedStatus, UnmergedStatus, UnmergedStatusCode};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use util::path;
use workspace::MultiWorkspace;

use super::*;

fn changes(staged: usize, tracked: usize, new: usize) -> Changes {
    Changes {
        staged,
        tracked,
        new,
        conflicts: 0,
    }
}

#[test]
fn something_staged_anywhere_means_only_staged_changes_are_taken() {
    let take = Take::from([changes(0, 3, 1), changes(1, 2, 0)], true);
    assert_eq!(take, Take::Staged);
    assert_eq!(take.count(changes(0, 3, 1)), 0);

    assert_eq!(Take::from([changes(0, 3, 1)], false), Take::Tracked);
    assert_eq!(Take::Tracked.count(changes(0, 3, 1)), 3);
    assert_eq!(Take::from([changes(0, 3, 1)], true), Take::TrackedAndNew);
    assert_eq!(Take::TrackedAndNew.count(changes(0, 3, 1)), 4);
}

#[test]
fn a_row_says_what_is_left_out() {
    assert_eq!(
        render::change_summary(changes(0, 1, 2), Take::Tracked).0,
        "1 file, 2 new left out"
    );
    assert_eq!(
        render::change_summary(changes(0, 1, 2), Take::Staged).0,
        "0 files staged"
    );
    assert_eq!(
        render::change_summary(changes(0, 0, 0), Take::Tracked).0,
        "No changes"
    );
}

#[test]
fn the_first_line_of_the_message_is_the_title() {
    assert_eq!(
        title_and_body("  Add login \n\n- one\n- two\n"),
        ("Add login".to_string(), "- one\n- two".to_string())
    );
    assert_eq!(title_and_body("Only"), ("Only".to_string(), String::new()));
}

const MODIFIED: FileStatus = FileStatus::Tracked(TrackedStatus {
    index_status: StatusCode::Unmodified,
    worktree_status: StatusCode::Modified,
});

const STAGED: FileStatus = FileStatus::Tracked(TrackedStatus {
    index_status: StatusCode::Modified,
    worktree_status: StatusCode::Unmodified,
});

fn dot_git(name: &str) -> std::path::PathBuf {
    Path::new(path!("/work")).join(name).join(".git")
}

/// Two repositories, `api` and `web`, with a changed file each.
async fn open_modal(
    statuses: [FileStatus; 2],
    cx: &mut TestAppContext,
) -> (
    Arc<FakeFs>,
    Entity<SeveralRepositoriesModal>,
    &mut VisualTestContext,
) {
    open_modal_over([("api", statuses[0]), ("web", statuses[1])], cx).await
}

async fn open_modal_over<'a>(
    repositories: [(&str, FileStatus); 2],
    cx: &'a mut TestAppContext,
) -> (
    Arc<FakeFs>,
    Entity<SeveralRepositoriesModal>,
    &'a mut VisualTestContext,
) {
    zlog::init_test();
    cx.update(|cx| {
        let settings_store = settings::SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
    });
    let fs = FakeFs::new(cx.background_executor.clone());
    for (name, status) in repositories {
        let root = Path::new(path!("/work")).join(name);
        fs.insert_tree(root, json!({ ".git": {}, "main.rs": "new" }))
            .await;
        fs.set_branch_name(&dot_git(name), Some("feature"));
        fs.set_remote_for_repo(
            &dot_git(name),
            "origin",
            format!("https://github.com/octo/{name}.git"),
        );
        fs.set_status_for_repo(&dot_git(name), &[("main.rs", status)]);
    }
    let project = Project::test(fs.clone(), [Path::new(path!("/work"))], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    let modal = workspace.update_in(cx, |workspace, window, cx| {
        open(workspace, window, cx);
        workspace
            .active_modal::<SeveralRepositoriesModal>(cx)
            .expect("the dialog is open")
    });
    modal.update_in(cx, |modal, window, cx| {
        modal
            .message
            .update(cx, |editor, cx| editor.set_text("Add login", window, cx))
    });
    (fs, modal, cx)
}

fn commits(fs: &FakeFs, name: &str) -> usize {
    fs.with_git_state(&dot_git(name), false, |state| state.commit_history.len())
        .expect("the fake repository exists")
}

fn pushed(fs: &FakeFs, name: &str) -> bool {
    fs.with_git_state(&dot_git(name), false, |state| {
        state
            .remote_refs
            .get("origin")
            .is_some_and(|refs| refs.contains_key("refs/heads/feature"))
    })
    .expect("the fake repository exists")
}

fn run(modal: &Entity<SeveralRepositoriesModal>, cx: &mut VisualTestContext) {
    modal.update_in(cx, |modal, window, cx| modal.run(window, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn every_chosen_repository_is_committed_and_pushed(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    modal.update(cx, |modal, _| modal.after = After::Push);
    run(&modal, cx);

    for name in ["api", "web"] {
        assert_eq!(commits(&fs, name), 1, "{name}");
        assert!(pushed(&fs, name), "{name}");
    }
    modal.read_with(cx, |modal, _| assert!(modal.all_done()));
}

#[gpui::test]
async fn a_repository_that_is_not_chosen_is_left_alone(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    modal.update(cx, |modal, _| modal.rows[1].chosen = false);
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 0));
    assert!(!pushed(&fs, "api"), "a push was not asked for");
}

#[gpui::test]
async fn nothing_unstaged_is_committed_next_to_something_staged(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, MODIFIED], cx).await;
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 0));
    modal.read_with(cx, |modal, _| {
        assert!(matches!(modal.rows[1].progress, Progress::Failed(_)));
    });
}

/// GitHub, on which `trunk` is every repository's branch to merge into.
#[derive(Default)]
struct FakeHost {
    opened: std::cell::RefCell<Vec<String>>,
}

impl crate::pull_request_host::PullRequestHost for FakeHost {
    fn target(&self, _: &Repository) -> Option<SharedString> {
        Some("octo/repo".into())
    }

    fn open_form(
        &self,
        _: Entity<Workspace>,
        _: Entity<Repository>,
        _: Option<crate::pull_request_host::LinkedIssue>,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Task<bool> {
        Task::ready(false)
    }

    fn check(
        &self,
        _: Entity<Workspace>,
        repository: Entity<Repository>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        Task::ready(match branch_label(repository.read(cx)).as_str() {
            "trunk" => Err(anyhow::anyhow!("make a branch first")),
            _ => Ok(()),
        })
    }

    fn create(
        &self,
        _: Entity<Workspace>,
        _: Entity<Repository>,
        text: PullRequestText,
        _: askpass::AskPassDelegate,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<OpenedPullRequest>> {
        self.opened.borrow_mut().push(text.title);
        Task::ready(Ok(OpenedPullRequest {
            number: 1,
            url: String::new(),
            was_open: false,
        }))
    }
}

#[gpui::test]
async fn nothing_is_committed_on_the_branch_a_pull_request_would_go_into(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    let host = std::rc::Rc::new(FakeHost::default());
    cx.update(|_, cx| crate::pull_request_host::register_pull_request_host(host.clone(), cx));
    fs.set_branch_name(&dot_git("api"), Some("trunk"));
    cx.run_until_parked();
    modal.update(cx, |modal, _| modal.after = After::PullRequest);
    run(&modal, cx);

    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (0, 1));
    assert!(pushed(&fs, "web"));
    let pushed_from_api = fs
        .with_git_state(&dot_git("api"), false, |state| {
            !state.remote_refs.is_empty()
        })
        .expect("the fake repository exists");
    assert!(!pushed_from_api);
    assert_eq!(*host.opened.borrow(), ["Add login"]);
    modal.read_with(cx, |modal, _| {
        assert_eq!(
            modal.rows[0].progress,
            Progress::Failed("make a branch first".to_string())
        );
    });
}

#[gpui::test]
async fn a_second_try_takes_no_more_than_the_first(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, MODIFIED], cx).await;
    modal.update(cx, |modal, _| modal.after = After::Push);
    run(&modal, cx);
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 0));
    assert!(pushed(&fs, "api"));
    assert!(
        !pushed(&fs, "web"),
        "its earlier commits were not asked for"
    );
}

/// The user changes the files the hook complained of before the next try, which
/// is then to commit them as they are.
#[gpui::test]
async fn a_refused_commit_leaves_nothing_staged(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    let refuse = |refusal: Option<&str>| {
        fs.with_git_state(&dot_git("api"), false, |state| {
            state.simulated_commit_error = refusal.map(str::to_string);
        })
        .expect("the fake repository exists");
    };
    let staged = || {
        fs.with_git_state(&dot_git("api"), false, |state| {
            state.index_contents != state.head_contents
        })
        .expect("the fake repository exists")
    };
    assert!(!staged());
    refuse(Some("the hook says no"));
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (0, 1));
    assert!(!staged());
    modal.read_with(cx, |modal, _| {
        assert_eq!(
            modal.rows[0].progress,
            Progress::Failed("the hook says no".to_string())
        );
    });
    refuse(None);
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 1));
}

/// The outer one's commit would name a commit that is nowhere but here.
#[gpui::test]
async fn a_repository_waits_for_the_one_inside_it(cx: &mut TestAppContext) {
    let repositories = [("api", MODIFIED), ("api/vendor", MODIFIED)];
    let (fs, modal, cx) = open_modal_over(repositories, cx).await;
    let hang_up = |error: Option<&str>| {
        fs.with_git_state(&dot_git("api/vendor"), false, |state| {
            state.simulated_push_error = error.map(str::to_string);
        })
        .expect("the fake repository exists");
    };
    hang_up(Some("the remote hung up"));
    modal.update(cx, |modal, _| modal.after = After::Push);
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "api/vendor")), (0, 1));
    assert!(!pushed(&fs, "api"));

    hang_up(None);
    run(&modal, cx);
    assert_eq!((commits(&fs, "api"), commits(&fs, "api/vendor")), (1, 1));
    assert!(pushed(&fs, "api") && pushed(&fs, "api/vendor"));
}

#[gpui::test]
async fn a_branch_git_would_take_elsewhere_is_not_pushed(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    for (name, remote, url) in [
        ("api", Some("fork"), None),
        ("web", Some("origin"), Some("git@github.com:me/web.git")),
    ] {
        fs.with_git_state(&dot_git(name), false, |state| {
            state.push_settings = git::repository::PushSettings {
                remote: remote.map(str::to_string),
                urls: url.map(str::to_string).into_iter().collect(),
                push_ref: None,
            };
        })
        .expect("the fake repository exists");
    }
    modal.update(cx, |modal, _| modal.after = After::Push);
    run(&modal, cx);
    assert!(!pushed(&fs, "api") && !pushed(&fs, "web"));

    // Only another way to the same repository.
    fs.with_git_state(&dot_git("web"), false, |state| {
        state.push_settings.urls = vec!["git@github.com:octo/web.git".to_string()];
    })
    .expect("the fake repository exists");
    run(&modal, cx);
    assert!(!pushed(&fs, "api") && pushed(&fs, "web"));
}

#[gpui::test]
async fn a_checkout_moved_to_another_branch_meanwhile_is_left_alone(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    let job = Job {
        index: 1,
        branch: Some("feature".to_string()),
        message: "Add login".to_string(),
        take: Take::Tracked,
        concludes: None,
    };
    fs.set_branch_name(&dot_git("web"), Some("other"));
    cx.run_until_parked();
    let carried_out = modal.update_in(cx, |modal, window, cx| {
        modal.after = After::Push;
        cx.spawn_in(window, async move |this, cx| {
            carry_out(&this, job, cx).await
        })
    });
    cx.run_until_parked();
    let error = carried_out.await.expect_err("the branch is another one");
    assert!(error.to_string().contains("on other now, not on feature"));
    assert_eq!(commits(&fs, "web"), 0);
}

#[gpui::test]
async fn a_message_typed_and_not_sent_is_there_the_next_time(cx: &mut TestAppContext) {
    let (_fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    let workspace = modal
        .read_with(cx, |modal, _| modal.workspace.upgrade())
        .expect("the workspace is there");
    let again = workspace.update_in(cx, |workspace, window, cx| {
        assert!(workspace.hide_modal(window, cx));
        open(workspace, window, cx);
        workspace
            .active_modal::<SeveralRepositoriesModal>(cx)
            .expect("the dialog is open")
    });
    again.read_with(cx, |modal, cx| {
        assert_eq!(modal.message.read(cx).text(cx), "Add login");
    });
}

#[gpui::test]
async fn one_failed_push_stops_no_other_and_is_taken_up_again_without_a_second_commit(
    cx: &mut TestAppContext,
) {
    let (fs, modal, cx) = open_modal([MODIFIED, MODIFIED], cx).await;
    fs.with_git_state(&dot_git("api"), false, |state| {
        state.simulated_push_error = Some("the remote hung up".to_string());
    })
    .expect("the fake repository exists");
    modal.update(cx, |modal, _| modal.after = After::Push);
    run(&modal, cx);

    assert!(pushed(&fs, "web") && !pushed(&fs, "api"));
    modal.read_with(cx, |modal, _| {
        assert_eq!(
            modal.rows[0].progress,
            Progress::Failed("the remote hung up".to_string())
        );
        assert!(!modal.all_done());
    });

    fs.with_git_state(&dot_git("api"), false, |state| {
        state.simulated_push_error = None;
    })
    .expect("the fake repository exists");
    // Changed again since: not part of what was meant to be committed.
    fs.set_status_for_repo(&dot_git("api"), &[("main.rs", MODIFIED)]);
    cx.run_until_parked();
    run(&modal, cx);

    assert!(pushed(&fs, "api"));
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 1));
}

fn stop_in(fs: &FakeFs, name: &str, operation: GitOperation) {
    fs.with_git_state(&dot_git(name), true, |state| {
        state.operation = Some(operation)
    })
    .expect("the fake repository exists");
}

#[gpui::test]
async fn a_commit_that_concludes_a_merge_is_asked_about(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, STAGED], cx).await;
    stop_in(&fs, "api", GitOperation::Merge);
    cx.run_until_parked();

    run(&modal, cx);
    let (_, detail) = cx.pending_prompt().expect("the merge is asked about");
    assert!(detail.contains("api (merge)"), "{detail}");
    assert!(!detail.contains("web"), "{detail}");
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (0, 0));
    modal.read_with(cx, |modal, cx| assert!(!modal.can_run(cx)));

    cx.simulate_prompt_answer("Commit");
    cx.run_until_parked();
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 1));
}

#[gpui::test]
async fn a_repository_stopped_part_way_can_be_left_out(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, STAGED], cx).await;
    stop_in(&fs, "api", GitOperation::CherryPick);
    stop_in(&fs, "web", GitOperation::Revert);
    cx.run_until_parked();

    run(&modal, cx);
    let (_, detail) = cx.pending_prompt().expect("both are asked about");
    assert!(
        detail.contains("api (cherry-pick), web (revert)"),
        "{detail}"
    );

    cx.simulate_prompt_answer("Leave Out");
    cx.run_until_parked();
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (0, 0));
    modal.read_with(cx, |modal, cx| {
        assert!(modal.rows.iter().all(|row| !row.chosen));
        assert!(!modal.can_run(cx), "nothing is chosen");
    });
}

#[gpui::test]
async fn calling_off_the_question_commits_nothing(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, STAGED], cx).await;
    stop_in(&fs, "api", GitOperation::Merge);
    cx.run_until_parked();

    run(&modal, cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (0, 0));
    modal.read_with(cx, |modal, cx| {
        assert!(modal.rows.iter().all(|row| row.chosen));
        assert!(modal.can_run(cx));
    });
}

/// A rebase goes on after a commit, and unresolved conflicts keep a repository
/// from being committed at all.
#[gpui::test]
async fn what_a_commit_does_not_conclude_is_not_asked_about(cx: &mut TestAppContext) {
    let conflicted = FileStatus::Unmerged(UnmergedStatus {
        first_head: UnmergedStatusCode::Updated,
        second_head: UnmergedStatusCode::Updated,
    });
    let (fs, modal, cx) = open_modal([STAGED, conflicted], cx).await;
    stop_in(&fs, "api", GitOperation::Rebase);
    stop_in(&fs, "web", GitOperation::Merge);
    cx.run_until_parked();
    modal.update(cx, |modal, _| modal.rows[1].chosen = true);

    run(&modal, cx);

    assert!(!cx.has_pending_prompt());
    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 0));
    modal.read_with(cx, |modal, _| {
        assert!(matches!(&modal.rows[1].progress, Progress::Failed(error)
            if error.contains("files in conflict")));
    });
}

#[gpui::test]
async fn a_merge_that_starts_after_the_question_is_not_concluded(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, STAGED], cx).await;
    stop_in(&fs, "api", GitOperation::Merge);
    cx.run_until_parked();

    run(&modal, cx);
    stop_in(&fs, "web", GitOperation::Merge);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Commit");
    cx.run_until_parked();

    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 0));
    modal.read_with(cx, |modal, _| {
        assert!(matches!(&modal.rows[1].progress, Progress::Failed(error)
            if error.contains("merge")));
    });
}

/// An agent switches a checkout's branch while the question stands: the commit
/// was asked for on the one it was on then.
#[gpui::test]
async fn a_branch_switched_while_the_question_stands_is_left_alone(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, STAGED], cx).await;
    stop_in(&fs, "api", GitOperation::Merge);
    cx.run_until_parked();
    modal.update(cx, |modal, _| modal.after = After::Push);

    run(&modal, cx);
    fs.set_branch_name(&dot_git("web"), Some("main"));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Commit");
    cx.run_until_parked();

    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (1, 0));
    assert!(pushed(&fs, "api"), "the others go on");
    let pushed_to_web = fs
        .with_git_state(&dot_git("web"), false, |state| {
            state.remote_refs.get("origin").map_or(0, |refs| refs.len())
        })
        .expect("the fake repository exists");
    assert_eq!(pushed_to_web, 0);
    modal.read_with(cx, |modal, _| {
        assert!(
            matches!(&modal.rows[1].progress, Progress::Failed(error)
                if error.contains("main") && error.contains("feature")),
            "{:?}",
            modal.rows[1].progress
        );
    });
}

#[gpui::test]
async fn a_merging_checkout_that_left_its_branch_meanwhile_is_left_alone(cx: &mut TestAppContext) {
    let (fs, modal, cx) = open_modal([STAGED, STAGED], cx).await;
    stop_in(&fs, "api", GitOperation::Merge);
    cx.run_until_parked();

    run(&modal, cx);
    fs.set_branch_name(&dot_git("api"), None::<&str>);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Commit");
    cx.run_until_parked();

    assert_eq!((commits(&fs, "api"), commits(&fs, "web")), (0, 1));
    modal.read_with(cx, |modal, _| {
        assert!(
            matches!(&modal.rows[0].progress, Progress::Failed(error)
                if error.contains("feature")),
            "{:?}",
            modal.rows[0].progress
        );
    });
}
