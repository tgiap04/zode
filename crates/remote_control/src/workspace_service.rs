//! Answers what a paired device asks about the work in an open folder, and
//! makes the changes it asks for.
//!
//! The folder is named by the id `files_list` gives it, and is one open here.
//! Looking needs no more than that. Every change goes through [`carry_out`],
//! which asks first whether the folder may be more than looked at, so there is
//! one place that decides it, and it is on this computer.

use gpui::{App, AsyncApp, Entity};
use i18n::{t, tr};
use project::Project;
use remote_relay_protocol::{
    ReviewVerdict, ShownFile, WorkspaceChange, WorkspaceReply, WorkspaceRequest,
    split_workspace_text, workspace_error,
};
use worktree::Worktree;

use crate::{
    file_browse::{BrowseError, FileBrowser, ShownRepository},
    open_notice::{change_toast, tell_of_a_change},
    project_open::{MAX_WORKTREE_ID_LEN, may_be_changed},
    project_place::{project_label, root_named},
    session_history::every_open_root,
    workspace_changes,
    workspace_files::{self, SavedFile},
    workspace_git::Git,
    workspace_pull_request, workspace_push, workspace_usage,
    workspace_writes::WriteOutcome,
};

/// The most of one file's diff that is sent.
pub(crate) const MAX_FILE_DIFF_BYTES: usize = 512 * 1024;

/// An open folder a device named.
struct Folder {
    project: Entity<Project>,
    worktree: Entity<Worktree>,
}

impl Folder {
    fn find(files: &Entity<FileBrowser>, root: &str, cx: &App) -> Result<Self, BrowseError> {
        if root.len() > MAX_WORKTREE_ID_LEN {
            return Err(BrowseError::not_found());
        }
        let (project, worktree) = files.read(cx).worktree(root, cx)?;
        if worktree.read(cx).is_single_file() {
            return Err(BrowseError::new(
                workspace_error::UNSUPPORTED,
                "that is a single file and not a folder",
            ));
        }
        Ok(Self { project, worktree })
    }

    fn may_be_changed(&self, cx: &App) -> bool {
        may_be_changed(&self.project, self.worktree.read(cx).id(), cx)
    }

    fn repository(&self, cx: &App) -> Result<ShownRepository, BrowseError> {
        ShownRepository::of(&self.project, &self.worktree, cx)
    }
}

/// `text` in parts, and the reply that ends them.
fn in_parts(text: &str, end: impl FnOnce(u32) -> WorkspaceReply) -> Vec<WorkspaceReply> {
    let mut replies: Vec<WorkspaceReply> = split_workspace_text(text)
        .into_iter()
        .zip(0..)
        .map(|(part, index)| WorkspaceReply::Part {
            index,
            text: part.to_string(),
        })
        .collect();
    let parts = replies.len() as u32;
    replies.push(end(parts));
    replies
}

fn cut_at_line_end(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let end = text
        .bytes()
        .take(max_bytes)
        .rposition(|byte| byte == b'\n')
        .map_or(0, |newline| newline + 1);
    (text.get(..end).unwrap_or_default(), true)
}

