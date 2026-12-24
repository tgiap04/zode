//! What the keys do at the edges of the open block: go to the block next door, join with it, or
//! start a new one. The buffer stays the only document, so only joining and starting edit it.

use std::ops::Range;
use std::rc::Rc;

use editor::{
    Editor,
    actions::{Backspace, MoveLeft, MoveRight, Newline},
};
use gpui::{Context, Entity, InteractiveElement, Window};
use language::Buffer;
use markdown::Markdown;
use zode_actions::editor::{MoveDown, MoveUp};

use crate::block_edges::{
    block_above, block_below, can_join, last_line_start, length_when_left, offset_at_column,
};
use crate::block_editing::{block_range_for_source_index, edit_as_one_step};
use crate::markdown_preview_view::MarkdownPreviewView;
use crate::table_shown::ShownTable;

/// The page as it was, kept up while the one around the next block is still being parsed.
#[derive(Clone)]
pub(crate) struct Leaving {
    pub(crate) editor: Entity<Editor>,
    pub(crate) before: Entity<Markdown>,
    pub(crate) after: Entity<Markdown>,
    /// Drawn in place of the editor when the block is a table.
    pub(crate) table: Option<Rc<ShownTable>>,
}

#[derive(Clone, Copy)]
pub(crate) enum EdgeKey {
    Up,
    Down,
    Left,
    Right,
    Backspace,
    Enter,
}

pub(crate) struct Caret {
    pub(crate) offset: usize,
    /// The text of the editor the cursor is in.
    pub(crate) block: String,
    pub(crate) on_first_row: bool,
    pub(crate) on_last_row: bool,
}

/// The cursor, when there is just the one and no menu has a use for the key.
pub(crate) fn lone_caret(editor: &mut Editor, cx: &mut Context<Editor>) -> Option<Caret> {
    if editor.context_menu_visible() || editor.selections.count() != 1 {
        return None;
    }
    let snapshot = editor.display_snapshot(cx);
    let selection = editor
        .selections
        .newest::<editor::MultiBufferOffset>(&snapshot);
    if !selection.is_empty() {
        return None;
    }
    let row = editor.selections.newest_display(&snapshot).head().row();
    Some(Caret {
        offset: selection.head().0,
        block: editor.text(cx),
        on_first_row: row.0 == 0,
        on_last_row: row == snapshot.max_point().row(),
    })
}

