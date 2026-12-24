use gpui::{App, actions};
use workspace::Workspace;

mod block_editing;
#[cfg(test)]
mod block_editing_tests;
mod formatting_guard;
#[cfg(test)]
mod formatting_random_tests;
mod markdown_formatting;
pub mod markdown_preview_view;
mod markdown_toolbar;

pub use zode_actions::preview::markdown::{OpenPreview, OpenPreviewToTheSide};

actions!(
    markdown,
    [
        /// Scrolls up by one page in the markdown preview.
        #[action(deprecated_aliases = ["markdown::MovePageUp"])]
        ScrollPageUp,
        /// Scrolls down by one page in the markdown preview.
        #[action(deprecated_aliases = ["markdown::MovePageDown"])]
        ScrollPageDown,
        /// Scrolls up by approximately one visual line.
        ScrollUp,
        /// Scrolls down by approximately one visual line.
        ScrollDown,
        /// Scrolls up by one markdown element in the markdown preview
        ScrollUpByItem,
        /// Scrolls down by one markdown element in the markdown preview
        ScrollDownByItem,
        /// Scrolls to the top of the markdown preview.
        ScrollToTop,
        /// Scrolls to the bottom of the markdown preview.
        ScrollToBottom,
        /// Opens a following markdown preview that syncs with the editor.
        OpenFollowingPreview,
        /// Makes the selection in the block being edited bold, or plain again.
        ToggleBold,
        /// Makes the selection in the block being edited italic, or plain again.
        ToggleItalic,
        /// Strikes through the selection in the block being edited, or removes the strike.
        ToggleStrikethrough,
        /// Formats the selection in the block being edited as inline code, or plain again.
        ToggleInlineCode,
        /// Turns the selection in the block being edited into a link, or removes the link.
        InsertLink,
        /// Closes the block being edited in the preview and renders it again.
        FinishEditingBlock
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        markdown_preview_view::MarkdownPreviewView::register(workspace, window, cx);
    })
    .detach();
}
