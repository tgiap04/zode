//! Reading a file of an open folder to edit it on a paired device, and saving
//! it back.
//!
//! A save goes by the version the text was read at. It goes through the
//! folder's own buffer, so an editor the file is open in shows it, and undoes
//! it, like any other edit.

use anyhow::Context as _;
use gpui::{AsyncApp, Entity};
use project::{Project, ProjectPath};
use remote_relay_protocol::{MAX_SAVED_FILE_BYTES, error_code, workspace_error};
use sha2::{Digest as _, Sha256};
use text::LineEnding;
use util::ResultExt as _;
use worktree::Worktree;

use crate::{
    file_browse::{BrowseError, FileBrowser, snapshot_path},
    workspace_changes::refused,
};

const BYTE_ORDER_MARK: char = '\u{feff}';

/// The file as it is now, and what names this content.
pub(crate) struct ReadFile {
    pub(crate) text: String,
    pub(crate) version: String,
}

/// What names `bytes` as the content of a file.
fn version_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) async fn read(
    files: &Entity<FileBrowser>,
    root: &str,
    path: &str,
    cx: &mut AsyncApp,
) -> Result<ReadFile, BrowseError> {
    let reading = files.update(cx, |files, cx| files.read(root, path.to_string(), cx));
    let bytes = reading.await?;
    let version = version_of(&bytes);
    let text = String::from_utf8(bytes)
        .map_err(|_| BrowseError::new(error_code::BINARY, "this file is not text"))?;
    // The mark is the file's, not something to edit; the buffer keeps it.
    let text = match text.strip_prefix(BYTE_ORDER_MARK) {
        Some(text) => text.to_string(),
        None => text,
    };
    Ok(ReadFile { text, version })
}

fn changed(message: &str) -> BrowseError {
    BrowseError::new(workspace_error::CHANGED, message)
}

fn normalized(text: &str) -> String {
    let mut text = text.to_string();
    LineEnding::normalize(&mut text);
    text
}

/// What a save works on: the folder, and the file as the device names it.
pub(crate) struct SavedFile<'a> {
    pub(crate) files: &'a Entity<FileBrowser>,
    pub(crate) project: &'a Entity<Project>,
    pub(crate) worktree: &'a Entity<Worktree>,
    pub(crate) root: &'a str,
    pub(crate) path: &'a str,
}

/// Saves `text` over the file, if it still is what `version` names, and gives
/// back the version it is then.
pub(crate) async fn save(
    file: SavedFile<'_>,
    version: &str,
    text: String,
    cx: &mut AsyncApp,
) -> Result<String, BrowseError> {
    if text.len() > MAX_SAVED_FILE_BYTES {
        return Err(BrowseError::new(
            error_code::TOO_LARGE,
            format!("files over {MAX_SAVED_FILE_BYTES} bytes are not saved from a device"),
        ));
    }
    if text.contains('\0') {
        return Err(BrowseError::new(
            error_code::BINARY,
            "that is not the text of a file",
        ));
    }
    let on_disk = read(file.files, file.root, file.path, cx).await?;
    if on_disk.version != version {
        return Err(changed("the file changed since it was opened"));
    }
    let relative = snapshot_path(file.path).ok_or_else(BrowseError::not_found)?;
    let project_path = ProjectPath {
        worktree_id: file.worktree.read_with(cx, |worktree, _| worktree.id()),
        path: relative.into(),
    };
    let buffer = file
        .project
        .update(cx, |project, cx| project.open_buffer(project_path, cx))
        .await
        .map_err(|error| refused(&error))?;
    let expected = normalized(&on_disk.text);
    let (is_dirty, is_read_only, is_current) = buffer.read_with(cx, |buffer, _| {
        (
            buffer.is_dirty(),
            buffer.read_only(),
            buffer.text() == expected,
        )
    });
    if is_read_only {
        return Err(BrowseError::new(
            workspace_error::REFUSED,
            "This file is read-only on the computer.",
        ));
    }
    if is_dirty {
        return Err(changed("the file has unsaved changes on the computer"));
    }
    if !is_current {
        // Open since before its last change, which the buffer has yet to hear
        // of.
        buffer
            .update(cx, |buffer, cx| buffer.reload(cx))
            .await
            .context("could not reload a file before saving it for a device")
            .log_err();
    }
    let diff = buffer
        .read_with(cx, |buffer, cx| buffer.diff(normalized(&text), cx))
        .await;
    // As late as can be, since anybody may have saved it or typed into it
    // while the above was waited for.
    if read(file.files, file.root, file.path, cx).await?.version != version {
        return Err(changed("the file changed since it was opened"));
    }
    let edited = buffer.update(cx, |buffer, cx| {
        if buffer.is_dirty() || buffer.text() != expected {
            return None;
        }
        let mut diff = diff;
        diff.line_ending = buffer.line_ending();
        // On its own in the undo history, not one with what the person at the
        // computer typed last.
        buffer.finalize_last_transaction();
        let edit = buffer.apply_diff(diff, cx);
        buffer.finalize_last_transaction();
        Some((edit, buffer.version()))
    });
    let Some((edit, edited_version)) = edited else {
        return Err(changed("the file is being edited on the computer"));
    };
    let saved = file
        .project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await;
    if let Err(error) = saved {
        // The edit is not the computer's to keep unsaved, but what somebody
        // typed there since is, and it stands on the edit.
        buffer.update(cx, |buffer, cx| {
            if let Some(edit) = edit
                && buffer.version() == edited_version
            {
                buffer.undo_transaction(edit, cx);
                buffer.forget_transaction(edit);
            }
        });
        return Err(refused(&error));
    }
    Ok(read(file.files, file.root, file.path, cx).await?.version)
}
