//! Looking at the work in an open folder, and changing it, over a fake disk
//! and a fake GitHub; and over real repositories in temporary folders for what
//! only git itself can say.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use agent_usage::{ReadingPoint, ReadingSeries};
use collections::HashSet;
use fs::{FakeFs, Fs as _, RealFs};
use git::status::{FileStatus, StatusCode, TrackedStatus, UnmergedStatus, UnmergedStatusCode};
use github::{
    FakeGithubBackend, FakeWrite, FileChange, MergeMethod, Mergeable, NewReview,
    PullRequestDetails, PullRequestFile, RepositoryId, ReviewEvent, fake_pull_request,
    fake_pull_request_details,
};
use github_ui::{GithubEnvironment, MemoryKeychain, use_test_environment};
use gpui::{AppContext as _, Entity, TestAppContext};
use project::{
    Project,
    trusted_worktrees::{DbTrustedPaths, PathTrust, TrustedWorktrees},
};
use remote_relay_protocol::{
    ChangesReply, FileState, MAX_CHANGED_PATHS, MAX_SAVED_FILE_BYTES, MergeChoice,
    PullRequestSummary, ReviewVerdict, ShownFile, StagedState, UsageWindow, WorkspaceChange,
    WorkspaceReply, WorkspaceRequest, error_code, workspace_error,
};
use serde_json::json;
use settings::SettingsStore;
use util::path;

use crate::{
    file_browse::{BrowseError, FileBrowser},
    workspace_changes::MAX_LISTED_CHANGES,
    workspace_git::RefusingAskPass,
    workspace_service::{MAX_FILE_DIFF_BYTES, carry_out, look, place_of},
    workspace_usage::accounts,
    workspace_writes::WriteOutcome,
};

struct Fixture {
    files: Entity<FileBrowser>,
    project: Entity<Project>,
    root: String,
}

impl Fixture {
    async fn open(fs: Arc<dyn fs::Fs>, root: &Path, cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
        });
        let files = cx.new(FileBrowser::new);
        let project = Project::test(fs, [root], cx).await;
        cx.run_until_parked();
        let root = project.read_with(cx, |project, cx| {
            let worktree = project.visible_worktrees(cx).next().expect("a folder");
            worktree.read(cx).id().to_proto().to_string()
        });
        Self {
            files,
            project,
            root,
        }
    }

    async fn look(
        &self,
        request: WorkspaceRequest,
        cx: &mut TestAppContext,
    ) -> Result<Vec<WorkspaceReply>, BrowseError> {
        let files = self.files.clone();
        cx.spawn(async move |mut cx| look(&files, request, 0, &mut cx).await)
            .await
    }

    async fn change(&self, change: WorkspaceChange, cx: &mut TestAppContext) -> WriteOutcome {
        let files = self.files.clone();
        let root = self.root.clone();
        let outcome = cx
            .spawn(async move |mut cx| {
                carry_out(&files, &root, change, "Ada's phone", &mut cx).await
            })
            .await;
        cx.run_until_parked();
        outcome
    }

    async fn changes(&self, cx: &mut TestAppContext) -> ChangesReply {
        let request = WorkspaceRequest::Changes {
            root: self.root.clone(),
        };
        match self
            .look(request, cx)
            .await
            .expect("the changes")
            .as_slice()
        {
            [WorkspaceReply::Changes(changes)] => changes.clone(),
            other => panic!("not changes: {other:?}"),
        }
    }

    /// Pushes to where the folder says a push goes.
    async fn push(&self, cx: &mut TestAppContext) -> WriteOutcome {
        let to = self.changes(cx).await.push_to;
        self.change(WorkspaceChange::Push { to }, cx).await
    }

    /// Discards files as they are shown now.
    async fn discard(&self, files: &[&str], cx: &mut TestAppContext) -> WriteOutcome {
        let files = shown(&self.changes(cx).await, files);
        self.change(WorkspaceChange::Discard { files }, cx).await
    }

    /// Commits what is shown as staged now.
    async fn commit(&self, message: &str, cx: &mut TestAppContext) -> WriteOutcome {
        let change = commit(message, &self.changes(cx).await);
        self.change(change, cx).await
    }

    async fn rescan(&self, cx: &mut TestAppContext) {
        let repository = self
            .project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("a repository");
        repository
            .update(cx, |repository, cx| repository.rescan_and_wait(cx))
            .await;
        cx.run_until_parked();
    }

    /// The path, state and staging of each change.
    async fn states(&self, cx: &mut TestAppContext) -> Vec<(String, FileState, StagedState)> {
        self.changes(cx)
            .await
            .files
            .into_iter()
            .map(|file| (file.path, file.state, file.staged))
            .collect()
    }

    /// The text and the version of a file.
    async fn file(
        &self,
        path: &str,
        cx: &mut TestAppContext,
    ) -> Result<(String, String), BrowseError> {
        let request = WorkspaceRequest::File {
            root: self.root.clone(),
            path: path.to_string(),
        };
        let replies = self.look(request, cx).await?;
        let (text, end) = joined(replies);
        match end {
            WorkspaceReply::File { version, .. } => Ok((text, version)),
            other => panic!("not a file: {other:?}"),
        }
    }

    async fn save(
        &self,
        path: &str,
        version: &str,
        text: &str,
        cx: &mut TestAppContext,
    ) -> WriteOutcome {
        let change = WorkspaceChange::SaveFile {
            path: path.to_string(),
            version: version.to_string(),
            text: text.to_string(),
        };
        self.change(change, cx).await
    }
}

/// The text of the parts, which must be numbered without a gap, and the reply
/// that ended them.
fn joined(mut replies: Vec<WorkspaceReply>) -> (String, WorkspaceReply) {
    let end = replies.pop().expect("an end");
    let mut text = String::new();
    for (expected, reply) in replies.iter().enumerate() {
        let WorkspaceReply::Part { index, text: part } = reply else {
            panic!("not a part: {reply:?}");
        };
        assert_eq!(*index as usize, expected);
        text.push_str(part);
    }
    let count = match &end {
        WorkspaceReply::File { parts, .. }
        | WorkspaceReply::ChangeDiff { parts, .. }
        | WorkspaceReply::PullRequestDiff { parts, .. } => *parts,
        other => panic!("{other:?} ends no parts"),
    };
    assert_eq!(count as usize, replies.len());
    (text, end)
}

/// `files` as `changes` lists them.
fn shown(changes: &ChangesReply, files: &[&str]) -> Vec<ShownFile> {
    files
        .iter()
        .map(|path| {
            let version = changes
                .files
                .iter()
                .find(|file| file.path == *path)
                .map(|file| file.version.clone())
                .unwrap_or_default();
            ShownFile {
                path: path.to_string(),
                version,
            }
        })
        .collect()
}

fn commit(message: &str, changes: &ChangesReply) -> WorkspaceChange {
    WorkspaceChange::Commit {
        message: message.to_string(),
        staged_version: changes.staged_version.clone(),
    }
}

fn paths(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

fn code<T: std::fmt::Debug>(result: Result<T, BrowseError>) -> &'static str {
    result.expect_err("it is refused").code
}

/// `/work` is a repository whose last commit has `kept.txt`, `edited.txt`,
/// `gone.txt` and `.env`; on disk the second is edited, the third is deleted,
/// the fourth is edited too, and `new.txt` is new.
pub(crate) async fn fake_disk(cx: &mut TestAppContext) -> Arc<FakeFs> {
    fake_disk_at(Path::new(path!("/work")), cx).await
}

async fn fake_disk_at(work: &Path, cx: &mut TestAppContext) -> Arc<FakeFs> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        work,
        json!({
            ".git": {},
            "kept.txt": "kept\n",
            "edited.txt": "after\n",
            "new.txt": "new\n",
            ".env": "SECRET=2\n",
        }),
    )
    .await;
    let committed = [
        ("kept.txt", "kept\n".to_string()),
        ("edited.txt", "before\n".to_string()),
        ("gone.txt", "gone\n".to_string()),
        (".env", "SECRET=1\n".to_string()),
    ];
    fs.set_head_and_index_for_repo(&work.join(".git"), &committed);
    fs
}