impl MarkdownPreviewView {
    /// Takes the keys that reach an edge of the open block before its editor does.
    pub(crate) fn block_handoff_actions<E: InteractiveElement>(
        element: E,
        cx: &mut Context<Self>,
    ) -> E {
        element
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.press_at_block_edge(EdgeKey::Up, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.press_at_block_edge(EdgeKey::Down, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                this.press_at_block_edge(EdgeKey::Left, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                this.press_at_block_edge(EdgeKey::Right, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &Backspace, window, cx| {
                this.press_at_block_edge(EdgeKey::Backspace, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &Newline, window, cx| {
                this.press_at_block_edge(EdgeKey::Enter, window, cx)
            }))
    }

    /// Stops the key when it was one for the page; it is the block editor's otherwise.
    fn press_at_block_edge(&mut self, key: EdgeKey, window: &mut Window, cx: &mut Context<Self>) {
        let in_table = self
            .block_edit
            .as_ref()
            .is_some_and(|edit| edit.grid.is_some());
        let taken = if in_table {
            self.press_in_table(key, window, cx)
        } else {
            self.cross_block_edge(key, window, cx)
        };
        if taken.is_some() {
            cx.stop_propagation();
        }
    }

    fn cross_block_edge(
        &mut self,
        key: EdgeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let edit = self.block_edit.as_ref()?;
        let range = edit.source_range(cx);
        let caret = edit.editor.update(cx, lone_caret)?;
        let (_, buffer) = self.editable_source(cx)?;
        let document = buffer.read(cx).text();
        let column = caret
            .block
            .get(last_line_start(caret.block.get(..caret.offset)?)..caret.offset)?
            .chars()
            .count();
        let at_start = caret.offset == 0;
        let at_end = caret.offset == caret.block.len();
        match key {
            EdgeKey::Up if caret.on_first_row => self.leave_block(key, column, window, cx),
            EdgeKey::Down if caret.on_last_row => self.leave_block(key, column, window, cx),
            EdgeKey::Left if at_start => self.leave_block(key, column, window, cx),
            EdgeKey::Right if at_end => self.leave_block(key, column, window, cx),
            EdgeKey::Backspace if at_start => {
                self.join_block_above(buffer, &document, range, window, cx)
            }
            EdgeKey::Enter if at_end => {
                self.start_block_below(buffer, &document, range, window, cx)
            }
            _ => None,
        }
    }

    /// Goes to the block next door in the direction of `key`, `column` characters into the line
    /// it lands on when going up or down.
    pub(crate) fn leave_block(
        &mut self,
        key: EdgeKey,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let range = self.block_edit.as_ref()?.source_range(cx);
        let (_, buffer) = self.editable_source(cx)?;
        let document = buffer.read(cx).text();
        let (block, offset) = match key {
            EdgeKey::Up => {
                let block = block_above(&document, &range)?;
                let text = document.get(block.clone())?;
                let offset = offset_at_column(text, last_line_start(text), column);
                (block, offset)
            }
            EdgeKey::Down => {
                let block = block_below(&document, &range)?;
                let offset = offset_at_column(document.get(block.clone())?, 0, column);
                (block, offset)
            }
            EdgeKey::Left => {
                let block = block_above(&document, &range)?;
                let length = block.len();
                (block, length)
            }
            EdgeKey::Right => (block_below(&document, &range)?, 0),
            EdgeKey::Backspace | EdgeKey::Enter => return None,
        };
        self.move_to_block(block, offset, window, cx);
        Some(())
    }

    /// What Enter at the end of a table does: the new block its last row hands over to.
    pub(crate) fn start_block_after_table(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let range = self.block_edit.as_ref()?.source_range(cx);
        let (_, buffer) = self.editable_source(cx)?;
        let document = buffer.read(cx).text();
        self.start_block_below(buffer, &document, range, window, cx)
    }

    /// Opens the block at `range` with the cursor `offset` bytes into it.
    fn move_to_block(
        &mut self,
        range: Range<usize>,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, buffer)) = self.editable_source(cx) else {
            return;
        };
        Self::select_source_index(&source, range.start + offset, window, cx);
        self.open_block(&source, buffer, range, offset..offset, window, cx);
        if let Some(edit) = &mut self.block_edit {
            edit.reveal_cursor = true;
        }
    }

    /// Takes an empty block away, or puts a paragraph onto the end of the block above. Where that
    /// would break the markup the cursor only moves up.
    fn join_block_above(
        &mut self,
        buffer: Entity<Buffer>,
        document: &str,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let above = block_above(document, &range)?;
        let current = document.get(range.clone())?;
        let length = above.len();
        let removed = if current.is_empty() {
            above.end..range.end
        } else if can_join(document.get(above.clone())?, current) {
            above.end..range.start
        } else {
            self.move_to_block(above, length, window, cx);
            return Some(());
        };
        edit_as_one_step(&buffer, removed, "", cx);
        self.update_markdown_from_active_editor(false, false, window, cx);
        let joined = block_range_for_source_index(&buffer.read(cx).text(), above.start)?;
        self.move_to_block(joined, length, window, cx);
        Some(())
    }

    fn start_block_below(
        &mut self,
        buffer: Entity<Buffer>,
        document: &str,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let kept = length_when_left(document.get(range.clone())?)?;
        let replaced = range.start + kept..range.end;
        let rest = document.get(range.end..)?;
        // The new block needs a blank line on both sides to be read on its own.
        let separator = if rest.is_empty() || rest == "\n" || rest.starts_with("\n\n") {
            "\n\n"
        } else if rest.starts_with('\n') {
            "\n\n\n"
        } else {
            "\n\n\n\n"
        };
        let block = replaced.start + "\n\n".len();
        let inserted = edit_as_one_step(&buffer, replaced, separator, cx);
        self.update_markdown_from_active_editor(false, false, window, cx);
        self.move_to_block(block..block, 0, window, cx);
        if let Some(edit) = &mut self.block_edit {
            // Empty because the user asked for it, so it is not closed for being empty.
            edit.emptied_by_hand = true;
            edit.inserted = inserted;
        }
        Some(())
    }
}
