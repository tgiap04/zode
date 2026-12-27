//! The diffs of a pull request's changed files, read when a file is opened,
//! and which files are marked as viewed.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use github::{
    GithubError, PatchError, PatchLine, PatchLineKind, PullRequestFile, ViewedState, parse_patch,
};
use gpui::{Context, SharedString, Task};

use super::PullRequestDetailView;
use crate::github_view_session::session_ended_message;
use crate::pull_requests::pr_labels::short_oid;
use crate::untrusted_text::reveal_hidden_characters;
use i18n::{mark, tr};

/// A tab is a control character, which would otherwise show as a marker.
const TAB: &str = "    ";

/// GitHub lists at most 3,000 files of a pull request, 100 a page.
const MAX_FILE_PAGES: usize = 30;

pub(crate) struct DiffRow {
    pub kind: PatchLineKind,
    pub old_line: Option<u64>,
    pub new_line: Option<u64>,
    pub hunk: usize,
    /// Ready to draw: hidden characters shown.
    pub text: SharedString,
}

impl From<PatchLine> for DiffRow {
    fn from(line: PatchLine) -> Self {
        let text = line.text.replace('\t', TAB);
        Self {
            kind: line.kind,
            old_line: line.old_line,
            new_line: line.new_line,
            hunk: line.hunk,
            text: reveal_hidden_characters(&text).into_owned().into(),
        }
    }
}

pub(crate) enum DiffContent {
    Rows(Rc<[DiffRow]>),
    TooLong,
    Unreadable,
    /// GitHub left the diff out although lines changed.
    LeftOut,
    /// Binary, or only renamed or given another mode.
    NoText,
}

pub(crate) struct FileDiff {
    pub previous_path: Option<String>,
    pub content: DiffContent,
}

impl From<PullRequestFile> for FileDiff {
    fn from(file: PullRequestFile) -> Self {
        let content = match &file.patch {
            Some(patch) => match parse_patch(patch) {
                Ok(lines) => DiffContent::Rows(lines.into_iter().map(DiffRow::from).collect()),
                Err(PatchError::TooLong) => DiffContent::TooLong,
                Err(PatchError::Unreadable) => DiffContent::Unreadable,
            },
            None if file.changes > 0 => DiffContent::LeftOut,
            None => DiffContent::NoText,
        };
        Self {
            previous_path: file.previous_path,
            content,
        }
    }
}

#[derive(Default)]
pub(crate) struct FileDiffs {
    /// The files whose diffs are unfolded, kept across reloads.
    pub open: HashSet<String>,
    /// The commit `loaded` shows.
    pub head: Option<String>,
    /// The branch `loaded` compares it with.
    base: Option<String>,
    pub loaded: HashMap<String, FileDiff>,
    next_cursor: Option<String>,
    /// Every page was read.
    pub exhausted: bool,
    pub error: Option<String>,
    /// What GitHub's pull request has become when it is not what this tab
    /// shows: the files it lists now are not the ones of the shown commit.
    pub moved: Option<String>,
    task: Option<Task<()>>,
    /// Files being marked or unmarked as viewed.
    pub marking: HashMap<String, Task<()>>,
    pub mark_errors: HashMap<String, String>,
}

impl FileDiffs {
    pub(crate) fn is_loading(&self) -> bool {
        self.task.is_some()
    }

    fn wanted(&self) -> Vec<String> {
        self.open
            .iter()
            .filter(|path| !self.loaded.contains_key(*path))
            .cloned()
            .collect()
    }
}

impl PullRequestDetailView {
    /// Opens a file's diff, reading it the first time, or folds it again.
    pub fn toggle_file_diff(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.file_diffs.open.remove(path) {
            self.file_diffs.open.insert(path.to_string());
            self.file_diffs.error = None;
            self.load_file_diffs(cx);
        }
        cx.notify();
    }

    /// Drops the diffs when the pull request's head or the branch it goes into
    /// is another one now, and reads the open ones again.
    pub(super) fn sync_file_diffs(&mut self, cx: &mut Context<Self>) {
        let head = self.shown_head();
        let base = self.shown_base();
        let diffs = &mut self.file_diffs;
        if diffs.head != head || diffs.base != base {
            diffs.head = head;
            diffs.base = base;
            diffs.loaded.clear();
            diffs.next_cursor = None;
            diffs.exhausted = false;
            diffs.task = None;
        }
        diffs.error = None;
        diffs.moved = None;
        self.load_file_diffs(cx);
    }

    /// The head commit of the pull request as this tab shows it.
    pub(crate) fn shown_head(&self) -> Option<String> {
        self.details
            .as_ref()
            .map(|details| details.pull_request.head_ref_oid.clone())
            .filter(|head| !head.is_empty())
    }

    fn shown_base(&self) -> Option<String> {
        self.details
            .as_ref()
            .map(|details| details.pull_request.base_ref_name.clone())
    }