/// [`fake_disk`], opened.
async fn fake_repository(cx: &mut TestAppContext) -> (Arc<FakeFs>, Fixture) {
    let fs = fake_disk(cx).await;
    let fixture = Fixture::open(fs.clone(), Path::new(path!("/work")), cx).await;
    (fs, fixture)
}

#[gpui::test]
async fn the_changes_are_listed_with_their_state_and_without_private_files(
    cx: &mut TestAppContext,
) {
    let (_fs, fixture) = fake_repository(cx).await;
    let changes = fixture.changes(cx).await;
    assert!(changes.can_change, "nothing here is restricted");
    assert!(!changes.truncated);
    assert_eq!(
        fixture.states(cx).await,
        [
            (
                "edited.txt".to_string(),
                FileState::Modified,
                StagedState::None
            ),
            (
                "gone.txt".to_string(),
                FileState::Deleted,
                StagedState::None
            ),
            (
                "new.txt".to_string(),
                FileState::Untracked,
                StagedState::None
            ),
        ],
        "`.env` is private, so it is not told of"
    );
}

#[gpui::test]
async fn files_are_staged_and_unstaged_one_by_one(cx: &mut TestAppContext) {
    let (_fs, fixture) = fake_repository(cx).await;
    let staged = |states: Vec<(String, FileState, StagedState)>| -> Vec<String> {
        states
            .into_iter()
            .filter(|(_, _, staged)| *staged == StagedState::All)
            .map(|(path, _, _)| path)
            .collect()
    };
    let both = paths(&["edited.txt", "new.txt"]);
    fixture
        .change(WorkspaceChange::Stage { paths: both }, cx)
        .await
        .expect("stages");
    assert_eq!(staged(fixture.states(cx).await), ["edited.txt", "new.txt"]);
    fixture
        .change(
            WorkspaceChange::Unstage {
                paths: paths(&["new.txt"]),
            },
            cx,
        )
        .await
        .expect("unstages");
    assert_eq!(staged(fixture.states(cx).await), ["edited.txt"]);
}

#[gpui::test]
async fn a_path_that_is_not_a_change_shown_here_is_refused_and_so_is_the_rest(
    cx: &mut TestAppContext,
) {
    let (_fs, fixture) = fake_repository(cx).await;
    let before = fixture.states(cx).await;
    for (path, expected) in [
        ("../outside.txt", error_code::NOT_FOUND),
        ("/etc/passwd", error_code::NOT_FOUND),
        ("", error_code::NOT_FOUND),
        (".env", error_code::NOT_FOUND),
        ("kept.txt", workspace_error::CHANGED),
    ] {
        for change in [
            WorkspaceChange::Stage {
                paths: paths(&["edited.txt", path]),
            },
            WorkspaceChange::Discard {
                files: shown(&fixture.changes(cx).await, &["edited.txt", path]),
            },
        ] {
            assert_eq!(code(fixture.change(change, cx).await), expected, "{path:?}");
        }
        let diff = WorkspaceRequest::ChangeDiff {
            root: fixture.root.clone(),
            path: path.to_string(),
        };
        assert_eq!(code(fixture.look(diff, cx).await), expected, "{path:?}");
    }
    for count in [0, MAX_CHANGED_PATHS + 1] {
        let change = WorkspaceChange::Stage {
            paths: vec!["edited.txt".to_string(); count],
        };
        assert_eq!(
            code(fixture.change(change, cx).await),
            error_code::MALFORMED
        );
    }
    assert_eq!(fixture.states(cx).await, before, "nothing was touched");
}

/// Over a fake disk, whose trash is not the one of whoever runs the tests. What
/// is staged is read by git itself, so the folder is a real repository too.
#[gpui::test]
async fn discarding_restores_what_was_committed_and_trashes_what_was_not(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let fs = fake_disk_at(&work, cx).await;
    let fixture = Fixture::open(fs.clone(), &work, cx).await;
    let every = ["edited.txt", "gone.txt", "new.txt"];
    let paths = paths(&every);
    fixture
        .change(WorkspaceChange::Stage { paths }, cx)
        .await
        .expect("stages");
    fixture.discard(&every, cx).await.expect("discards");
    assert_eq!(fixture.states(cx).await, []);
    let load = |name: &str| {
        let path = work.join(name);
        let fs = fs.clone();
        async move { fs.load(&path).await.ok() }
    };
    assert_eq!(load("edited.txt").await.as_deref(), Some("before\n"));
    assert_eq!(load("gone.txt").await.as_deref(), Some("gone\n"));
    assert_eq!(load("new.txt").await, None);
    assert_eq!(
        load(".env").await.as_deref(),
        Some("SECRET=2\n"),
        "what the device is not told of is left alone"
    );
}

#[gpui::test]
async fn nothing_is_discarded_that_the_device_did_not_see(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let name = "nested/file.txt";
    let path = work.join(name);
    std::fs::write(&path, "seen\n").expect("written");
    let fixture = open_real(&work, cx).await;
    let discard = |changes: &ChangesReply| WorkspaceChange::Discard {
        files: shown(changes, &[name]),
    };

    // An agent goes on writing while the person looks.
    let changes = fixture.changes(cx).await;
    std::fs::write(&path, "seen, and more\n").expect("written");
    assert_eq!(
        code(fixture.change(discard(&changes), cx).await),
        workspace_error::CHANGED
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("reads"),
        "seen, and more\n"
    );

    // The same on disk, and staged since.
    fixture.rescan(cx).await;
    let changes = fixture.changes(cx).await;
    git(&work, &["add", "."]);
    assert_eq!(
        code(fixture.change(discard(&changes), cx).await),
        workspace_error::CHANGED
    );
    fixture.rescan(cx).await;

    let buffer = fixture
        .project
        .update(cx, |project, cx| project.open_local_buffer(&path, cx))
        .await
        .expect("opens");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    let refused = fixture
        .discard(&[name], cx)
        .await
        .expect_err("it is not saved");
    assert_eq!(refused.code, workspace_error::CHANGED);
    assert!(refused.message.contains("unsaved"), "{refused:?}");
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "typed seen, and more\n");
    });
    buffer
        .update(cx, |buffer, cx| buffer.reload(cx))
        .await
        .expect("reloads");

    fixture.discard(&[name], cx).await.expect("discards");
    assert_eq!(std::fs::read_to_string(&path).expect("reads"), "before\n");
    assert_eq!(fixture.states(cx).await, []);
}

/// Staging and unstaging save what is open and unsaved first, which would put
/// on disk, and in the index, what the device was never shown.
#[gpui::test]
async fn nothing_with_unsaved_edits_is_staged_or_unstaged(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let buffer = fixture
        .project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/work/edited.txt"), cx)
        })
        .await
        .expect("opens");
    let both = paths(&["new.txt", "edited.txt"]);
    let alone = paths(&["edited.txt"]);
    let other = paths(&["new.txt"]);

    for is_staging in [true, false] {
        let change = |paths: &[String]| {
            let paths = paths.to_vec();
            if is_staging {
                WorkspaceChange::Stage { paths }
            } else {
                WorkspaceChange::Unstage { paths }
            }
        };
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
        let before = fixture.states(cx).await;
        for files in [&both, &alone] {
            let refused = fixture
                .change(change(files), cx)
                .await
                .expect_err("it is not saved");
            assert_eq!(refused.code, workspace_error::CHANGED);
            assert!(refused.message.contains("unsaved"), "{refused:?}");
        }
        assert_eq!(fixture.states(cx).await, before, "none of them");
        assert_eq!(
            fs.load(path!("/work/edited.txt").as_ref())
                .await
                .expect("reads"),
            "after\n"
        );
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.text(), "typed after\n");
            assert!(buffer.is_dirty());
        });

        fixture
            .change(change(&other), cx)
            .await
            .expect("one that is not named holds nothing up");
        buffer
            .update(cx, |buffer, cx| buffer.reload(cx))
            .await
            .expect("reloads");
        fixture
            .change(change(&alone), cx)
            .await
            .expect("a file that is open and saved is taken");
        let expected = if is_staging {
            StagedState::All
        } else {
            StagedState::None
        };
        let states = fixture.states(cx).await;
        for name in ["edited.txt", "new.txt"] {
            assert!(
                states
                    .iter()
                    .any(|(path, _, staged)| path == name && *staged == expected),
                "{name}: {states:?}"
            );
        }
    }
}

