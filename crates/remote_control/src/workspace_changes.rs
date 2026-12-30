//! The uncommitted changes of an open folder, for a paired device: listing
//! them, and staging, discarding and committing them the way the Git panel does.
//!
//! What is thrown away or committed is what the device showed: it names the
//! versions it was given, and anything that changed since is refused.
//!
//! What a device names is looked up among the changes git reports, and never
//! joined onto the disk. Hooks and signing are the repository's own. Whatever
//! git asks somebody for -- a passphrase, a sign-in -- is refused here: it is
//! for the person at the computer, and is never passed on to the device.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};

use anyhow::Context as _;
use fs::{Fs, MTime};
use git::{
    repository::RepoPath,
    status::{FileStatus, StageStatus, StatusCode, TrackedStatus},
};
use gpui::{App, AsyncApp, Entity};
use project::{
    Project, ProjectPath,
    git_store::{LocalRepositoryState, RepositoryState, StatusEntry},
};
use remote_relay_protocol::{
    ChangedFile, ChangesReply, FileState, MAX_CHANGED_PATHS, ShownFile, StagedState, error_code,
    workspace_error,
};
use sha2::{Digest as _, Sha256};
use util::{ResultExt as _, rel_path::RelPath};
use worktree::Worktree;

use crate::{
    file_browse::{BrowseError, ShownRepository, snapshot_path},
    session_history::clip,
    workspace_git::{Git, Writing},
    workspace_push,
};

/// The most changed files that are listed.
pub(crate) const MAX_LISTED_CHANGES: usize = 2000;
/// The most the paths of a listing may weigh, so that however they are escaped
/// the listing is a message a device reads.
const MAX_LISTED_PATH_BYTES: usize = 256 * 1024;
/// The longest commit message a device may send.
pub(crate) const MAX_COMMIT_MESSAGE_BYTES: usize = 64 * 1024;
/// The most characters of what git or a hook said that are passed on.
const MAX_REFUSAL_CHARS: usize = 2000;

/// `error` in git's own words, cut to what a phone can show.
pub(crate) fn refused(error: &anyhow::Error) -> BrowseError {
    BrowseError::new(
        workspace_error::REFUSED,
        clip(format!("{error:#}").trim(), MAX_REFUSAL_CHARS),
    )
}

pub(crate) fn changed_since(message: &str) -> BrowseError {
    BrowseError::new(workspace_error::CHANGED, message)
}

fn file_state(status: FileStatus) -> FileState {
    let tracked = match status {
        FileStatus::Untracked => return FileState::Untracked,
        FileStatus::Unmerged(_) => return FileState::Conflict,
        FileStatus::Ignored => return FileState::Other,
        FileStatus::Tracked(tracked) => tracked,
    };
    let TrackedStatus {
        index_status,
        worktree_status,
    } = tracked;
    if status.is_deleted() {
        FileState::Deleted
    } else if status.is_created() {
        FileState::Added
    } else if [index_status, worktree_status].contains(&StatusCode::Renamed) {
        FileState::Renamed
    } else {
        FileState::Modified
    }
}

fn staged_state(status: FileStatus) -> StagedState {
    match status.staging() {
        StageStatus::Staged => StagedState::All,
        StageStatus::PartiallyStaged => StagedState::Partly,
        StageStatus::Unstaged => StagedState::None,
    }
}