    /// Reads pages of the file list until every open file is found, then the
    /// head and base again: GitHub does not say what a page was made from, so
    /// pages are kept only when both are still the shown ones.
    fn load_file_diffs(&mut self, cx: &mut Context<Self>) {
        let diffs = &self.file_diffs;
        let mut wanted = diffs.wanted();
        if diffs.task.is_some()
            || diffs.exhausted
            || diffs.error.is_some()
            || diffs.moved.is_some()
            || wanted.is_empty()
        {
            return;
        }
        let Some(head) = self.shown_head() else {
            return;
        };
        let base = self.shown_base();
        self.file_diffs.head = Some(head.clone());
        self.file_diffs.base = base.clone();
        let mut cursor = self.file_diffs.next_cursor.clone();
        let backend = self.backend.clone();
        let key = self.key.clone();
        self.file_diffs.task = Some(cx.spawn(async move |this, cx| {
            let read = async {
                let mut files = Vec::new();
                for _ in 0..MAX_FILE_PAGES {
                    let page = backend
                        .pull_request_files(&key.repository, key.number, cursor.take())
                        .await?;
                    wanted.retain(|path| page.items.iter().all(|file| file.path != *path));
                    files.extend(page.items);
                    cursor = page.next_cursor;
                    if wanted.is_empty() || cursor.is_none() {
                        break;
                    }
                }
                // Still a cursor with every file wanted unfound: there is no
                // more to read for them.
                if !wanted.is_empty() {
                    cursor = None;
                }
                let now = backend.pull_request(&key.repository, key.number).await?;
                Ok::<_, GithubError>((files, cursor, now))
            }
            .await;
            this.update(cx, |this, cx| {
                this.file_diffs.task = None;
                match read {
                    Ok((_, _, now)) if now.head_ref_oid != head => {
                        this.file_diffs.moved = Some(tr!(
                            "its head is now {head_ref_oid}",
                            head_ref_oid = short_oid(&now.head_ref_oid)
                        ));
                    }
                    Ok((_, _, now)) if Some(&now.base_ref_name) != base.as_ref() => {
                        this.file_diffs.moved = Some(tr!(
                            "it goes into {base_ref_name} now",
                            base_ref_name = reveal_hidden_characters(&now.base_ref_name)
                        ));
                    }
                    Ok((files, cursor, _)) => {
                        let diffs = &mut this.file_diffs;
                        diffs.exhausted = cursor.is_none();
                        diffs.next_cursor = cursor;
                        diffs.loaded.extend(
                            files
                                .into_iter()
                                .map(|file| (file.path.clone(), FileDiff::from(file))),
                        );
                        // A file opened while this read was out.
                        this.load_file_diffs(cx);
                    }
                    Err(error) => {
                        this.note_error(&error, cx);
                        this.file_diffs.error =
                            Some(tr!("Could not read the diff: {error}", error));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Marks a file as viewed on GitHub, or takes that back. The box changes
    /// once GitHub has answered.
    pub fn set_file_viewed(&mut self, path: &str, viewed: bool, cx: &mut Context<Self>) {
        let session_ended = self.session_ended(cx);
        let Some(details) = &self.details else {
            return;
        };
        if self.file_diffs.marking.contains_key(path) {
            return;
        }
        if session_ended {
            self.file_diffs.mark_errors.insert(
                path.to_string(),
                session_ended_message(mark("pull request")),
            );
            cx.notify();
            return;
        }
        self.file_diffs.mark_errors.remove(path);
        let answer =
            self.backend
                .set_file_viewed(details.pull_request.id.clone(), path.to_string(), viewed);
        let path = path.to_string();
        let task = cx.spawn({
            let path = path.clone();
            async move |this, cx| {
                let answer = answer.await;
                this.update(cx, |this, cx| {
                    this.file_diffs.marking.remove(&path);
                    match answer {
                        Ok(()) => this.file_marked(&path, viewed, cx),
                        Err(error) => {
                            this.note_error(&error, cx);
                            this.file_diffs
                                .mark_errors
                                .insert(path, tr!("Could not mark the file: {error}", error));
                        }
                    }
                    cx.notify();
                })
                .ok();
            }
        });
        self.file_diffs.marking.insert(path, task);
        cx.notify();
    }

    fn file_marked(&mut self, path: &str, viewed: bool, cx: &mut Context<Self>) {
        if let Some(file) = self
            .details
            .as_mut()
            .and_then(|details| details.files.iter_mut().find(|file| file.path == path))
        {
            file.viewed = if viewed {
                ViewedState::Viewed
            } else {
                ViewedState::Unviewed
            };
        }
        if viewed {
            self.file_diffs.open.remove(path);
        }
        // A read that is still out may have begun before the change.
        if self.is_reloading() {
            self.reload_details(cx);
        }
    }
}