/// Another git job of the repository runs first, for as long as it likes.
#[gpui::test]
async fn a_discard_looks_at_the_files_when_its_turn_comes(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let name = "nested/file.txt";
    let path = work.join(name);
    for is_stopped in [false, true] {
        std::fs::write(&path, "seen\n").expect("written");
        let fixture = open_real(&work, cx).await;
        let changes = fixture.changes(cx).await;
        let discard = WorkspaceChange::Discard {
            files: shown(&changes, &[name]),
        };
        let repository = fixture
            .project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("a repository");
        let (finish, finished) = futures::channel::oneshot::channel::<()>();
        let before = repository.update(cx, |repository, _| {
            repository.send_job(None, move |_, _| async move { finished.await.is_ok() })
        });
        let discarding = cx.spawn({
            let files = fixture.files.clone();
            let root = fixture.root.clone();
            async move |mut cx| carry_out(&files, &root, discard, "Ada's phone", &mut cx).await
        });
        // Long enough to have been checked and queued.
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let left = if is_stopped {
            drop(discarding);
            finish.send(()).expect("it waits");
            "seen\n"
        } else {
            std::fs::write(&path, "seen, and more\n").expect("written");
            finish.send(()).expect("it waits");
            assert_eq!(code(discarding.await), workspace_error::CHANGED);
            "seen, and more\n"
        };
        assert!(before.await.expect("it ran"));
        fixture.rescan(cx).await;
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), left);
    }
}

#[gpui::test]
async fn a_commit_takes_what_is_staged_and_nothing_else(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    std::fs::write(work.join("other.txt"), "other\n").expect("written");
    let fixture = open_real(&work, cx).await;
    assert_eq!(
        code(fixture.commit("Fix", cx).await),
        workspace_error::REFUSED,
        "nothing is staged"
    );
    let paths = paths(&["nested/file.txt"]);
    fixture
        .change(WorkspaceChange::Stage { paths }, cx)
        .await
        .expect("stages");
    assert_eq!(
        code(fixture.commit("  \n", cx).await),
        error_code::MALFORMED
    );
    fixture
        .commit("Fix it\n\n-- no option", cx)
        .await
        .expect("commits");
    assert_eq!(
        git(&work, &["log", "-1", "--format=%B"]),
        "Fix it\n\n-- no option"
    );
    assert_eq!(
        git(&work, &["show", "--format=", "--name-only"]),
        "nested/file.txt"
    );
    let left: Vec<String> = fixture
        .states(cx)
        .await
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    assert_eq!(left, ["other.txt"]);
}

#[gpui::test]
async fn nothing_is_committed_that_the_device_did_not_see(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let path = work.join("nested/file.txt");
    std::fs::write(&path, "seen\n").expect("written");
    git(&work, &["add", "."]);
    let fixture = open_real(&work, cx).await;
    let before = head(&work, "HEAD");

    let changes = fixture.changes(cx).await;
    std::fs::write(&path, "seen, and more\n").expect("written");
    git(&work, &["add", "."]);
    assert_eq!(
        code(fixture.change(commit("Fix", &changes), cx).await),
        workspace_error::CHANGED
    );

    let changes = fixture.changes(cx).await;
    git(&work, &["checkout", "--quiet", "-b", "another"]);
    assert_eq!(
        code(fixture.change(commit("Fix", &changes), cx).await),
        workspace_error::CHANGED,
        "it was to go on another branch"
    );
    assert_eq!(head(&work, "HEAD"), before);

    fixture.commit("Fix", cx).await.expect("commits");
    assert_eq!(head(&work, "HEAD~1"), before);
}

/// Opens the folder `nested` of a repository with a change staged in it and,
/// by `stage_hidden`, one that a device there is not shown. A commit is refused
/// until `hidden` is unstaged again.
async fn a_commit_waits_for(
    hidden: &str,
    stage_hidden: impl FnOnce(&Path),
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["add", "."]);
    stage_hidden(&work);
    let fixture = open_real(&work.join("nested"), cx).await;
    let before = head(&work, "HEAD");
    let index = git(&work, &["ls-files", "--stage"]);

    let refused = fixture
        .commit("Fix", cx)
        .await
        .expect_err("it was not shown");
    assert_eq!(refused.code, workspace_error::REFUSED);
    assert!(refused.message.contains("not shown"), "{refused:?}");
    assert_eq!(head(&work, "HEAD"), before);
    assert_eq!(git(&work, &["ls-files", "--stage"]), index);

    git(&work, &["reset", "--quiet", "--", hidden]);
    fixture.rescan(cx).await;
    fixture.commit("Fix", cx).await.expect("commits");
    assert_eq!(head(&work, "HEAD~1"), before);
    assert_eq!(
        git(&work, &["show", "--format=", "--name-only"]),
        "nested/file.txt"
    );
}

#[gpui::test]
async fn nothing_is_committed_while_a_file_outside_the_folder_is_staged(cx: &mut TestAppContext) {
    a_commit_waits_for(
        "other.txt",
        |work| {
            std::fs::write(work.join("other.txt"), "other\n").expect("written");
            git(work, &["add", "other.txt"]);
        },
        cx,
    )
    .await;
}

#[gpui::test]
async fn nothing_is_committed_while_a_private_file_is_staged(cx: &mut TestAppContext) {
    a_commit_waits_for(
        "nested/.env",
        |work| {
            std::fs::write(work.join("nested/.env"), "SECRET=1\n").expect("written");
            git(work, &["add", "--force", "nested/.env"]);
        },
        cx,
    )
    .await;
}

/// A repository may tell `git diff` to say nothing of its submodules, which a
/// commit takes all the same.
#[gpui::test]
async fn nothing_is_committed_while_a_submodule_git_is_told_to_overlook_is_staged(
    cx: &mut TestAppContext,
) {
    a_commit_waits_for(
        "vendor",
        |work| {
            let entry = format!("160000,{},vendor", head(work, "HEAD"));
            git(work, &["update-index", "--add", "--cacheinfo", &entry]);
            git(work, &["config", "diff.ignoreSubmodules", "all"]);
        },
        cx,
    )
    .await;
}

/// Here the folder has not heard yet of a file git has staged: what is listed
/// comes from a fake disk, and what is staged from git itself.
#[gpui::test]
async fn nothing_is_committed_that_was_staged_before_the_listing_knew_of_it(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let fs = fake_disk_at(&work, cx).await;
    let fixture = Fixture::open(fs.clone(), &work, cx).await;
    let stage = WorkspaceChange::Stage {
        paths: paths(&["new.txt"]),
    };
    fixture.change(stage, cx).await.expect("stages");
    for name in ["new.txt", "late.txt"] {
        std::fs::write(work.join(name), "new\n").expect("written");
        git(&work, &["add", name]);
    }
    let before = head(&work, "HEAD");

    let changes = fixture.changes(cx).await;
    let refused = fixture
        .change(commit("Fix", &changes), cx)
        .await
        .expect_err("it was not shown");
    assert_eq!(refused.code, workspace_error::REFUSED);
    assert!(refused.message.contains("not shown"), "{refused:?}");

    fs.insert_file(work.join("late.txt"), b"new\n".to_vec())
        .await;
    fixture.rescan(cx).await;
    assert_eq!(
        code(fixture.change(commit("Fix", &changes), cx).await),
        workspace_error::CHANGED,
        "that listing did not have it"
    );
    assert_eq!(head(&work, "HEAD"), before);
    fixture.commit("Fix", cx).await.expect("commits");
    assert_eq!(
        git(&work, &["show", "--format=", "--name-only"]),
        "late.txt\nnew.txt"
    );
}