/// Answers a request that changes nothing. `outcome`, `cancel` and `write` are
/// the host's to answer, and are not served here.
pub(crate) async fn look(
    files: &Entity<FileBrowser>,
    request: WorkspaceRequest,
    now: i64,
    cx: &mut AsyncApp,
) -> Result<Vec<WorkspaceReply>, BrowseError> {
    match request {
        WorkspaceRequest::Changes { root } => {
            let (folder, shown, can_change) = cx.update(|cx| {
                let folder = Folder::find(files, &root, cx)?;
                let shown = folder.repository(cx)?;
                let can_change = folder.may_be_changed(cx);
                Ok((folder, shown, can_change))
            })?;
            let git = Git::of(&folder.project, &shown.repository, cx).await;
            let changes = workspace_changes::list(
                &git,
                &folder.project,
                &shown,
                &folder.worktree,
                can_change,
                cx,
            )
            .await;
            Ok(vec![WorkspaceReply::Changes(changes)])
        }
        WorkspaceRequest::ChangeDiff { root, path } => {
            let diff = cx.update(|cx| {
                let shown = Folder::find(files, &root, cx)?.repository(cx)?;
                let entry = workspace_changes::find(&shown, &path, cx)?;
                Ok(shown.diff(entry.repo_path, MAX_FILE_DIFF_BYTES, cx))
            })?;
            let (text, truncated) = diff.await?;
            let text = String::from_utf8_lossy(&text);
            Ok(in_parts(&text, |parts| WorkspaceReply::ChangeDiff {
                parts,
                truncated,
            }))
        }
        WorkspaceRequest::File { root, path } => {
            let can_change =
                cx.update(|cx| Ok(Folder::find(files, &root, cx)?.may_be_changed(cx)))?;
            let file = workspace_files::read(files, &root, &path, cx).await?;
            Ok(in_parts(&file.text, |parts| WorkspaceReply::File {
                parts,
                version: file.version.clone(),
                can_change,
            }))
        }
        WorkspaceRequest::PullRequest { root } => {
            let (shown, can_change) = cx.update(|cx| {
                let folder = Folder::find(files, &root, cx)?;
                Ok((folder.repository(cx)?, folder.may_be_changed(cx)))
            })?;
            let pull_request = workspace_pull_request::read(&shown.repository, cx).await?;
            Ok(vec![WorkspaceReply::PullRequest {
                pull_request: pull_request.map(Box::new),
                can_change,
            }])
        }
        WorkspaceRequest::PullRequestDiff { root, number, path } => {
            let shown = cx.update(|cx| Folder::find(files, &root, cx)?.repository(cx))?;
            let text =
                workspace_pull_request::file_diff(&shown.repository, number, &path, cx).await?;
            let (text, truncated) = cut_at_line_end(&text, MAX_FILE_DIFF_BYTES);
            Ok(in_parts(text, |parts| WorkspaceReply::PullRequestDiff {
                parts,
                truncated,
            }))
        }
        WorkspaceRequest::Usage => {
            let (shown, accounts) = cx.update(|cx| workspace_usage::read(now, cx)).await;
            Ok(vec![WorkspaceReply::Usage { shown, accounts }])
        }
        WorkspaceRequest::Outcome { .. }
        | WorkspaceRequest::Cancel { .. }
        | WorkspaceRequest::Write { .. } => {
            Err(BrowseError::internal("that request is answered elsewhere"))
        }
    }
}

/// What two changes in the folder `root` and in another are kept apart by: its
/// repository, or the folder itself. Only what is open here has one, so that a
/// name a device made up is never kept.
pub(crate) fn place_of(
    files: &Entity<FileBrowser>,
    root: &str,
    cx: &App,
) -> Result<String, BrowseError> {
    let repository = match Folder::find(files, root, cx) {
        Ok(folder) => folder.repository(cx).ok(),
        // One file opened by itself: what is asked of it is refused as such.
        Err(error) if error.code == workspace_error::UNSUPPORTED => None,
        Err(error) => return Err(error),
    };
    Ok(repository.map_or_else(
        || root.to_string(),
        |shown| {
            let directory = &shown.repository.read(cx).work_directory_abs_path;
            directory.to_string_lossy().into_owned()
        },
    ))
}

/// Makes `change` in the folder `root`, if that folder may be changed, and
/// tells the screen that `device_name` did.
pub(crate) async fn carry_out(
    files: &Entity<FileBrowser>,
    root: &str,
    change: WorkspaceChange,
    device_name: &str,
    cx: &mut AsyncApp,
) -> WriteOutcome {
    let folder = cx.update(|cx| {
        let folder = Folder::find(files, root, cx)?;
        if !folder.may_be_changed(cx) {
            return Err(BrowseError::new(
                workspace_error::RESTRICTED,
                "that folder is in Restricted Mode; trust it on the computer first",
            ));
        }
        Ok(folder)
    })?;
    let (kind, what) = describe(&change);
    let version = make(files, &folder, root, change, cx).await?;
    log::info!("a device made a change: {kind}");
    let place = cx.update(|cx| {
        let mut roots = every_open_root(false, cx);
        let scopes: Vec<_> = roots.iter().map(|root| root.scope.clone()).collect();
        root_named(&scopes, root).map(|index| roots.swap_remove(index))
    });
    if let Some(place) = place {
        let message = change_toast(device_name, &what, &project_label(&place.scope));
        tell_of_a_change(&place, kind, message, cx);
    }
    Ok(version)
}