/// What git last reported of `shown`, cut to what its folder shows.
pub(crate) async fn list(
    git: &Git,
    project: &Entity<Project>,
    shown: &ShownRepository,
    worktree: &Entity<Worktree>,
    can_change: bool,
    cx: &mut AsyncApp,
) -> ChangesReply {
    let branch = shown.repository.read_with(cx, |repository, _| {
        Some(repository.branch.as_ref()?.name().to_string())
    });
    let push_to = async {
        match &branch {
            Some(branch) => workspace_push::shown_destination(git, branch).await,
            None => None,
        }
    };
    let (staged, push_to) = futures::join!(Staged::read(git), push_to);
    // It can still be looked at. What is asked to be changed is read again
    // then, and refused in git's own words.
    let staged = staged
        .context("could not read what is staged for a device")
        .log_err();
    let mut reply = cx.update(|cx| cached(shown, cx));
    reply.can_change = can_change;
    reply.push_to = push_to;
    let Some(staged) = staged else {
        return reply;
    };
    let (fs, directory) = cx.update(|cx| {
        (
            project.read(cx).fs().clone(),
            shown.repository.read(cx).work_directory_abs_path.clone(),
        )
    });
    for file in &mut reply.files {
        let Some(inside) = snapshot_path(&file.path) else {
            continue;
        };
        let path = RepoPath::from_rel_path(&shown.scope.join(inside));
        // As the folder last saw it, which is what git's report goes by. It
        // does not look into ignored folders, where a tracked file can be.
        let seen = worktree.read_with(cx, |worktree, _| {
            let entry = worktree.entry_for_path(inside)?;
            Some(OnDisk {
                modified: entry.mtime?,
                size: entry.size,
            })
        });
        let on_disk = match seen {
            Some(seen) => Some(seen),
            None => on_disk(&fs, &directory, &path).await.log_err().flatten(),
        };
        file.version = staged.version_of(&path, on_disk.as_ref());
    }
    reply.staged_version = if staged.is_all_listed(shown, &reply.files) {
        staged.version
    } else {
        // Nothing is committed by this listing: something staged is not in it,
        // if only because the folder had not heard of it yet.
        hashed(&[staged.version.as_bytes(), b"not all listed"])
    };
    reply
}

fn cached(shown: &ShownRepository, cx: &App) -> ChangesReply {
    let repository = shown.repository.read(cx);
    let mut reply = ChangesReply::default();
    if let Some(branch) = &repository.branch {
        reply.branch = Some(branch.name().to_string());
        if let Some(status) = branch.tracking_status() {
            reply.upstream = branch
                .upstream
                .as_ref()
                .and_then(|upstream| upstream.stripped_ref_name())
                .map(str::to_string);
            reply.ahead = status.ahead;
            reply.behind = status.behind;
        }
    }
    let mut path_bytes = 0;
    for entry in repository.cached_status() {
        if entry.status.is_ignored() {
            continue;
        }
        let inside = (shown.shows)(&entry.repo_path)
            .then(|| entry.repo_path.strip_prefix(&shown.scope).log_err())
            .flatten();
        let Some(inside) = inside else {
            if entry.status.staging().has_staged() {
                reply.staged_elsewhere += 1;
            }
            continue;
        };
        path_bytes += inside.as_unix_str().len();
        if reply.files.len() >= MAX_LISTED_CHANGES || path_bytes > MAX_LISTED_PATH_BYTES {
            reply.truncated = true;
            if entry.status.staging().has_staged() {
                reply.staged_elsewhere += 1;
            }
            continue;
        }
        reply.files.push(ChangedFile {
            path: inside.as_unix_str().to_string(),
            state: file_state(entry.status),
            staged: staged_state(entry.status),
            added: entry.diff_stat.map(|stat| stat.added),
            deleted: entry.diff_stat.map(|stat| stat.deleted),
            version: String::new(),
        });
    }
    reply
}

/// The change `path` names, if the folder shows it.
pub(crate) fn find(
    shown: &ShownRepository,
    path: &str,
    cx: &App,
) -> Result<StatusEntry, BrowseError> {
    let inside = snapshot_path(path)
        .filter(|path| !path.is_empty())
        .ok_or_else(BrowseError::not_found)?;
    let repo_path = RepoPath::from_rel_path(&shown.scope.join(inside));
    if !(shown.shows)(&repo_path) {
        return Err(BrowseError::not_found());
    }
    shown
        .repository
        .read(cx)
        .status_for_path(&repo_path)
        .filter(|entry| !entry.status.is_ignored())
        .ok_or_else(|| changed_since("that file has no uncommitted changes any more"))
}

/// Every one of `paths`, or an error if any cannot be acted on: half of what
/// was asked for is not what was asked for.
fn find_all(
    shown: &ShownRepository,
    paths: &[String],
    cx: &App,
) -> Result<Vec<StatusEntry>, BrowseError> {
    if paths.is_empty() || paths.len() > MAX_CHANGED_PATHS {
        return Err(BrowseError::new(
            error_code::MALFORMED,
            format!("name between 1 and {MAX_CHANGED_PATHS} files"),
        ));
    }
    paths.iter().map(|path| find(shown, path, cx)).collect()
}