#[gpui::test]
async fn nothing_is_committed_that_was_cut_from_a_long_listing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let fs = fake_disk_at(&work, cx).await;
    let many: serde_json::Map<String, serde_json::Value> = (0..MAX_LISTED_CHANGES)
        .map(|index| (format!("a{index:04}.txt"), json!("new\n")))
        .collect();
    fs.insert_tree(&work, many.into()).await;
    let fixture = Fixture::open(fs, &work, cx).await;
    let stage = WorkspaceChange::Stage {
        paths: paths(&["new.txt"]),
    };
    fixture.change(stage, cx).await.expect("stages");
    std::fs::write(work.join("new.txt"), "new\n").expect("written");
    git(&work, &["add", "new.txt"]);
    let before = head(&work, "HEAD");

    let changes = fixture.changes(cx).await;
    assert!(changes.truncated);
    assert_eq!(changes.staged_elsewhere, 1);
    let refused = fixture
        .change(commit("Fix", &changes), cx)
        .await
        .expect_err("it was not shown");
    assert_eq!(refused.code, workspace_error::REFUSED);
    assert!(refused.message.contains("not shown"), "{refused:?}");
    assert_eq!(head(&work, "HEAD"), before);
}

/// Has `script` run before every commit in `work`.
fn pre_commit_hook(work: &Path, script: &str) {
    let hook = work.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(work.join(".git/hooks")).expect("a folder");
    std::fs::write(&hook, format!("#!/bin/sh\n{script}\n")).expect("written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("changes");
    }
}

#[gpui::test]
async fn what_a_hook_says_of_a_commit_is_passed_on(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["add", "."]);
    pre_commit_hook(&work, "echo 'the linter said no'\nexit 1");
    let fixture = open_real(&work, cx).await;
    let before = head(&work, "HEAD");
    let error = fixture
        .commit("Fix", cx)
        .await
        .expect_err("the hook refuses");
    assert_eq!(error.code, workspace_error::REFUSED);
    assert!(error.message.contains("the linter said no"), "{error:?}");
    assert_eq!(head(&work, "HEAD"), before);
}

/// A hook runs for as long as it likes, and may stage what it likes.
#[gpui::test]
async fn nothing_is_committed_once_a_hook_stages_what_the_device_may_not_see(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["add", "."]);
    std::fs::write(work.join("other.txt"), "other\n").expect("written");
    pre_commit_hook(&work, "git add other.txt");
    let fixture = open_real(&work.join("nested"), cx).await;
    let before = head(&work, "HEAD");
    let refused = fixture
        .commit("Fix", cx)
        .await
        .expect_err("it was not shown");
    assert_eq!(refused.code, workspace_error::REFUSED);
    assert!(refused.message.contains("not shown"), "{refused:?}");
    assert_eq!(head(&work, "HEAD"), before);

    // What it stages of the folder itself is committed, as ever.
    git(&work, &["reset", "--quiet", "--", "other.txt"]);
    pre_commit_hook(
        &work,
        "echo made > nested/made.txt\ngit add nested/made.txt",
    );
    fixture.rescan(cx).await;
    fixture.commit("Fix", cx).await.expect("commits");
    assert_eq!(
        git(&work, &["show", "--format=", "--name-only"]),
        "nested/file.txt\nnested/made.txt"
    );
}

