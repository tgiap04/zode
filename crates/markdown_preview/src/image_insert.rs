//! Pasting, dropping and picking images: saved beside the document, then linked from it.

use std::any::Any;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use editor::MultiBufferOffset;
use editor::actions::Paste;
use gpui::{
    App, ClipboardEntry, Context, Entity, ExternalPaths, Image, InteractiveElement,
    PathPromptOptions, Window,
};
use i18n::t;
use language::Buffer;
use project::{DirectoryLister, Fs};
use util::ResultExt as _;

use crate::image_file::{file_name_for, link_to};
use crate::image_links::link_edit;
use crate::markdown_preview_view::MarkdownPreviewView;

pub(crate) enum NewImage {
    Copied(Image),
    File(PathBuf),
}

/// Where images go, settled when they are asked for: reading and writing them takes a while.
pub(crate) struct Destination {
    pub(crate) buffer: Entity<Buffer>,
    /// What the links replace, or the end of the document when no block was open.
    pub(crate) place: Option<Range<language::Anchor>>,
    pub(crate) directory: PathBuf,
    pub(crate) fs: Arc<dyn Fs>,
}

impl MarkdownPreviewView {
    /// The pane takes no file dropped onto a remote project's content, so the preview hears of it
    /// itself, to say that the image was not added.
    pub(crate) fn unclaimed_drop_actions<E: InteractiveElement + gpui::prelude::FluentBuilder>(
        &self,
        element: E,
        cx: &mut Context<Self>,
    ) -> E {
        let local = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local());
        element.when(!local, |element| {
            element.on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.take_dropped_images(paths, window, cx);
            }))
        })
    }

    /// Takes a paste before the block editor does when the clipboard holds images.
    pub(crate) fn image_paste_actions<E: InteractiveElement>(
        element: E,
        cx: &mut Context<Self>,
    ) -> E {
        element.capture_action(cx.listener(|this, _: &Paste, window, cx| {
            let images = clipboard_images(cx);
            if images.is_empty() || this.editable_source(cx).is_none() {
                return;
            }
            cx.stop_propagation();
            if let Some(destination) = this.image_destination(None, cx) {
                this.save_and_link(destination, images, window, cx);
            }
        }))
    }

    /// Takes a drop of nothing but image files. Anything else is left to the pane, which opens it.
    /// Called while the pane is being updated, so the work is put off.
    pub(crate) fn take_dropped_images(
        &self,
        dropped: &dyn Any,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(paths) = dropped.downcast_ref::<ExternalPaths>() else {
            return false;
        };
        let writable = self.accepts_images
            && self
                .active_editor
                .as_ref()
                .is_some_and(|state| !state.editor.read(cx).read_only(cx));
        if !writable || !all_images(paths.paths()) {
            return false;
        }
        let images = paths
            .paths()
            .iter()
            .cloned()
            .map(NewImage::File)
            .collect::<Vec<_>>();
        let view = self.own_handle.clone();
        window.defer(cx, move |window, cx| {
            view.update(cx, |this, cx| {
                if let Some(destination) = this.image_destination(None, cx) {
                    this.save_and_link(destination, images, window, cx);
                }
            })
            .log_err();
        });
        true
    }

    /// Asks for an image file. `line` is what a `/image` typed in the buffer takes up.
    pub(crate) fn pick_image(
        &mut self,
        line: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Refused, where it has to be, before anything is asked of the user.
        let Some(destination) = self.image_destination(line, cx) else {
            return;
        };
        let fs = destination.fs.clone();
        let Some(chosen) = self
            .workspace
            .update(cx, |workspace, cx| {
                let lister = DirectoryLister::Local(workspace.project().clone(), fs);
                let options = PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    show_hidden: false,
                    prompt: Some(t("Insert Image").into()),
                };
                workspace.prompt_for_open_path(options, lister, window, cx)
            })
            .log_err()
        else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            // A closed prompt is a choice not made.
            let Ok(Some(paths)) = chosen.await else {
                return anyhow::Ok(());
            };
            let images = paths.into_iter().map(NewImage::File).collect();
            this.update_in(cx, |this, window, cx| {
                this.save_and_link(destination, images, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    /// Where an image would go, or `None` after saying why it cannot be added.
    fn image_destination(
        &mut self,
        line: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) -> Option<Destination> {
        let (_, buffer) = self.editable_source(cx)?;
        let in_table = self
            .block_edit
            .as_ref()
            .is_some_and(|edit| edit.grid.is_some());
        if in_table {
            self.refuse(
                t("Images cannot be added inside a table. Press Escape, then add the image."),
                cx,
            );
            return None;
        }
        let project = self.workspace.upgrade()?.read(cx).project().clone();
        let project = project.read(cx);
        // The bytes are on this computer and the document is not.
        if !project.is_local() {
            self.refuse(
                t("Images cannot be added to a document in a remote project."),
                cx,
            );
            return None;
        }
        let fs = project.fs().clone();
        let directory = buffer
            .read(cx)
            .file()
            .and_then(|file| file.as_local())
            .and_then(|file| file.abs_path(cx).parent().map(Path::to_path_buf));
        let Some(directory) = directory else {
            self.refuse(
                t("Save the document first, so the image has a folder to go in."),
                cx,
            );
            return None;
        };
        let selection = line.or_else(|| self.block_selection(cx));
        // Refused before a file is written that could not be linked.
        let trial = [link_to("image.png")];
        if link_edit(&buffer.read(cx).text(), selection.clone(), &trial).is_none() {
            self.refuse(
                t(
                    "A link there would be inside code or HTML that is not closed, so no image was \
                 added.",
                ),
                cx,
            );
            return None;
        }
        let place = selection.map(|range| {
            let buffer = buffer.read(cx);
            if range.is_empty() {
                let caret = buffer.anchor_before(range.start);
                caret..caret
            } else {
                buffer.anchor_after(range.start)..buffer.anchor_before(range.end)
            }
        });
        Some(Destination {
            buffer,
            place,
            directory,
            fs,
        })
    }

    /// What is selected in the open block, in the buffer's offsets.
    fn block_selection(&self, cx: &mut Context<Self>) -> Option<Range<usize>> {
        let edit = self.block_edit.as_ref()?;
        let start = edit.source_range(cx).start;
        let selection = edit.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor
                .selections
                .newest::<MultiBufferOffset>(&snapshot)
                .range()
        });
        Some(start + selection.start.0..start + selection.end.0)
    }
}

/// The images on the clipboard, or none when it is the editor's paste to take: text copied along
/// with a picture of it, as from a spreadsheet, is meant as text.
fn clipboard_images(cx: &App) -> Vec<NewImage> {
    let Some(item) = cx.read_from_clipboard() else {
        return Vec::new();
    };
    let has_text = item
        .entries()
        .iter()
        .any(|entry| matches!(entry, ClipboardEntry::String(string) if !string.text().is_empty()));
    if has_text {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut pictures = Vec::new();
    for entry in item.into_entries() {
        match entry {
            ClipboardEntry::ExternalPaths(paths) => files.extend(paths.paths().iter().cloned()),
            ClipboardEntry::Image(image) => pictures.push(NewImage::Copied(image)),
            ClipboardEntry::String(_) => {}
        }
    }
    // A copied file keeps its name, which its picture alone would not.
    if all_images(&files) {
        files.into_iter().map(NewImage::File).collect()
    } else if files.is_empty() {
        pictures
    } else {
        Vec::new()
    }
}

fn all_images(paths: &[PathBuf]) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .all(|path| path.to_str().and_then(file_name_for).is_some())
}