fn repo_paths<'a>(entries: impl IntoIterator<Item = &'a StatusEntry>) -> Vec<RepoPath> {
    entries
        .into_iter()
        .map(|entry| entry.repo_path.clone())
        .collect()
}

pub(crate) async fn stage(
    project: &Entity<Project>,
    shown: &ShownRepository,
    paths: &[String],
    stage: bool,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    // A path that is no change here is refused without waiting for a turn.
    cx.update(|cx| find_all(shown, paths, cx))?;
    // A job the repository was given runs whether or not anyone still waits for
    // it, so it is given this one only once nothing is ahead: a change stopped
    // while it waits leaves the index alone.
    shown
        .repository
        .update(cx, |repository, _| {
            repository.send_job(None, |_, _| async {})
        })
        .await
        .map_err(|_| refused(&anyhow::anyhow!("git was stopped")))?;
    // Looked at in the same turn that stages, which saves what is unsaved first.
    cx.update(|cx| {
        let entries = find_all(shown, paths, cx)?;
        for entry in &entries {
            refuse_unsaved(project, shown, &entry.repo_path, cx)?;
        }
        let paths = repo_paths(&entries);
        Ok::<_, BrowseError>(shown.repository.update(cx, |repository, cx| {
            if stage {
                repository.stage_entries(paths, cx)
            } else {
                repository.unstage_entries(paths, cx)
            }
        }))
    })?
    .await
    .map_err(|error| refused(&error))
}

/// What is staged, as git has it now.
struct Staged {
    /// What git says of each staged file, by its path in the repository.
    files: HashMap<String, String>,
    /// Names all of it, and what a commit of it would follow.
    version: String,
}

fn hashed(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.len().to_le_bytes());
        hasher.update(part);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Staged {
    async fn read(git: &Git) -> anyhow::Result<Self> {
        let (branch, commit, staged) = futures::try_join!(
            // Both fail, and say nothing, where there is none.
            git.look(&["symbolic-ref", "--quiet", "HEAD"]),
            git.look(&["rev-parse", "--verify", "--quiet", "HEAD"]),
            git.read(&[
                "diff",
                "--cached",
                "--raw",
                "-z",
                "--no-abbrev",
                "--no-renames",
                "--no-relative",
                "--no-ext-diff",
                // A commit takes a submodule the repository says to overlook.
                "--ignore-submodules=none",
            ]),
        )?;
        let text = String::from_utf8_lossy(&staged);
        let mut fields = text.split_terminator('\0');
        let mut files = HashMap::new();
        while let (Some(change), Some(path)) = (fields.next(), fields.next()) {
            files.insert(path.to_string(), change.to_string());
        }
        Ok(Self {
            files,
            version: hashed(&[&branch.stdout, &commit.stdout, &staged]),
        })
    }

    /// Whether every staged file is one of `listed`, the changes of `shown`.
    fn is_all_listed(&self, shown: &ShownRepository, listed: &[ChangedFile]) -> bool {
        let listed: HashSet<&str> = listed.iter().map(|file| file.path.as_str()).collect();
        self.files.keys().all(|path| {
            RelPath::unix(path)
                .ok()
                .and_then(|path| path.strip_prefix(&shown.scope).ok())
                .is_some_and(|inside| listed.contains(inside.as_unix_str()))
        })
    }

    /// Whether a device may be told of every staged file.
    fn may_all_be_shown(&self, shown: &ShownRepository) -> bool {
        self.files.keys().all(|path| {
            RelPath::unix(path).is_ok_and(|path| (shown.shows)(&RepoPath::from_rel_path(path)))
        })
    }

    /// Names a file by how it is staged and by what is on disk.
    fn version_of(&self, path: &RepoPath, on_disk: Option<&OnDisk>) -> String {
        let staged = self.files.get(path.as_unix_str());
        let on_disk = on_disk.map(|OnDisk { modified, size }| format!("{modified:?} {size}"));
        hashed(&[
            staged.map(String::as_bytes).unwrap_or_default(),
            on_disk.unwrap_or_default().as_bytes(),
        ])
    }
}