/// Waits in real time, for what other processes do.
#[cfg(unix)]
#[allow(clippy::disallowed_methods)]
async fn eventually<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1000 {
        if let Some(found) = look() {
            return found;
        }
        smol::Timer::after(std::time::Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

#[cfg(unix)]
#[gpui::test]
async fn a_hook_that_never_ends_is_ended_and_holds_up_nothing_after_it(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["add", "."]);
    let marker = work.join(".git/waiting");
    // What it waits for is started by it, as a test runner would be.
    pre_commit_hook(
        &work,
        "sleep 600 &\necho $! > .git/waiting.new\nmv .git/waiting.new .git/waiting\nwait",
    );
    let fixture = open_real(&work, cx).await;
    let before = head(&work, "HEAD");
    let change = commit("Fix", &fixture.changes(cx).await);
    let (files, root) = (fixture.files.clone(), fixture.root.clone());
    let committing = cx
        .spawn(async move |mut cx| carry_out(&files, &root, change, "Ada's phone", &mut cx).await);
    let waiting: libc::pid_t = eventually("the hook runs", || {
        std::fs::read_to_string(&marker).ok()?.trim().parse().ok()
    })
    .await;
    // SAFETY: signal 0 only asks whether the process is there.
    let is_there = move || unsafe { libc::kill(waiting, 0) } == 0;
    assert!(is_there());

    drop(committing);
    eventually("what the hook started is gone", || {
        (!is_there()).then_some(())
    })
    .await;
    assert_eq!(head(&work, "HEAD"), before);

    pre_commit_hook(&work, "exit 0");
    fixture.commit("Fix", cx).await.expect("commits");
    assert_eq!(head(&work, "HEAD~1"), before);
}

#[gpui::test]
async fn nothing_is_committed_while_there_are_conflicts(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let both = UnmergedStatus {
        first_head: UnmergedStatusCode::Updated,
        second_head: UnmergedStatusCode::Updated,
    };
    fs.set_status_for_repo(
        path!("/work/.git").as_ref(),
        &[
            ("edited.txt", FileStatus::Unmerged(both)),
            (
                "kept.txt",
                FileStatus::Tracked(TrackedStatus {
                    index_status: StatusCode::Modified,
                    worktree_status: StatusCode::Unmodified,
                }),
            ),
        ],
    );
    cx.run_until_parked();
    let states = fixture.states(cx).await;
    assert!(
        states
            .iter()
            .any(|(path, state, _)| path == "edited.txt" && *state == FileState::Conflict),
        "{states:?}"
    );
    assert_eq!(
        code(fixture.commit("Merge", cx).await),
        workspace_error::REFUSED
    );
}

#[gpui::test]
async fn what_git_asks_for_is_refused_and_told_to_be_done_on_the_computer(cx: &mut TestAppContext) {
    let (askpass, mut delegate) = RefusingAskPass::new(&mut cx.to_async());
    let error = || anyhow::anyhow!("git failed");
    assert_eq!(askpass.explain(error()).code, workspace_error::REFUSED);
    let answer = delegate.ask_password("Enter passphrase for key:".into());
    cx.run_until_parked();
    assert!(answer.await.is_none(), "nobody is asked");
    let explained = askpass.explain(error());
    assert_eq!(explained.code, workspace_error::NEEDS_COMPUTER);
    assert!(!explained.message.contains("Enter passphrase"));
}

/// Everything a device may ask to be changed, each of which would work in
/// [`fake_repository`] with a pull request on its branch.
fn every_change(version: &str) -> Vec<WorkspaceChange> {
    vec![
        WorkspaceChange::Stage {
            paths: paths(&["edited.txt"]),
        },
        WorkspaceChange::Unstage {
            paths: paths(&["edited.txt"]),
        },
        WorkspaceChange::Discard {
            files: vec![ShownFile {
                path: "new.txt".into(),
                version: version.to_string(),
            }],
        },
        WorkspaceChange::Commit {
            message: "Fix".into(),
            staged_version: version.to_string(),
        },
        WorkspaceChange::Push {
            to: Some("origin/main".into()),
        },
        WorkspaceChange::SaveFile {
            path: "kept.txt".into(),
            version: version.to_string(),
            text: "changed\n".into(),
        },
        WorkspaceChange::Comment {
            number: 7,
            body: "Nice".into(),
        },
        WorkspaceChange::Review {
            number: 7,
            head: HEAD.into(),
            verdict: ReviewVerdict::Approve,
            body: String::new(),
        },
        WorkspaceChange::Merge {
            number: 7,
            head: HEAD.into(),
            method: MergeChoice::Squash,
        },
    ]
}

#[gpui::test]
async fn a_folder_that_may_only_be_looked_at_is_shown_and_never_changed(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let backend = on_github(&fs, cx);
    // Tracked from now on, so the open folder has been judged by nobody.
    cx.update(|cx| project::trusted_worktrees::init(DbTrustedPaths::default(), cx));

    let changes = fixture.changes(cx).await;
    assert!(!changes.can_change);
    assert_eq!(changes.files.len(), 3, "it is still shown");
    let (text, version) = fixture.file("kept.txt", cx).await.expect("it is read");
    assert_eq!(text, "kept\n");
    let (pull_request, can_change) = pull_request(&fixture, cx).await.expect("it is read");
    assert_eq!(pull_request.expect("it has one").number, 7);
    assert!(!can_change);

    let before = fs.files();
    for change in every_change(&version) {
        assert_eq!(
            code(fixture.change(change.clone(), cx).await),
            workspace_error::RESTRICTED,
            "{change:?}"
        );
    }
    assert_eq!(fixture.changes(cx).await, changes);
    assert_eq!(fs.files(), before);
    assert_eq!(
        fs.load(path!("/work/kept.txt").as_ref()).await.ok(),
        Some("kept\n".to_string())
    );
    assert_eq!(backend.writes(), []);

    fixture.project.update(cx, |project, cx| {
        let store = project.worktree_store();
        let worktree = project.visible_worktrees(cx).next().expect("a folder");
        let id = worktree.read(cx).id();
        TrustedWorktrees::try_get_global(cx)
            .expect("trust is tracked")
            .update(cx, |trust, cx| {
                trust.trust(&store, HashSet::from_iter([PathTrust::Worktree(id)]), cx)
            });
    });
    assert!(fixture.changes(cx).await.can_change);
    fixture
        .change(
            WorkspaceChange::Stage {
                paths: paths(&["edited.txt"]),
            },
            cx,
        )
        .await
        .expect("a trusted folder is changed");
}

#[gpui::test]
async fn a_folder_that_is_not_open_is_not_found(cx: &mut TestAppContext) {
    let (_fs, mut fixture) = fake_repository(cx).await;
    for root in ["999", "", "../work", &"9".repeat(500)] {
        fixture.root = root.to_string();
        let looked = fixture
            .look(WorkspaceRequest::Changes { root: root.into() }, cx)
            .await;
        assert_eq!(code(looked), error_code::NOT_FOUND, "{root:?}");
        for change in every_change("v") {
            assert_eq!(
                code(fixture.change(change, cx).await),
                error_code::NOT_FOUND,
                "{root:?}"
            );
        }
    }
}

#[gpui::test]
async fn only_what_is_open_has_a_place_of_its_own(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    let files = cx.new(FileBrowser::new);
    let fs = fake_disk(cx).await;
    fs.insert_tree(path!("/plain"), json!({ "note.txt": "note\n" }))
        .await;
    fs.insert_tree(path!("/loose"), json!({ "note.txt": "note\n" }))
        .await;
    let open = [path!("/work"), path!("/plain"), path!("/loose/note.txt")].map(Path::new);
    let project = Project::test(fs, open, cx).await;
    cx.run_until_parked();
    // They are listed in the order they were loaded, which is not the one given.
    let [repository, plain, loose] = open.map(|path| {
        project.read_with(cx, |project, cx| {
            let worktree = project
                .visible_worktrees(cx)
                .find(|worktree| worktree.read(cx).abs_path().as_ref() == path)
                .expect("it is open");
            worktree.read(cx).id().to_proto().to_string()
        })
    });
    let place = |root: &str| cx.update(|cx| place_of(&files, root, cx));

    let directory = place(&repository).expect("it is open");
    assert_eq!(Path::new(&directory), Path::new(path!("/work")));
    for root in [&plain, &loose] {
        assert_eq!(place(root).expect("it is open"), *root);
    }
    for root in ["999".to_string(), format!("{repository:0>65}")] {
        assert_eq!(code(place(&root)), error_code::NOT_FOUND, "{root}");
    }
}

#[gpui::test]
async fn a_file_is_saved_and_can_be_saved_again_by_the_version_given_back(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let (text, first) = fixture.file("kept.txt", cx).await.expect("reads");
    assert_eq!(text, "kept\n");
    let second = fixture
        .save("kept.txt", &first, "kept, and more\n", cx)
        .await
        .expect("saves")
        .expect("a version");
    assert_ne!(second, first);
    assert_eq!(
        fixture.file("kept.txt", cx).await.expect("reads"),
        ("kept, and more\n".to_string(), second.clone())
    );
    assert_eq!(
        code(fixture.save("kept.txt", &first, "old\n", cx).await),
        workspace_error::CHANGED,
        "the version from before the save is not good any more"
    );
    fixture
        .save("kept.txt", &second, "third\n", cx)
        .await
        .expect("saves again");
    assert_eq!(
        fs.load(path!("/work/kept.txt").as_ref())
            .await
            .expect("reads"),
        "third\n"
    );
}

#[gpui::test]
async fn a_file_changed_on_the_computer_meanwhile_is_not_saved_over(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let (_, version) = fixture.file("kept.txt", cx).await.expect("reads");
    fs.insert_file(path!("/work/kept.txt"), b"an agent was here\n".to_vec())
        .await;
    cx.run_until_parked();
    assert_eq!(
        code(fixture.save("kept.txt", &version, "mine\n", cx).await),
        workspace_error::CHANGED
    );
    assert_eq!(
        fs.load(path!("/work/kept.txt").as_ref())
            .await
            .expect("reads"),
        "an agent was here\n"
    );
}

#[gpui::test]
async fn what_somebody_is_typing_on_the_computer_is_not_saved_over(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let (_, version) = fixture.file("kept.txt", cx).await.expect("reads");
    let buffer = fixture
        .project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/work/kept.txt"), cx)
        })
        .await
        .expect("opens");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typing ")], None, cx));
    assert_eq!(
        code(fixture.save("kept.txt", &version, "mine\n", cx).await),
        workspace_error::CHANGED
    );
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "typing kept\n");
        assert!(buffer.is_dirty());
    });
    assert_eq!(
        fs.load(path!("/work/kept.txt").as_ref())
            .await
            .expect("reads"),
        "kept\n"
    );
}

#[gpui::test]
async fn a_save_shows_in_an_open_editor_and_is_undone_by_itself(cx: &mut TestAppContext) {
    let (_fs, fixture) = fake_repository(cx).await;
    let buffer = fixture
        .project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/work/kept.txt"), cx)
        })
        .await
        .expect("opens");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    fixture
        .project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .expect("saves");
    cx.run_until_parked();
    let (_, version) = fixture.file("kept.txt", cx).await.expect("reads");
    fixture
        .save("kept.txt", &version, "typed kept\nby phone\n", cx)
        .await
        .expect("saves");
    buffer.update(cx, |buffer, cx| {
        assert_eq!(buffer.text(), "typed kept\nby phone\n");
        assert!(!buffer.is_dirty());
        buffer.undo(cx);
        assert_eq!(buffer.text(), "typed kept\n", "only the phone's edit");
    });
}

#[gpui::test]
async fn line_endings_and_the_byte_order_mark_are_kept(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let content = "\u{feff}one\r\ntwo\r\n";
    fs.insert_file(path!("/work/windows.txt"), content.as_bytes().to_vec())
        .await;
    cx.run_until_parked();
    let (text, version) = fixture.file("windows.txt", cx).await.expect("reads");
    assert_eq!(text, "one\r\ntwo\r\n", "the mark is not something to edit");
    // A phone's text field gives plain line feeds back.
    fixture
        .save("windows.txt", &version, "one\nTWO\n", cx)
        .await
        .expect("saves");
    assert_eq!(
        fs.load_bytes(path!("/work/windows.txt").as_ref())
            .await
            .expect("reads"),
        "\u{feff}one\r\nTWO\r\n".as_bytes()
    );
}

