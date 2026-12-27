//! Saving the images that were asked for, and writing the links to them.

use std::ops::Range;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, ensure};
use editor::{Editor, MultiBufferOffset};
use gpui::{AppContext as _, Context, Window};
use i18n::tr;
use project::Fs;
use util::ResultExt as _;
use workspace::Toast;
use workspace::notifications::NotificationId;

use crate::block_editing::{block_range_for_source_index, edit_as_one_step};
use crate::image_file::{
    MAX_IMAGE_BYTES, clipboard_file, file_name_for, link_to, read_at_most, save_new_file,
};
use crate::image_insert::{Destination, NewImage};
use crate::markdown_formatting::set_off;
use crate::markdown_preview_view::MarkdownPreviewView;
use crate::slash_commands::is_in_code;

struct ImageNotice;

impl MarkdownPreviewView {
    pub(crate) fn save_and_link(
        &mut self,
        destination: Destination,
        images: Vec<NewImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fs = destination.fs.clone();
        let directory = destination.directory.clone();
        let saving = cx.background_spawn(async move {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis());
            let mut names = Vec::new();
            let mut failure = None;
            for image in images {
                match save_image(image, fs.as_ref(), &directory, now).await {
                    Ok(name) => names.push(name),
                    Err(error) => {
                        failure = Some(tr!(
                            "Could not add the image: {error}",
                            error = format!("{:#}", error)
                        ))
                    }
                }
            }
            (names, failure)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (names, failure) = saving.await;
            this.update_in(cx, |this, window, cx| {
                if !names.is_empty() {
                    this.link_images(destination, &names, window, cx);
                }
                if let Some(failure) = failure {
                    this.refuse(&failure, cx);
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Writes the links, as one step to undo.
    fn link_images(
        &mut self,
        destination: Destination,
        names: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, buffer)) = self
            .editable_source(cx)
            .filter(|(_, buffer)| *buffer == destination.buffer)
        else {
            let saved = names.join(", ");
            self.refuse(
                &tr!(
                    "Saved {saved}, but its document is no longer open here to link it.",
                    saved
                ),
                cx,
            );
            return;
        };
        let links = names.iter().map(|name| link_to(name)).collect::<Vec<_>>();
        let snapshot = buffer.read(cx);
        let place = destination.place.map(|place| {
            let start = snapshot.offset_for_anchor(&place.start);
            start..snapshot.offset_for_anchor(&place.end).max(start)
        });
        let Some((range, inserted, caret)) = link_edit(&snapshot.text(), place, &links) else {
            let saved = names.join(", ");
            self.refuse(
                &tr!(
                    "Saved {saved}, but a link to it would be inside code or HTML.",
                    saved
                ),
                cx,
            );
            return;
        };
        edit_as_one_step(&buffer, range, &inserted, cx);
        Self::select_source_index(&source, caret, window, cx);
        self.update_markdown_from_active_editor(false, true, window, cx);
        self.put_block_caret(caret, window, cx);
    }

    fn put_block_caret(&self, caret: usize, window: &mut Window, cx: &mut Context<Self>) {
        // A table's editor holds one cell, where an offset of the block means nothing.
        let Some(edit) = self.block_edit.as_ref().filter(|edit| edit.grid.is_none()) else {
            return;
        };
        let block = edit.source_range(cx);
        if !(block.start..=block.end).contains(&caret) {
            return;
        }
        let caret = MultiBufferOffset(caret - block.start);
        edit.editor.update(cx, |editor: &mut Editor, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([caret..caret])
            });
        });
    }

    pub(crate) fn refuse(&mut self, message: &str, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.image_notice = Some(message.to_string().into());
        }
        let message = message.to_string();
        self.workspace
            .update(cx, |workspace, cx| {
                let toast = Toast::new(NotificationId::unique::<ImageNotice>(), message);
                workspace.show_toast(toast, cx);
            })
            .log_err();
    }
}

/// Saves one image in `directory` and returns the name of its file.
pub(crate) async fn save_image(
    image: NewImage,
    fs: &dyn Fs,
    directory: &Path,
    now: u128,
) -> Result<String> {
    let too_large = |name: &str| tr!("{name} is larger than 18 MB", name);
    let (name, bytes) = match image {
        NewImage::File(path) => {
            let name = path
                .to_str()
                .and_then(file_name_for)
                .with_context(|| format!("{} is not an image", path.display()))?;
            let metadata = fs
                .metadata(&path)
                .await?
                .with_context(|| format!("{name} is not there"))?;
            // A pipe or a device reports no length, and reading one may never end.
            ensure!(metadata.is_regular_file, "{name} is not a regular file");
            // Before it is read, so that a huge file is never loaded.
            ensure!(metadata.len <= MAX_IMAGE_BYTES, too_large(&name));
            // Bounded all the same: the file may have grown, or its length may not say.
            let bytes = read_at_most(fs.open_sync(&path).await?, MAX_IMAGE_BYTES)?;
            (name, bytes)
        }
        NewImage::Copied(image) => {
            let (bytes, extension) = clipboard_file(image)?;
            (format!("zode-paste-{now}.{extension}"), bytes)
        }
    };
    ensure!(bytes.len() as u64 <= MAX_IMAGE_BYTES, too_large(&name));
    save_new_file(fs, directory, &name, &bytes).await
}

/// What linking `links` writes into `text`: the stretch replaced, what goes there, and where the
/// cursor ends up. `place` is the selection of the open block, or `None` for the end of the page.
/// `None` where the link would still be read as code or HTML, as after a fence that is not closed.
pub(crate) fn link_edit(
    text: &str,
    place: Option<Range<usize>>,
    links: &[String],
) -> Option<(Range<usize>, String, usize)> {
    let own_blocks = |offset: usize| {
        let joined = links.join("\n\n");
        let (inserted, start) = set_off(text, offset, &joined);
        (offset..offset, inserted, start, start + joined.len())
    };
    let (range, inserted, link, caret) = match place {
        None => own_blocks(text.len()),
        Some(place) => match code_block_end(text, place.start) {
            // A link written into code would only be more code.
            Some(block_end) => own_blocks(block_end),
            None => {
                let joined = links.join(" ");
                let caret = place.start + joined.len();
                (place.clone(), joined, place.start, caret)
            }
        },
    };
    let written = [text.get(..range.start)?, &inserted, text.get(range.end..)?].concat();
    code_block_end(&written, link)
        .is_none()
        .then_some((range, inserted, caret))
}

/// The end of the block of code or HTML that `offset` is inside, if it is inside one.
fn code_block_end(text: &str, offset: usize) -> Option<usize> {
    let block = block_range_for_source_index(text, offset)?;
    let inside = offset.checked_sub(block.start)?;
    is_in_code(text.get(block.clone())?, inside).then_some(block.end)
}