/// What tells one content of a file from the next without reading it.
#[derive(PartialEq)]
struct OnDisk {
    modified: MTime,
    size: u64,
}

async fn on_disk(
    fs: &Arc<dyn Fs>,
    repository: &Path,
    path: &RepoPath,
) -> anyhow::Result<Option<OnDisk>> {
    let metadata = fs.metadata(&repository.join(path.as_std_path())).await?;
    Ok(metadata.map(|metadata| OnDisk {
        modified: metadata.mtime,
        size: metadata.len,
    }))
}

fn refuse_unsaved(
    project: &Entity<Project>,
    shown: &ShownRepository,
    path: &RepoPath,
    cx: &App,
) -> Result<(), BrowseError> {
    let is_unsaved = shown
        .repository
        .read(cx)
        .repo_path_to_project_path(path, cx)
        .and_then(|path| project.read(cx).get_open_buffer(&path, cx))
        .is_some_and(|buffer| buffer.read(cx).is_dirty());
    if is_unsaved {
        return Err(changed_since(&format!(
            "{} has unsaved changes on the computer",
            path.as_unix_str()
        )));
    }
    Ok(())
}

/// Puts files back to the last commit, and moves files the last commit does
/// not have to the trash, if all of them still are what the device was shown.
pub(crate) async fn discard(
    git: Git,
    project: &Entity<Project>,
    shown: &ShownRepository,
    files: Vec<ShownFile>,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    let project = project.clone();
    let repository = shown.repository.clone();
    let shown = shown.clone();
    // A path that is no change here is refused without waiting for a turn.
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    cx.update(|cx| find_all(&shown, &paths, cx))?;
    // The files are looked at in the same turn that throws them away: they may
    // be edited for as long as another job of the repository takes.
    git.in_turn(&repository, "git checkout", cx, async move |writing| {
        discard_in_turn(writing, &project, &shown, &files).await
    })
    .await
}

async fn discard_in_turn(
    writing: Writing,
    project: &Entity<Project>,
    shown: &ShownRepository,
    files: &[ShownFile],
) -> Result<(), BrowseError> {
    let RepositoryState::Local(LocalRepositoryState {
        backend,
        environment,
        ..
    }) = &writing.repository
    else {
        return Err(BrowseError::internal(
            "the repository is not on this machine",
        ));
    };
    let cx = &mut writing.cx.clone();
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let entries = cx.update(|cx| find_all(shown, &paths, cx))?;
    let staged_now = Staged::read(&writing.git)
        .await
        .map_err(|error| refused(&error))?;
    let (fs, directory) = cx.update(|cx| {
        (
            project.read(cx).fs().clone(),
            shown.repository.read(cx).work_directory_abs_path.clone(),
        )
    });
    let mut found = HashMap::new();
    for (entry, file) in entries.iter().zip(files) {
        let on_disk = on_disk(&fs, &directory, &entry.repo_path)
            .await
            .map_err(|error| refused(&error))?;
        if staged_now.version_of(&entry.repo_path, on_disk.as_ref()) != file.version {
            return Err(changed_since(&format!(
                "{} changed since it was listed",
                file.path
            )));
        }
        // One that was staged and then deleted is only unstaged.
        if let Some(on_disk) = on_disk {
            found.insert(entry.repo_path.clone(), on_disk);
        }
    }
    let staged = repo_paths(
        entries
            .iter()
            .filter(|entry| entry.status.staging().has_staged()),
    );
    let (new, known): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|entry| entry.status.is_created());
    // Looked up before anything changes, so a file that cannot be trashed
    // leaves the rest alone too.
    let new_paths = cx.update(|cx| {
        for entry in new.iter().chain(&known) {
            refuse_unsaved(project, shown, &entry.repo_path, cx)?;
        }
        let repository = shown.repository.read(cx);
        new.iter()
            .filter(|entry| found.contains_key(&entry.repo_path))
            .map(|entry| {
                repository
                    .repo_path_to_project_path(&entry.repo_path, cx)
                    .filter(|path| project.read(cx).entry_for_path(path, cx).is_some())
                    .map(|path| (entry.repo_path.clone(), path))
                    .ok_or_else(|| changed_since("a file is not there any more"))
            })
            .collect::<Result<Vec<(RepoPath, ProjectPath)>, BrowseError>>()
    })?;
    writing.go_on()?;
    if !staged.is_empty() {
        backend
            .unstage_paths(staged, environment.clone())
            .await
            .map_err(|error| refused(&error))?;
        writing.go_on()?;
    }
    if !known.is_empty() {
        backend
            .checkout_files("HEAD".to_string(), repo_paths(&known), environment.clone())
            .await
            .map_err(|error| refused(&error))?;
    }
    for (repo_path, path) in new_paths {
        writing.go_on()?;
        let now = on_disk(&fs, &directory, &repo_path)
            .await
            .map_err(|error| refused(&error))?;
        if now.as_ref() != found.get(&repo_path) {
            return Err(changed_since(&format!(
                "{} changed since it was listed",
                repo_path.as_unix_str()
            )));
        }
        let trashing = cx.update(|cx| {
            refuse_unsaved(project, shown, &repo_path, cx)?;
            Ok(project.update(cx, |project, cx| project.delete_file(path, true, cx)))
        })?;
        if let Some(trashing) = trashing {
            trashing.await.map_err(|error| refused(&error))?;
        }
    }
    Ok(())
}