#[gpui::test]
async fn only_text_of_a_bounded_size_inside_the_folder_is_saved(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    fs.insert_tree(path!("/outside"), json!({ "secret.txt": "secret\n" }))
        .await;
    fs.create_symlink(
        path!("/work/link.txt").as_ref(),
        PathBuf::from(path!("/outside/secret.txt")),
    )
    .await
    .expect("a link");
    fs.insert_file(path!("/work/picture.bin"), vec![0, 1, 2])
        .await;
    cx.run_until_parked();
    for (path, expected) in [
        ("link.txt", error_code::NOT_FOUND),
        ("../outside/secret.txt", error_code::NOT_FOUND),
        ("/outside/secret.txt", error_code::NOT_FOUND),
        (".env", error_code::NOT_FOUND),
        ("not-there.txt", error_code::NOT_FOUND),
        ("picture.bin", error_code::BINARY),
    ] {
        assert_eq!(
            code(fixture.save(path, "v", "mine\n", cx).await),
            expected,
            "{path}"
        );
        assert_eq!(code(fixture.file(path, cx).await), expected, "{path}");
    }
    assert_eq!(
        fs.load(path!("/outside/secret.txt").as_ref())
            .await
            .expect("reads"),
        "secret\n"
    );

    let (_, version) = fixture.file("kept.txt", cx).await.expect("reads");
    let longest = "x".repeat(MAX_SAVED_FILE_BYTES);
    assert_eq!(
        code(
            fixture
                .save("kept.txt", &version, &format!("{longest}x"), cx)
                .await
        ),
        error_code::TOO_LARGE
    );
    assert_eq!(
        code(fixture.save("kept.txt", &version, "a\0b", cx).await),
        error_code::BINARY
    );
    fixture
        .save("kept.txt", &version, &longest, cx)
        .await
        .expect("the longest is saved");
}

// ---- pull requests ----

pub(crate) const HEAD: &str = "1111111111111111111111111111111111111111";

fn repository(owner: &str) -> RepositoryId {
    RepositoryId::new(owner, "zode").expect("a repository")
}

/// Pull request #7 from `fix` into `main` of `zode-kit/zode`, ready to be
/// merged.
fn details() -> PullRequestDetails {
    let mut pull_request = fake_pull_request(7, "Fix the thing");
    pull_request.head_ref_name = "fix".into();
    pull_request.head_ref_oid = HEAD.into();
    let mut details = fake_pull_request_details(pull_request);
    details.body = "What and why".into();
    details
}

/// Points the fake repository at GitHub, and signs the computer in to a fake
/// one that has [`details`].
pub(crate) fn on_github(fs: &Arc<FakeFs>, cx: &mut TestAppContext) -> Arc<FakeGithubBackend> {
    let backend = FakeGithubBackend::new()
        .with_pull_request_details(&repository("zode-kit"), details())
        .with_pull_request_file(
            &repository("zode-kit"),
            7,
            PullRequestFile {
                path: "src/a.rs".into(),
                previous_path: None,
                change: FileChange::Modified,
                changes: 2,
                patch: Some("@@ -1 +1 @@\n-before\n+after".into()),
            },
        )
        .with_pull_request_file(
            &repository("zode-kit"),
            7,
            PullRequestFile {
                path: "logo.png".into(),
                previous_path: None,
                change: FileChange::Added,
                changes: 0,
                patch: None,
            },
        );
    on_github_with(fs, backend, cx)
}

fn on_github_with(
    fs: &Arc<FakeFs>,
    backend: FakeGithubBackend,
    cx: &mut TestAppContext,
) -> Arc<FakeGithubBackend> {
    let backend = Arc::new(backend);
    let git = Path::new(path!("/work/.git"));
    fs.set_branch_name(git, Some("fix"));
    fs.set_remote_for_repo(git, "origin", "https://github.com/zode-kit/zode.git");
    cx.update(|cx| {
        use_test_environment(cx);
        let environment = GithubEnvironment::get(cx);
        let backend = backend.clone();
        cx.set_global(GithubEnvironment {
            credentials: Arc::new(MemoryKeychain::holding("ghp_test")),
            make_backend: Arc::new(move |_token, _cx| backend.clone()),
            ..environment
        });
    });
    cx.run_until_parked();
    backend
}

async fn pull_request(
    fixture: &Fixture,
    cx: &mut TestAppContext,
) -> Result<(Option<PullRequestSummary>, bool), BrowseError> {
    let request = WorkspaceRequest::PullRequest {
        root: fixture.root.clone(),
    };
    match fixture.look(request, cx).await?.pop() {
        Some(WorkspaceReply::PullRequest {
            pull_request,
            can_change,
        }) => Ok((pull_request.map(|summary| *summary), can_change)),
        other => panic!("not a pull request: {other:?}"),
    }
}

fn merge(head: &str, method: MergeChoice) -> WorkspaceChange {
    WorkspaceChange::Merge {
        number: 7,
        head: head.into(),
        method,
    }
}

fn review(head: &str, verdict: ReviewVerdict, body: &str) -> WorkspaceChange {
    WorkspaceChange::Review {
        number: 7,
        head: head.into(),
        verdict,
        body: body.into(),
    }
}

#[gpui::test]
async fn the_pull_request_of_the_branch_is_shown_with_its_files_diffs(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    on_github(&fs, cx);
    let (shown, can_change) = pull_request(&fixture, cx).await.expect("reads");
    assert!(can_change);
    let shown = shown.expect("the branch has one");
    assert_eq!(shown.repository, "zode-kit/zode");
    assert_eq!((shown.number, shown.state.as_str()), (7, "open"));
    assert_eq!(shown.head, HEAD);
    assert_eq!(shown.description, "What and why");
    assert_eq!(
        shown.merge_methods,
        [MergeChoice::Merge, MergeChoice::Squash, MergeChoice::Rebase]
    );
    assert_eq!(shown.merge_problem, None);

    let diff = |number: u64, path: &str| WorkspaceRequest::PullRequestDiff {
        root: fixture.root.clone(),
        number,
        path: path.into(),
    };
    let (text, _) = joined(fixture.look(diff(7, "src/a.rs"), cx).await.expect("a diff"));
    assert_eq!(
        text,
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
         @@ -1 +1 @@\n-before\n+after\n"
    );
    for (request, expected) in [
        (diff(7, "logo.png"), error_code::BINARY),
        (diff(7, "not/there.rs"), error_code::NOT_FOUND),
        (diff(8, "src/a.rs"), workspace_error::CHANGED),
    ] {
        assert_eq!(code(fixture.look(request, cx).await), expected);
    }
}

#[gpui::test]
async fn a_fork_finds_its_pull_request_where_it_was_forked_from(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let mut details = details();
    details.pull_request.is_cross_repository = true;
    details.head_repository = Some("ada/zode".into());
    let backend =
        FakeGithubBackend::new().with_pull_request_details(&repository("zode-kit"), details);
    on_github_with(&fs, backend, cx);
    let git = Path::new(path!("/work/.git"));
    fs.set_remote_for_repo(git, "origin", "https://github.com/ada/zode.git");
    fs.set_remote_for_repo(git, "upstream", "https://github.com/zode-kit/zode.git");
    cx.run_until_parked();
    let (shown, _) = pull_request(&fixture, cx).await.expect("reads");
    assert_eq!(shown.expect("it has one").repository, "zode-kit/zode");
}

#[gpui::test]
async fn no_pull_request_no_github_and_no_sign_in_are_told_apart(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    cx.update(use_test_environment);
    assert_eq!(
        code(pull_request(&fixture, cx).await),
        workspace_error::UNSUPPORTED,
        "the repository is not on GitHub"
    );
    on_github_with(&fs, FakeGithubBackend::new(), cx);
    assert_eq!(pull_request(&fixture, cx).await, Ok((None, true)));
    cx.update(use_test_environment);
    assert_eq!(
        code(pull_request(&fixture, cx).await),
        workspace_error::NEEDS_COMPUTER,
        "signing in is done on the computer"
    );
}

#[gpui::test]
async fn a_pull_request_is_commented_on_reviewed_and_merged(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let backend = on_github(&fs, cx);
    for change in [
        WorkspaceChange::Comment {
            number: 7,
            body: "Nice".into(),
        },
        review(HEAD, ReviewVerdict::Approve, ""),
        review(HEAD, ReviewVerdict::RequestChanges, "Rename it"),
        merge(HEAD, MergeChoice::Squash),
    ] {
        fixture.change(change, cx).await.expect("is done");
    }
    let submitted = |event, body: &str| {
        FakeWrite::SubmitReview(
            repository("zode-kit"),
            7,
            NewReview {
                commit_id: HEAD.into(),
                event,
                body: body.into(),
                comments: Vec::new(),
            },
        )
    };
    assert_eq!(
        backend.writes(),
        [
            FakeWrite::AddComment(repository("zode-kit"), 7, "Nice".into()),
            submitted(ReviewEvent::Approve, ""),
            submitted(ReviewEvent::RequestChanges, "Rename it"),
            FakeWrite::MergePullRequest("PR_7".into(), MergeMethod::Squash, HEAD.into()),
        ]
    );
}