/// The kind of `change`, for the log, and what the screen says was done.
fn describe(change: &WorkspaceChange) -> (&'static str, String) {
    let files = |paths: &[String]| match paths {
        [only] => only.clone(),
        paths => tr!("{count} files", count = paths.len()),
    };
    let discarded = |discarded: &[ShownFile]| match discarded {
        [only] => only.path.clone(),
        several => tr!("{count} files", count = several.len()),
    };
    match change {
        WorkspaceChange::Stage { paths } => ("stage", tr!("staged {files}", files = files(paths))),
        WorkspaceChange::Unstage { paths } => {
            ("unstage", tr!("unstaged {files}", files = files(paths)))
        }
        WorkspaceChange::Discard { files } => (
            "discard",
            tr!("discarded the changes to {files}", files = discarded(files)),
        ),
        WorkspaceChange::Commit { .. } => ("commit", t("committed the staged changes").to_string()),
        WorkspaceChange::Push { to } => (
            "push",
            match to {
                Some(to) => tr!("pushed the branch to {to}", to),
                None => t("pushed the branch").to_string(),
            },
        ),
        WorkspaceChange::SaveFile { path, .. } => ("save_file", tr!("saved {path}", path)),
        WorkspaceChange::Comment { number, .. } => (
            "comment",
            tr!("commented on pull request #{number}", number),
        ),
        WorkspaceChange::Review {
            number, verdict, ..
        } => (
            "review",
            match verdict {
                ReviewVerdict::Approve => tr!("approved pull request #{number}", number),
                ReviewVerdict::RequestChanges => {
                    tr!("asked for changes on pull request #{number}", number)
                }
            },
        ),
        WorkspaceChange::Merge { number, .. } => {
            ("merge", tr!("merged pull request #{number}", number))
        }
    }
}

async fn make(
    files: &Entity<FileBrowser>,
    folder: &Folder,
    root: &str,
    change: WorkspaceChange,
    cx: &mut AsyncApp,
) -> WriteOutcome {
    if let WorkspaceChange::SaveFile {
        path,
        version,
        text,
    } = change
    {
        let file = SavedFile {
            files,
            project: &folder.project,
            worktree: &folder.worktree,
            root,
            path: &path,
        };
        return workspace_files::save(file, &version, text, cx)
            .await
            .map(Some);
    }
    let shown = cx.update(|cx| folder.repository(cx))?;
    let repository = &shown.repository;
    let made = match change {
        WorkspaceChange::Stage { paths } => {
            workspace_changes::stage(&folder.project, &shown, &paths, true, cx).await
        }
        WorkspaceChange::Unstage { paths } => {
            workspace_changes::stage(&folder.project, &shown, &paths, false, cx).await
        }
        WorkspaceChange::Discard { files } => {
            let git = Git::of(&folder.project, repository, cx).await;
            workspace_changes::discard(git, &folder.project, &shown, files, cx).await
        }
        WorkspaceChange::Commit {
            message,
            staged_version,
        } => {
            let git = Git::of(&folder.project, repository, cx).await;
            workspace_changes::commit(git, &shown, &message, staged_version, cx).await
        }
        WorkspaceChange::Push { to } => {
            let git = Git::of(&folder.project, repository, cx).await;
            workspace_push::push(git, repository, to, cx).await
        }
        WorkspaceChange::Comment { number, body } => {
            return workspace_pull_request::comment(repository, number, body, cx)
                .await
                .map(|()| None);
        }
        WorkspaceChange::Review {
            number,
            head,
            verdict,
            body,
        } => {
            return workspace_pull_request::review(repository, number, head, verdict, body, cx)
                .await
                .map(|()| None);
        }
        WorkspaceChange::Merge {
            number,
            head,
            method,
        } => {
            return workspace_pull_request::merge(repository, number, head, method, cx)
                .await
                .map(|()| None);
        }
        WorkspaceChange::SaveFile { .. } => Err(BrowseError::internal("a file is saved above")),
    };
    // Whatever came of it, the device looks again next, and is to see what git
    // says now and not what it said before.
    repository
        .update(cx, |repository, cx| repository.rescan_and_wait(cx))
        .await;
    made.map(|()| None)
}