/// A commit takes the whole index, so it is not made for a device that would
/// not know all of what it takes.
fn staged_unshown() -> BrowseError {
    BrowseError::new(
        workspace_error::REFUSED,
        "Files are staged that are not shown here. Commit them on the computer, \
         or unstage them there first.",
    )
}

pub(crate) async fn commit(
    git: Git,
    shown: &ShownRepository,
    message: &str,
    staged_version: String,
    cx: &mut AsyncApp,
) -> Result<(), BrowseError> {
    let message = message.trim();
    if message.is_empty() || message.len() > MAX_COMMIT_MESSAGE_BYTES {
        return Err(BrowseError::new(
            error_code::MALFORMED,
            "that is not a commit message",
        ));
    }
    let (has_conflict, has_staged) = cx.update(|cx| {
        let repository = shown.repository.read(cx);
        repository
            .cached_status()
            .fold((false, false), |(conflict, staged), entry| {
                (
                    conflict || entry.status.is_conflicted(),
                    staged || entry.status.staging().has_staged(),
                )
            })
    });
    if has_conflict {
        return Err(BrowseError::new(
            workspace_error::REFUSED,
            "There are still conflicts. Resolve them and stage the files first.",
        ));
    }
    // Not "commit everything" as the Git panel offers: the device was shown
    // what is staged, and that is what a commit from there takes.
    if !has_staged {
        return Err(BrowseError::new(
            workspace_error::REFUSED,
            "Nothing is staged.",
        ));
    }
    let message = message.to_string();
    let repository = shown.repository.clone();
    let shown = shown.clone();
    git.in_turn(&repository, "git commit", cx, async move |writing| {
        // As late as can be: an agent may be staging while the person reads.
        let staged = Staged::read(&writing.git)
            .await
            .map_err(|error| refused(&error))?;
        let listed = writing.cx.clone().update(|cx| cached(&shown, cx).files);
        if !staged.is_all_listed(&shown, &listed) {
            return Err(staged_unshown());
        }
        if staged.version != staged_version {
            return Err(changed_since("what is staged changed since it was listed"));
        }
        // The hooks the Git panel runs, in its order.
        writing
            .run(&["hook", "run", "--ignore-missing", "pre-commit"])
            .await?;
        // A hook runs for as long as it likes, and may stage more meanwhile.
        let staged = Staged::read(&writing.git)
            .await
            .map_err(|error| refused(&error))?;
        if !staged.may_all_be_shown(&shown) {
            return Err(staged_unshown());
        }
        writing
            .run(&[
                "commit",
                "--quiet",
                "-m",
                &message,
                "--cleanup=strip",
                "--no-verify",
            ])
            .await
    })
    .await
}