#[gpui::test]
async fn nothing_is_said_or_merged_about_what_the_device_did_not_see(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let backend = on_github(&fs, cx);
    let comment = |number, body: &str| WorkspaceChange::Comment {
        number,
        body: body.into(),
    };
    let pushed_since = "2222222222222222222222222222222222222222";
    for (change, expected) in [
        (
            merge(pushed_since, MergeChoice::Merge),
            workspace_error::CHANGED,
        ),
        (merge("", MergeChoice::Merge), workspace_error::CHANGED),
        (
            review(pushed_since, ReviewVerdict::Approve, ""),
            workspace_error::CHANGED,
        ),
        (comment(8, "Nice"), workspace_error::CHANGED),
        (comment(7, " \n"), error_code::MALFORMED),
        (
            comment(7, &"x".repeat(64 * 1024 + 1)),
            error_code::MALFORMED,
        ),
        (
            review(HEAD, ReviewVerdict::RequestChanges, ""),
            error_code::MALFORMED,
        ),
    ] {
        assert_eq!(
            code(fixture.change(change.clone(), cx).await),
            expected,
            "{change:?}"
        );
    }
    assert_eq!(backend.writes(), []);
}

#[gpui::test]
async fn a_pull_request_that_cannot_be_merged_says_why_and_is_not(cx: &mut TestAppContext) {
    let (fs, fixture) = fake_repository(cx).await;
    let mut conflicting = details();
    conflicting.mergeable = Mergeable::Conflicting;
    let backend =
        FakeGithubBackend::new().with_pull_request_details(&repository("zode-kit"), conflicting);
    let backend = on_github_with(&fs, backend, cx);
    let (shown, _) = pull_request(&fixture, cx).await.expect("reads");
    let shown = shown.expect("it has one");
    assert_eq!(shown.merge_methods, []);
    assert_eq!(shown.merge_problem.as_deref(), Some("conflicts"));
    assert_eq!(
        code(fixture.change(merge(HEAD, MergeChoice::Merge), cx).await),
        workspace_error::REFUSED
    );
    assert_eq!(backend.writes(), []);
}

// ---- real repositories ----

/// Runs git in a repository of the test's own, blind to the configuration of
/// whoever runs the tests.
#[allow(clippy::disallowed_methods, reason = "a test may wait for git")]
fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository with one commit on `main`, whose folder is given.
fn real_repository(root: &Path) -> PathBuf {
    let work = root.join("work");
    std::fs::create_dir_all(work.join("nested")).expect("folders");
    git(&work, &["init", "--quiet", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", ".git/hooks"),
    ] {
        git(&work, &["config", key, value]);
    }
    std::fs::write(work.join("nested/file.txt"), "before\n").expect("written");
    git(&work, &["add", "."]);
    git(&work, &["commit", "--quiet", "-m", "First"]);
    work
}

/// An empty repository beside `work`, which knows it as `name`.
fn bare_remote(root: &Path, work: &Path, name: &str) -> PathBuf {
    let remote = root.join(format!("{name}.git"));
    git(root, &["init", "--quiet", "--bare", &format!("{name}.git")]);
    git(work, &["remote", "add", name, &remote.to_string_lossy()]);
    remote
}

fn head(directory: &Path, name: &str) -> String {
    git(directory, &["rev-parse", name])
}

async fn open_real(work: &Path, cx: &mut TestAppContext) -> Fixture {
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let fixture = Fixture::open(fs, work, cx).await;
    let scan = fixture.project.read_with(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next().expect("a folder");
        worktree
            .read(cx)
            .as_local()
            .expect("a local folder")
            .scan_complete()
    });
    scan.await;
    fixture.rescan(cx).await;
    fixture
}

#[gpui::test]
async fn the_diff_of_one_file_is_its_own_and_comes_in_parts(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    std::fs::write(work.join("other.txt"), "other\n").expect("written");
    git(&work, &["add", "other.txt"]);
    let fixture = open_real(&work, cx).await;
    let diff = |path: &str| WorkspaceRequest::ChangeDiff {
        root: fixture.root.clone(),
        path: path.into(),
    };
    let (text, _) = joined(
        fixture
            .look(diff("nested/file.txt"), cx)
            .await
            .expect("a diff"),
    );
    assert!(text.contains("-before\n+after\n"), "{text}");
    assert!(!text.contains("other"), "{text}");

    let long: String = (0..60_000).map(|line| format!("line {line}\n")).collect();
    assert!(long.len() > MAX_FILE_DIFF_BYTES);
    std::fs::write(work.join("nested/file.txt"), long).expect("written");
    fixture.rescan(cx).await;
    let replies = fixture
        .look(diff("nested/file.txt"), cx)
        .await
        .expect("a diff");
    assert!(replies.len() > 10, "it comes in parts");
    let (text, end) = joined(replies);
    assert!(text.len() <= MAX_FILE_DIFF_BYTES);
    assert!(matches!(
        end,
        WorkspaceReply::ChangeDiff {
            truncated: true,
            ..
        }
    ));
}

#[gpui::test]
async fn a_push_reaches_the_only_remote_and_then_the_branch_it_tracks(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let root = dunce::canonicalize(root.path()).expect("a real path");
    let work = real_repository(&root);
    let fixture = open_real(&work, cx).await;
    assert_eq!(
        code(fixture.push(cx).await),
        workspace_error::REFUSED,
        "there is no remote"
    );

    git(&root, &["init", "--quiet", "--bare", "remote.git"]);
    let remote = root.join("remote.git");
    let address = remote.to_string_lossy().into_owned();
    git(&work, &["remote", "add", "origin", &address]);
    fixture.push(cx).await.expect("pushes");
    assert_eq!(head(&remote, "main"), head(&work, "HEAD"));
    assert_eq!(head(&work, "main@{upstream}"), head(&work, "HEAD"));

    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["commit", "--quiet", "-am", "Second"]);
    fixture.rescan(cx).await;
    assert_eq!(fixture.changes(cx).await.ahead, 1);
    fixture.push(cx).await.expect("pushes again");
    assert_eq!(head(&remote, "main"), head(&work, "HEAD"));
    assert_eq!(fixture.changes(cx).await.ahead, 0);

    // Somebody else pushed: a device never overwrites that.
    git(&work, &["commit", "--quiet", "--amend", "-m", "Rewritten"]);
    fixture.rescan(cx).await;
    let pushed = head(&remote, "main");
    assert_eq!(code(fixture.push(cx).await), workspace_error::REFUSED);
    assert_eq!(head(&remote, "main"), pushed);

    git(&work, &["checkout", "--quiet", "-b", "fresh"]);
    git(&work, &["remote", "add", "second", &address]);
    fixture.rescan(cx).await;
    assert_eq!(
        code(fixture.push(cx).await),
        workspace_error::NEEDS_COMPUTER,
        "which of two remotes is not for a device to guess"
    );
}

#[gpui::test]
async fn a_push_never_goes_to_the_branch_a_new_one_was_made_from(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let root = dunce::canonicalize(root.path()).expect("a real path");
    let work = real_repository(&root);
    let remote = bare_remote(&root, &work, "origin");
    git(&work, &["push", "--quiet", "origin", "main"]);
    git(
        &work,
        &[
            "checkout",
            "--quiet",
            "-b",
            "feature",
            "--track",
            "origin/main",
        ],
    );
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["commit", "--quiet", "-am", "Second"]);
    let fixture = open_real(&work, cx).await;
    let main = head(&remote, "main");
    let changes = fixture.changes(cx).await;
    assert_eq!(changes.upstream.as_deref(), Some("origin/main"));
    assert_eq!(changes.push_to.as_deref(), Some("origin/feature"));
    fixture.push(cx).await.expect("pushes");
    assert_eq!(head(&remote, "main"), main, "main does not move");
    assert_eq!(head(&remote, "feature"), head(&work, "HEAD"));
    assert_eq!(
        git(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "origin/main",
        "what it tracks is its owner's choice"
    );
}

#[gpui::test]
async fn a_checked_out_pull_request_is_pushed_on_the_computer(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let root = dunce::canonicalize(root.path()).expect("a real path");
    let work = real_repository(&root);
    let remote = bare_remote(&root, &work, "origin");
    git(&work, &["push", "--quiet", "origin", "main:login"]);
    let branch = ["checkout", "--quiet", "-b", "pr-12-login"];
    git(&work, &[&branch[..], &["--track", "origin/login"]].concat());
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["commit", "--quiet", "-am", "Second"]);
    let fixture = open_real(&work, cx).await;
    assert_eq!(fixture.changes(cx).await.push_to, None);
    let refused = fixture.push(cx).await.expect_err("not from here");
    assert_eq!(refused.code, workspace_error::NEEDS_COMPUTER);
    assert!(refused.message.contains("origin/login"), "{refused:?}");
    assert_eq!(
        git(&remote, &["for-each-ref", "refs/heads/pr-12-login"]),
        ""
    );
}

#[gpui::test]
async fn a_push_goes_where_git_is_told_to_and_only_where_it_was_shown_to(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let root = dunce::canonicalize(root.path()).expect("a real path");
    let work = real_repository(&root);
    let origin = bare_remote(&root, &work, "origin");
    let fork = bare_remote(&root, &work, "fork");
    git(&work, &["push", "--quiet", "origin", "main"]);
    let branch = [
        "checkout",
        "--quiet",
        "-b",
        "feature",
        "--track",
        "origin/main",
    ];
    git(&work, &branch);
    std::fs::write(work.join("nested/file.txt"), "after\n").expect("written");
    git(&work, &["commit", "--quiet", "-am", "Second"]);
    let fixture = open_real(&work, cx).await;
    let configure = |name: &str, value: &str| {
        git(&work, &["config", name, value]);
    };
    let is_on = |remote: &Path, branch: &str| {
        !git(remote, &["for-each-ref", &format!("refs/heads/{branch}")]).is_empty()
    };

    let shown = fixture.changes(cx).await.push_to;
    assert_eq!(shown.as_deref(), Some("origin/feature"));
    configure("branch.feature.pushRemote", "fork");
    let moved = fixture
        .change(WorkspaceChange::Push { to: shown }, cx)
        .await;
    assert_eq!(code(moved), workspace_error::CHANGED);
    assert!(!is_on(&origin, "feature") && !is_on(&fork, "feature"));

    assert_eq!(
        fixture.changes(cx).await.push_to.as_deref(),
        Some("fork/feature")
    );
    fixture.push(cx).await.expect("pushes");
    assert!(is_on(&fork, "feature") && !is_on(&origin, "feature"));

    configure("remote.fork.push", "refs/heads/*:refs/heads/mine/*");
    assert_eq!(
        fixture.changes(cx).await.push_to.as_deref(),
        Some("fork/mine/feature")
    );

    // The branch it tracks is on another remote than it is pushed to.
    git(&work, &["config", "--unset", "remote.fork.push"]);
    configure("push.default", "upstream");
    assert_eq!(fixture.changes(cx).await.push_to, None);
    assert_eq!(
        code(fixture.push(cx).await),
        workspace_error::NEEDS_COMPUTER
    );

    configure("branch.feature.pushRemote", &fork.to_string_lossy());
    assert_eq!(
        code(fixture.push(cx).await),
        workspace_error::NEEDS_COMPUTER,
        "an address is no name to show"
    );

    git(&work, &["config", "--unset", "branch.feature.pushRemote"]);
    assert_eq!(
        fixture.changes(cx).await.push_to.as_deref(),
        Some("origin/main"),
        "somebody asked for just that"
    );
    fixture.push(cx).await.expect("pushes");
    assert_eq!(head(&origin, "main"), head(&work, "HEAD"));
}

#[gpui::test]
async fn a_file_staged_as_new_and_deleted_since_is_only_unstaged(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    std::fs::write(work.join("new.txt"), "new\n").expect("written");
    git(&work, &["add", "new.txt"]);
    std::fs::remove_file(work.join("new.txt")).expect("removed");
    let fixture = open_real(&work, cx).await;
    assert_eq!(fixture.states(cx).await.len(), 1);
    fixture.discard(&["new.txt"], cx).await.expect("discards");
    assert_eq!(fixture.states(cx).await, []);
}

#[cfg(unix)]
#[gpui::test]
async fn a_save_that_fails_takes_back_its_own_edit_and_nothing_typed_since(
    cx: &mut TestAppContext,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().expect("a folder");
    let work = real_repository(&dunce::canonicalize(root.path()).expect("a real path"));
    let path = work.join("nested/file.txt");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).expect("changes");
    let fixture = open_real(&work, cx).await;
    let buffer = fixture
        .project
        .update(cx, |project, cx| project.open_local_buffer(&path, cx))
        .await
        .expect("opens");
    let (_, version) = fixture.file("nested/file.txt", cx).await.expect("reads");
    let refused = fixture
        .save("nested/file.txt", &version, "by phone\n", cx)
        .await;
    assert_eq!(code(refused), workspace_error::REFUSED);
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "before\n");
        assert!(!buffer.is_dirty());
    });

    // Somebody types right after the phone's edit appears.
    let mut typed = false;
    let _typing = cx.update(|cx| {
        cx.observe(&buffer, move |buffer, cx| {
            if !typed && buffer.read(cx).text() == "by phone\n" {
                typed = true;
                buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
            }
        })
    });
    let refused = fixture
        .save("nested/file.txt", &version, "by phone\n", cx)
        .await;
    assert_eq!(code(refused), workspace_error::REFUSED);
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.text(), "typed by phone\n");
        assert!(buffer.is_dirty());
    });
}

#[cfg(unix)]
#[gpui::test]
async fn a_link_out_of_the_folder_is_neither_read_nor_saved_through(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("a folder");
    let root = dunce::canonicalize(root.path()).expect("a real path");
    let work = real_repository(&root);
    std::fs::write(root.join("secret.txt"), "secret\n").expect("written");
    std::os::unix::fs::symlink(root.join("secret.txt"), work.join("link.txt")).expect("a link");
    std::os::unix::fs::symlink(&root, work.join("up")).expect("a link");
    let fixture = open_real(&work, cx).await;
    for path in ["link.txt", "up/secret.txt"] {
        assert_eq!(
            code(fixture.file(path, cx).await),
            error_code::NOT_FOUND,
            "{path}"
        );
        assert_eq!(
            code(fixture.save(path, "v", "mine\n", cx).await),
            error_code::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("secret.txt")).expect("reads"),
        "secret\n"
    );
}

// ---- usage ----

#[test]
fn usage_is_the_last_reading_of_each_quota_that_has_not_reset() {
    let series = |account: &str, window: &str, points: &[(i64, u8, Option<i64>)]| ReadingSeries {
        agent: "Claude".into(),
        host: None,
        account: Some(account.to_string().into()),
        account_key: account.to_string().into(),
        window: window.to_string().into(),
        points: points
            .iter()
            .map(|(at, used, resets)| ReadingPoint(*at, *used, *resets))
            .collect(),
    };
    let shown = accounts(
        vec![
            series("work", "Session", &[(10, 20, None), (50, 40, Some(200))]),
            series("work", "Week", &[(50, 130, None)]),
            series("home", "Session", &[(50, 90, Some(100))]),
            series("empty", "Session", &[]),
        ],
        100,
    );
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].account.as_deref(), Some("work"));
    assert_eq!(
        shown[0].windows,
        [
            UsageWindow {
                name: "Session".into(),
                used_percent: 40,
                read_at: 50,
                resets_at: Some(200),
            },
            UsageWindow {
                name: "Week".into(),
                used_percent: 100,
                read_at: 50,
                resets_at: None,
            },
        ]
    );
}
