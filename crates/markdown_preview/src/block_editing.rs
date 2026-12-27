use std::ops::Range;
use std::sync::Arc;

use editor::{
    Editor, EditorEvent, EditorMode, MultiBuffer, MultiBufferOffset, PathKey, SizingBehavior,
    ToOffset as _,
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, Focusable as _,
    InteractiveElement, MouseDownEvent, Pixels, Point, SharedString, Subscription, Window, point,
};
use i18n::t;
use language::{
    Buffer, BufferEvent, BufferSnapshot, LanguageRegistry, TransactionId,
    language_settings::SoftWrap,
};
use markdown::{
    Markdown, MarkdownOptions, find_front_matter, mask_front_matter, parser::PARSE_OPTIONS,
};
use pulldown_cmark::{Event, Parser, Tag};
use ui::{ContextMenu, prelude::*, right_click_menu};
use workspace::notifications::DetachAndPromptErr as _;
use workspace::{Pane, Save, SaveIntent, Workspace};

use crate::block_handoff::Leaving;
use crate::markdown_formatting::{
    BlockTemplate, Command, LinePrefix, Surroundings, format, insert_block,
};
use crate::markdown_preview_view::{MarkdownPreviewView, Piece};
use crate::markdown_toolbar::ToolbarCommand;
use crate::markup_hiding::refresh_hidden_markup;
use crate::slash_menu::SlashMenu;
use crate::table_grid::TableGrid;
use crate::table_model::{CellPosition, Table};
use crate::{
    FinishEditingBlock, InsertLink, ToggleBold, ToggleInlineCode, ToggleItalic, ToggleStrikethrough,
};

/// The text of `markdown` from its last block on. All of it while it is still being parsed: which
/// blocks it holds is not known yet.
fn last_block(markdown: &Markdown) -> &str {
    let source = markdown.source();
    let parsed = markdown.parsed_markdown();
    let start = match parsed.root_block_starts().last() {
        Some(start) if parsed.source() == source => *start,
        _ => 0,
    };
    // The indentation of a block is not in its range.
    let line_start = source
        .get(..start)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |line_break| line_break + 1);
    source.get(line_start..).unwrap_or(source)
}

/// The text of `markdown` up to its second block, or all of it while it is still being parsed.
fn first_block(markdown: &Markdown) -> &str {
    let source = markdown.source();
    let parsed = markdown.parsed_markdown();
    let end = match parsed.root_block_starts().get(1) {
        Some(end) if parsed.source() == source => *end,
        _ => source.len(),
    };
    source.get(..end).unwrap_or(source)
}

/// One block's source open in an editor, between the renderings of what comes before and after it.
pub(crate) struct BlockEdit {
    pub(crate) editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    range: Range<language::Anchor>,
    pub(crate) before: Entity<Markdown>,
    pub(crate) after: Entity<Markdown>,
    /// What the buffer changed since `before` and `after` were last known to match it.
    changes: language::Subscription<usize>,
    /// Set once both pieces are parsed. Until then the whole document stays up, so that the page
    /// never collapses under the scroll position.
    shown: bool,
    /// The page to keep up until then, when this block was reached from another one.
    leaving: Option<Leaving>,
    pub(crate) reveal_cursor: bool,
    /// The transaction that put this block in the document, for a block made for the user.
    pub(crate) inserted: Option<TransactionId>,
    /// Whether the block is empty because the user wants it so.
    pub(crate) emptied_by_hand: bool,
    pub(crate) slash_menu: Option<SlashMenu>,
    /// Set while the block is a table, where `editor` is the one over the cell being edited.
    pub(crate) grid: Option<TableGrid>,
    /// How many times `before` and `after` were rebuilt, which typing must not do.
    #[cfg(test)]
    pub(crate) piece_updates: usize,
    _subscriptions: Vec<Subscription>,
}

/// Where the pointer went down on rendered text, and in which text.
pub(crate) struct ClickedSource {
    index: usize,
    text: BufferSnapshot,
}

impl BlockEdit {
    /// Where the block is in the buffer now.
    pub(crate) fn source_range(&self, cx: &App) -> Range<usize> {
        let snapshot = self.buffer.read(cx).snapshot();
        snapshot.offset_for_anchor(&self.range.start)..snapshot.offset_for_anchor(&self.range.end)
    }

    pub(crate) fn buffer_snapshot(&self, cx: &App) -> BufferSnapshot {
        self.buffer.read(cx).snapshot()
    }

    fn is_empty(&self, cx: &App) -> bool {
        self.source_range(cx).is_empty()
    }

    /// Whether everything the buffer changed since the last call lies in the block, at `range` now.
    fn changed_only_inside(&self, range: &Range<usize>, cx: &App) -> bool {
        let changes = self.changes.consume();
        // A deletion running into the block leaves its mark inside it; the lengths give it away.
        range.start == self.before.read(cx).source().len()
            && self.buffer.read(cx).len() - range.end == self.after.read(cx).source().len()
            && changes
                .edits()
                .iter()
                .all(|change| range.start <= change.new.start && change.new.end <= range.end)
    }
}

impl MarkdownPreviewView {
    /// The handlers of the actions that act on the open block.
    pub(crate) fn block_editing_actions<E: InteractiveElement>(
        element: E,
        cx: &mut Context<Self>,
    ) -> E {
        Self::image_paste_actions(element, cx)
            .on_action(cx.listener(|this, _: &ToggleBold, window, cx| {
                ToolbarCommand::Bold.run(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleItalic, window, cx| {
                ToolbarCommand::Italic.run(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleStrikethrough, window, cx| {
                ToolbarCommand::Strikethrough.run(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleInlineCode, window, cx| {
                ToolbarCommand::InlineCode.run(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertLink, window, cx| {
                ToolbarCommand::Link.run(this, window, cx)
            }))
            .on_action(cx.listener(Self::finish_editing_block))
            .on_action(cx.listener(Self::save_source))
            // Reached with no block open; an open one takes these itself.
            .on_action(cx.listener(|this, _: &editor::actions::Undo, window, cx| {
                this.undo_or_redo_in_buffer(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &editor::actions::Redo, window, cx| {
                this.undo_or_redo_in_buffer(true, window, cx)
            }))
    }

    /// A rendering of part of the document. Only the part it opens with can hold front matter.
    pub(crate) fn new_markdown(
        &self,
        source: SharedString,
        opens_document: bool,
        cx: &mut Context<Self>,
    ) -> Entity<Markdown> {
        let language_registry = self.language_registry.clone();
        cx.new(|cx| {
            let markdown = preview_markdown(source, language_registry, cx);
            if opens_document {
                markdown.with_front_matter(cx)
            } else {
                markdown
            }
        })
    }

    pub(crate) fn close_block_when_left(
        &mut self,
        workspace: &Entity<Workspace>,
        event: &workspace::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, workspace::Event::ActiveItemChanged) {
            return;
        }
        let left = workspace
            .read(cx)
            .active_item(cx)
            .is_some_and(|item| item.item_id() != cx.entity_id());
        let source_gone = self
            .active_editor
            .as_ref()
            .is_some_and(|state| !self.may_write_to(&state.editor, cx));
        if left || source_gone {
            self.close_block(window, cx);
        }
        // The toolbar is only there while the source may be written to.
        cx.notify();
    }

    /// A rendered stretch of the document, with its context menu.
    pub(crate) fn render_piece(
        &self,
        markdown: Entity<Markdown>,
        piece: Piece,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let markdown_element = self.render_markdown_element(markdown.clone(), piece, window, cx);
        let (menu_id, container_id) = match piece {
            Piece::Whole => ("markdown-preview-context-menu", "markdown-preview-whole"),
            Piece::Before => ("markdown-preview-before-menu", "markdown-preview-before"),
            Piece::After => ("markdown-preview-after-menu", "markdown-preview-after"),
        };
        let menu_markdown = markdown.clone();
        let article = right_click_menu(menu_id)
            .trigger(move |_, _, _| markdown_element)
            .menu(move |window, cx| {
                let focus = window.focused(cx);
                let context_menu_link = menu_markdown.read(cx).context_menu_link().cloned();
                ContextMenu::build(window, cx, move |menu, _, _cx| {
                    menu.when_some(focus, |menu, focus| menu.context(focus))
                        .when_some(context_menu_link, |menu, url| {
                            menu.entry(t("Copy Link"), None, move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.to_string()));
                            })
                        })
                })
            });
        div()
            .id(container_id)
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
                if event.click_count == 1 {
                    this.clicked_source = None;
                }
            }))
            .on_click(cx.listener(move |this, event, window, cx| {
                this.rendered_text_clicked(&markdown, event, window, cx)
            }))
            .child(article)
            .into_any_element()
    }

    /// Whether something would still ask before dropping what gets written to `editor`: its own
    /// tab does, and so does a preview holding that tab. Reads the workspace, so it is not for
    /// `Item` methods, which run while the workspace is being updated.
    fn may_write_to(&self, editor: &Entity<Editor>, cx: &App) -> bool {
        self.replaces_editor
            || self
                .workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).pane_for(editor).is_some())
    }

    /// The editor behind the preview and its buffer, when the preview may write to them.
    pub(crate) fn editable_source(&self, cx: &App) -> Option<(Entity<Editor>, Entity<Buffer>)> {
        let editor = &self.active_editor.as_ref()?.editor;
        if !self.may_write_to(editor, cx) {
            return None;
        }
        let source = editor.read(cx);
        if source.read_only(cx) {
            return None;
        }
        let buffer = source.buffer().read(cx).as_singleton()?;
        Some((editor.clone(), buffer))
    }

    /// Opens the block holding `source_index`, with the cursor there.
    pub(crate) fn open_block_at(
        &mut self,
        source_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, buffer)) = self.editable_source(cx) else {
            return;
        };
        let text = buffer.read(cx).text();
        let Some(range) = block_range_for_source_index(&text, source_index) else {
            return;
        };
        let cursor = text.floor_char_boundary(source_index.clamp(range.start, range.end));
        let cursor = cursor - range.start;
        self.open_block(&source, buffer, range, cursor..cursor, window, cx);
    }

    pub(crate) fn open_block(
        &mut self,
        source: &Entity<Editor>,
        buffer: Entity<Buffer>,
        range: Range<usize>,
        selection: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = buffer.read(cx).snapshot();
        let changes = buffer.update(cx, |buffer, _| buffer.subscribe());
        let Some((text_before, text_after)) = text_around(&snapshot.text(), &range) else {
            return;
        };
        let source_text = snapshot.text_for_range(range.clone()).collect::<String>();
        let table = Table::parse(&source_text);
        let too_large = table.as_ref().is_some_and(|table| !table.fits_the_grid());
        let (editor, grid) = match table.filter(|_| !too_large) {
            Some(table) => {
                let (editor, grid) = self.new_table_grid(table, selection, window, cx);
                (editor, Some(grid))
            }
            None => {
                let editor =
                    new_source_editor(source, &buffer, &snapshot, &range, selection, window, cx);
                (editor, None)
            }
        };

        // A block that never got on screen leaves the page that was up in its place.
        let leaving = self.block_edit.take().and_then(|edit| {
            if edit.shown {
                Some(Leaving {
                    editor: edit.editor,
                    before: edit.before,
                    after: edit.after,
                    table: edit.grid.map(|grid| grid.shown),
                })
            } else {
                edit.leaving
            }
        });
        let before = self.new_markdown(text_before, true, cx);
        let after = self.new_markdown(text_after, false, cx);
        let mut subscriptions = vec![
            cx.subscribe_in(&buffer, window, Self::block_buffer_changed),
            cx.observe(&before, |_, _, cx| cx.notify()),
            cx.observe(&after, |_, _, cx| cx.notify()),
        ];

        // A grid keeps the subscription to the editor of its cell itself.
        if grid.is_none() {
            subscriptions.push(cx.subscribe_in(
                &editor,
                window,
                |this, editor, event: &EditorEvent, window, cx| {
                    if matches!(
                        event,
                        EditorEvent::SelectionsChanged { .. }
                            | EditorEvent::BufferEdited
                            | EditorEvent::Edited { .. }
                    ) {
                        editor.update(cx, |editor, cx| refresh_hidden_markup(editor, window, cx));
                    }
                    this.update_slash_menu(editor, event, cx);
                    let Some(edit) = &mut this.block_edit else {
                        return;
                    };
                    match event {
                        // Typing and moving both move the cursor; an edit from elsewhere must
                        // not drag the page back to it.
                        EditorEvent::SelectionsChanged { local: true } => {
                            edit.reveal_cursor = true;
                            cx.notify();
                        }
                        // Only the block editor's own edits raise this one.
                        EditorEvent::Edited { .. } => edit.emptied_by_hand = edit.is_empty(cx),
                        _ => {}
                    }
                },
            ));
        }

        if leaving.is_some() && self.focus_handle.contains_focused(window, cx) {
            // Keys pressed before the page is ready already belong to this block.
            window.focus(&editor.focus_handle(cx), cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
        self.block_edit = Some(BlockEdit {
            editor,
            range: snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end),
            buffer,
            before,
            after,
            changes,
            shown: false,
            leaving,
            reveal_cursor: false,
            inserted: None,
            emptied_by_hand: false,
            slash_menu: None,
            grid,
            #[cfg(test)]
            piece_updates: 0,
            _subscriptions: subscriptions,
        });
        self.anchor_cell(cx);
        if too_large {
            self.refuse(
                t(
                    "This table is too large to edit as a grid (over 2,000 cells or 64 KB), \
                 so it is open as Markdown.",
                ),
                cx,
            );
        }
        cx.notify();
    }

    /// Goes back to the fully rendered document. The edits are in the buffer already.
    pub(crate) fn close_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.block_edit.is_none() {
            return;
        }
        // What had the focus is about to go away with the block.
        let had_focus = self.block_has_focus(window, cx);
        self.block_edit = None;
        if had_focus {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    /// Whether the preview has the focus. The block editor may have been focused since the last
    /// frame, where the preview does not see it yet.
    pub(crate) fn block_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .block_edit
                .as_ref()
                .is_some_and(|edit| edit.editor.focus_handle(cx).is_focused(window))
    }

    fn block_buffer_changed(
        &mut self,
        buffer: &Entity<Buffer>,
        event: &BufferEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // A file rewritten on disk can leave the block's range pointing at anything.
            BufferEvent::Reloaded => self.close_block(window, cx),
            BufferEvent::CapabilityChanged if !buffer.read(cx).capability().editable() => {
                self.close_block(window, cx)
            }
            BufferEvent::Edited { .. } => {
                let Some(edit) = &mut self.block_edit else {
                    return;
                };
                let range = edit.source_range(cx);
                // Typing changes neither piece: no copy of the whole document for each key.
                if !edit.changed_only_inside(&range, cx) {
                    #[cfg(test)]
                    {
                        edit.piece_updates += 1;
                    }
                    let text = edit.buffer.read(cx).text();
                    if let Some((before, after)) = text_around(&text, &range) {
                        edit.before
                            .update(cx, |markdown, cx| markdown.reset(before, cx));
                        edit.after
                            .update(cx, |markdown, cx| markdown.reset(after, cx));
                    }
                }
                if edit.is_empty(cx) {
                    // The block editor's own report of this edit is still on its way.
                    cx.defer_in(window, Self::close_block_deleted_elsewhere);
                }
            }
            _ => {}
        }
        if matches!(event, BufferEvent::Edited { .. }) {
            self.follow_table_source(false, window, cx);
        }
    }

    /// An empty editor is only worth keeping while the user is the one who emptied it.
    fn close_block_deleted_elsewhere(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .block_edit
            .as_ref()
            .is_some_and(|edit| edit.is_empty(cx) && !edit.emptied_by_hand)
        {
            self.close_block(window, cx);
        }
    }

    /// Where the text of a rendered piece starts in the buffer.
    pub(crate) fn piece_start(&self, piece: Piece, cx: &App) -> usize {
        match (piece, &self.block_edit) {
            (Piece::After, Some(edit)) => edit.source_range(cx).end,
            _ => 0,
        }
    }

    /// The pointer went down on rendered text, at `index` of the piece's own text. No block opens
    /// yet: the press may turn into a drag that selects text to copy.
    pub(crate) fn source_clicked(
        &mut self,
        piece: Piece,
        index: usize,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.rendering_is_current(piece, cx);
        let index = index + self.piece_start(piece, cx);
        match (self.editable_source(cx), click_count) {
            (Some((_, buffer)), 1) => {
                // Front matter is read only here; a click on it opens nothing.
                let on_front_matter = find_front_matter(&buffer.read(cx).text())
                    .is_some_and(|front_matter| index <= front_matter.range.end);
                self.clicked_source = (current && !on_front_matter).then(|| ClickedSource {
                    index,
                    text: buffer.read(cx).snapshot(),
                })
            }
            // Text that cannot be written to keeps the double-click that goes to its source.
            (None, 2) if current => {
                if let Some(state) = &self.active_editor {
                    let source = state.editor.clone();
                    self.go_to_source_index(&source, index, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Puts the cursor of `source` at `index`, and the focus with it when it is on screen.
    pub(crate) fn go_to_source_index(
        &self,
        source: &Entity<Editor>,
        index: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.replaces_editor {
            // The editor is off screen, where it cannot use the focus. Its cursor is for when it
            // has its tab back.
            Self::select_source_index(source, index, window, cx);
        } else if self.may_write_to(source, cx) {
            Self::move_cursor_to_source_index(source, index, window, cx);
        }
    }

    /// Opens the block the pointer went down on.
    pub(crate) fn open_clicked_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clicked) = self.clicked_source.take() else {
            return;
        };
        // A change from elsewhere in between has moved the text.
        if !self.is_still_the_source(&clicked.text, cx) {
            return;
        }
        let Some((source, _)) = self.editable_source(cx) else {
            return;
        };
        Self::select_source_index(&source, clicked.index, window, cx);
        self.open_block_at(clicked.index, window, cx);
    }

    pub(crate) fn rendered_text_clicked(
        &mut self,
        markdown: &Entity<Markdown>,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Dragging across rendered text to copy it opens nothing, and neither does following a
        // link or a footnote: only a press on plain text has been noted.
        if event.click_count() == 1 && markdown.read(cx).selected_text().is_none() {
            self.open_clicked_block(window, cx);
        }
    }

    fn is_still_the_source(&self, text: &BufferSnapshot, cx: &App) -> bool {
        self.active_editor
            .as_ref()
            .and_then(|state| state.editor.read(cx).buffer().read(cx).as_singleton())
            .is_some_and(|buffer| {
                let buffer = buffer.read(cx);
                buffer.remote_id() == text.remote_id() && buffer.version() == *text.version()
            })
    }

    /// Whether what `piece` shows was read from the text the source holds now, so that an offset
    /// into it means the same there.
    fn rendering_is_current(&self, piece: Piece, cx: &App) -> bool {
        let Some(state) = &self.active_editor else {
            return false;
        };
        let text = state.editor.read(cx).buffer().read(cx).snapshot(cx).text();
        let (markdown, expected) = match (piece, &self.block_edit) {
            (Piece::Whole, _) => (&self.markdown, Some(SharedString::from(text))),
            (Piece::Before, Some(edit)) => {
                let around = text_around(&text, &edit.source_range(cx));
                (&edit.before, around.map(|(before, _)| before))
            }
            (Piece::After, Some(edit)) => {
                let around = text_around(&text, &edit.source_range(cx));
                (&edit.after, around.map(|(_, after)| after))
            }
            (Piece::Before | Piece::After, None) => return false,
        };
        expected.is_some_and(|expected| *markdown.read(cx).parsed_markdown().source() == expected)
    }

    /// A click on a checkbox, drawn at `range` of the piece's own text.
    pub(crate) fn checkbox_clicked(
        &mut self,
        piece: Piece,
        range: Range<usize>,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.rendering_is_current(piece, cx) {
            return;
        }
        let start = self.piece_start(piece, cx);
        self.toggle_task_marker(start + range.start..start + range.end, checked, window, cx);
    }

    pub(crate) fn toggle_task_marker(
        &mut self,
        range: Range<usize>,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, _)) = self.editable_source(cx) else {
            return;
        };
        // The checkbox was drawn from an earlier parse; only ever write over a task marker.
        if !matches!(
            source.read(cx).text(cx).get(range.clone()),
            Some("[ ]" | "[x]" | "[X]")
        ) {
            return;
        }
        let marker = if checked { "[x]" } else { "[ ]" };
        source.update(cx, |editor, cx| {
            editor.edit(
                [(
                    MultiBufferOffset(range.start)..MultiBufferOffset(range.end),
                    marker,
                )],
                cx,
            );
        });
        self.update_markdown_from_active_editor(false, false, window, cx);
        if let Some(edit) = &self.block_edit {
            window.focus(&edit.editor.focus_handle(cx), cx);
        }
    }

    /// Inserts a new block after the open one, or at the end of the document, and opens it.
    pub(crate) fn insert_block(
        &mut self,
        template: BlockTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, buffer)) = self.editable_source(cx) else {
            return;
        };
        let offset = self
            .block_edit
            .as_ref()
            .map_or(buffer.read(cx).len(), |edit| edit.source_range(cx).end);
        self.close_block(window, cx);
        self.insert_block_over(offset..offset, template, window, cx);
    }

    /// Writes a new block in place of `replaced`, as one step to undo, and opens it.
    pub(crate) fn insert_block_over(
        &mut self,
        replaced: Range<usize>,
        template: BlockTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, buffer)) = self.editable_source(cx) else {
            return;
        };
        let mut rest = buffer.read(cx).text();
        if rest.get(replaced.clone()).is_none() {
            return;
        }
        rest.replace_range(replaced.clone(), "");
        let insertion = insert_block(&rest, replaced.start, template);
        let inserted = edit_as_one_step(&buffer, replaced, &insertion.text, cx);
        self.update_markdown_from_active_editor(false, false, window, cx);
        self.open_block(
            &source,
            buffer,
            insertion.block,
            insertion.selection,
            window,
            cx,
        );
        if let Some(edit) = &mut self.block_edit {
            edit.reveal_cursor = true;
            edit.inserted = inserted;
        }
    }

    /// Formats the selection in the open block, or takes the formatting off again.
    pub(crate) fn format_selection(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &self.block_edit else {
            return;
        };
        let in_table = edit.grid.is_some();
        // A cell holds no headings, lists or quotes.
        if in_table && matches!(command, Command::Prefix(_)) {
            return;
        }
        let editor = edit.editor.clone();
        let buffer = edit.buffer.clone();
        let around = (!in_table).then(|| (edit.before.clone(), edit.after.clone()));
        self.end_cell_step();
        buffer.update(cx, |buffer, _| {
            buffer.finalize_last_transaction();
        });
        editor.update(cx, |editor, cx| {
            let around = around.as_ref().map(|(before, after)| (before, after));
            apply_command(editor, command, around, window, cx);
        });
        if in_table {
            // At once, so that what is typed next is not undone along with the format.
            self.write_cell(cx);
            self.end_cell_step();
        }
        buffer.update(cx, |buffer, _| {
            buffer.finalize_last_transaction();
        });
        window.focus(&editor.focus_handle(cx), cx);
    }

    /// What a slash command that formats does: `line`, which holds the typed `/`, is cleared, given
    /// the words the format goes around if it needs any, and formatted, as one step to undo.
    pub(crate) fn format_empty_line(
        &mut self,
        command: ToolbarCommand,
        line: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &self.block_edit else {
            return;
        };
        let editor = edit.editor.clone();
        let buffer = edit.buffer.clone();
        let (before, after) = (edit.before.clone(), edit.after.clone());
        let (command, words) = match command {
            ToolbarCommand::Bold => (Command::Wrap("**"), "bold"),
            ToolbarCommand::Italic => (Command::Wrap("_"), "italic"),
            ToolbarCommand::Strikethrough => (Command::Wrap("~~"), "strikethrough"),
            ToolbarCommand::InlineCode => (Command::Wrap("`"), "code"),
            ToolbarCommand::Link => (Command::Link, ""),
            ToolbarCommand::Prefix(prefix) => (Command::Prefix(prefix), ""),
            ToolbarCommand::Insert(_) | ToolbarCommand::Image => return,
        };
        // Tried before the line is touched: a format the page cannot take leaves it as typed.
        // Body text has nothing to add to an empty line, which clearing it already makes.
        if !matches!(command, Command::Prefix(LinePrefix::Body)) {
            let text = editor.read(cx).text(cx);
            let (Some(head), Some(tail)) = (text.get(..line.start), text.get(line.end..)) else {
                return;
            };
            let surroundings = Surroundings {
                before: last_block(before.read(cx)),
                after: first_block(after.read(cx)),
            };
            let selection = line.start..line.start + words.len();
            let tried = format(
                command,
                &[head, words, tail].concat(),
                selection,
                surroundings,
            );
            if tried.edits.is_empty() {
                return;
            }
        }
        buffer.update(cx, |buffer, _| {
            buffer.finalize_last_transaction();
        });
        editor.update(cx, |editor, cx| {
            editor.transact(window, cx, |editor, window, cx| {
                let start = MultiBufferOffset(line.start);
                editor.edit([(start..MultiBufferOffset(line.end), words)], cx);
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.select_ranges([start..MultiBufferOffset(line.start + words.len())])
                });
                apply_command(editor, command, Some((&before, &after)), window, cx);
            });
        });
        buffer.update(cx, |buffer, _| {
            buffer.finalize_last_transaction();
        });
        window.focus(&editor.focus_handle(cx), cx);
    }

    /// Undoes or redoes in the buffer itself: the block editor's own history only goes back to when
    /// it was opened.
    pub(crate) fn undo_or_redo_in_buffer(
        &mut self,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, buffer)) = self.editable_source(cx) else {
            cx.propagate();
            return;
        };
        let transaction = buffer.update(cx, |buffer, cx| {
            if redo {
                buffer.redo(cx)
            } else {
                buffer.undo(cx)
            }
        });
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        if !edit.is_empty(cx) {
            self.follow_table_source(true, window, cx);
            return;
        }
        if !redo && transaction.is_some() && transaction == edit.inserted {
            self.close_block(window, cx);
        } else {
            // Back to how the user once left it; the next undo or redo goes on from here.
            edit.emptied_by_hand = true;
        }
    }

    /// Saves the editor beside the preview. A preview that holds its editor's tab is what the
    /// workspace saves; one beside it does not claim to be savable, since closing it would then
    /// reload the buffer and drop the editor's unsaved edits.
    fn save_source(&mut self, action: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let source = self
            .active_editor
            .as_ref()
            .filter(|_| !self.replaces_editor)
            .map(|state| state.editor.clone());
        let target = source
            .zip(self.workspace.upgrade())
            .and_then(|(editor, workspace)| {
                let workspace = workspace.read(cx);
                let pane = workspace.pane_for(&editor)?;
                Some((editor, pane, workspace.project().clone()))
            });
        let Some((editor, pane, project)) = target else {
            cx.propagate();
            return;
        };
        let save_intent = action.save_intent.unwrap_or(SaveIntent::Save);
        cx.spawn_in(window, async move |_, cx| {
            Pane::save_item(project, &pane.downgrade(), &editor, save_intent, cx).await
        })
        .detach_and_prompt_err(t("Failed to save"), window, cx, |_, _, _| None);
    }

    pub(crate) fn finish_editing_block(
        &mut self,
        _: &FinishEditingBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_edit.is_none() {
            cx.propagate();
            return;
        }
        if self.close_slash_menu(cx) {
            return;
        }
        let Some(edit) = &self.block_edit else {
            return;
        };
        // Escape closes a completion menu or the like first, then goes back to one cursor.
        let cancelled = edit.editor.update(cx, |editor, cx| {
            if editor.dismiss_menus_and_popups(true, window, cx) {
                return true;
            }
            let several_cursors = editor.selections.count() > 1;
            if several_cursors {
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.try_cancel();
                });
            }
            several_cursors
        });
        if !cancelled {
            self.close_block(window, cx);
        }
    }

    /// The three pieces of the page while a block is open, once they are ready to be shown.
    pub(crate) fn render_open_block(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let edit = self.block_edit.as_mut()?;
        if !edit.shown {
            if edit.before.read(cx).is_parsing() || edit.after.read(cx).is_parsing() {
                let leaving = edit.leaving.clone()?;
                let waiting = edit.editor.clone();
                return Some(self.render_page(leaving, Some(waiting), None, window, cx));
            }
            edit.shown = true;
            edit.leaving = None;
            // Only now: focus given to an editor that is not on screen is taken back.
            if self.focus_handle.contains_focused(window, cx) {
                window.focus(&edit.editor.focus_handle(cx), cx);
            }
        }
        if std::mem::take(&mut edit.reveal_cursor) {
            // After this frame is drawn, when the editor knows where it is.
            cx.defer_in(window, Self::reveal_cursor);
        }
        let page = Leaving {
            editor: edit.editor.clone(),
            before: edit.before.clone(),
            after: edit.after.clone(),
            table: edit.grid.as_ref().map(|grid| grid.shown.clone()),
        };
        let cell = edit.grid.as_ref().map(|grid| grid.cell);
        Some(self.render_page(page, None, cell, window, cx))
    }

    /// A block editor between the renderings around it. `waiting` is the editor of the block
    /// being moved to, kept out of sight so that it can take keys already.
    fn render_page(
        &mut self,
        page: Leaving,
        waiting: Option<Entity<Editor>>,
        cell: Option<CellPosition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let before = self.render_piece(page.before, Piece::Before, window, cx);
        let after = self.render_piece(page.after, Piece::After, window, cx);
        let block = div()
            .id("markdown-block-editor")
            .key_context("MarkdownBlockEditor")
            .capture_action(cx.listener(|this, _: &editor::actions::Undo, window, cx| {
                cx.stop_propagation();
                this.undo_or_redo_in_buffer(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &editor::actions::Redo, window, cx| {
                cx.stop_propagation();
                this.undo_or_redo_in_buffer(true, window, cx);
            }))
            // Escape reaches here when the editor has nothing left to cancel.
            .on_action(
                cx.listener(|this, _: &editor::actions::Cancel, window, cx| {
                    this.close_block(window, cx)
                }),
            );
        let body = match page.table {
            Some(table) => {
                let editing = cell.map(|cell| (cell, page.editor));
                self.render_table(&table, editing, window, cx)
            }
            None => page.editor.into_any_element(),
        };
        let block = Self::table_actions(Self::block_handoff_actions(block, cx), cx)
            .mb_2()
            .pl_3()
            .border_l_4()
            .border_color(cx.theme().colors().border_focused)
            .child(body)
            .children(waiting.map(|editor| div().h_0().overflow_hidden().child(editor)))
            .children(self.render_slash_menu(window, cx));
        v_flex()
            .child(before)
            // Outside the hand over to other blocks, so that an open menu has the keys first.
            .child(Self::slash_menu_actions(div(), cx).child(block))
            .child(after)
            .into_any_element()
    }

    /// Scrolls the page so the cursor of the open block is in view.
    fn reveal_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.block_edit else {
            return;
        };
        let Some((caret, line_height)) = caret_position(&edit.editor, window, cx) else {
            return;
        };
        let top = caret.y;
        let viewport = self.scroll_handle.bounds();
        let below = top + line_height - viewport.bottom();
        let delta = if top < viewport.top() {
            viewport.top() - top
        } else if below > px(0.) {
            -below
        } else {
            return;
        };
        let offset = self.scroll_handle.offset();
        self.scroll_handle
            .set_offset(point(offset.x, offset.y + delta));
        cx.notify();
    }
}

/// The editor over the source of the block at `range`.
fn new_source_editor(
    source: &Entity<Editor>,
    buffer: &Entity<Buffer>,
    snapshot: &BufferSnapshot,
    range: &Range<usize>,
    selection: Range<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    let excerpt = snapshot.offset_to_point(range.start)..snapshot.offset_to_point(range.end);
    let multibuffer = cx.new(|cx| {
        let mut multibuffer = MultiBuffer::without_headers(buffer.read(cx).capability());
        let path = PathKey::for_buffer(buffer, cx);
        multibuffer.set_excerpts_for_path(path, buffer.clone(), [excerpt], 0, cx);
        multibuffer
    });
    let project = source.read(cx).project().cloned();
    cx.new(|cx| {
        let mode = EditorMode::Full {
            scale_ui_elements_with_buffer_font_size: true,
            show_active_line_background: false,
            sizing_behavior: SizingBehavior::SizeByContent,
        };
        let mut editor = Editor::new(mode, multibuffer, project, window, cx);
        editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
        editor.set_show_gutter(false, cx);
        editor.disable_scrollbars_and_minimap(window, cx);
        editor.disable_expand_excerpt_buttons(cx);
        editor.set_show_wrap_guides(false, cx);
        editor.set_show_indent_guides(false, cx);
        editor.set_show_code_actions(false, cx);
        editor.set_show_runnables(false, cx);
        editor.set_show_breakpoints(false, cx);
        // The page scrolls, not the block inside it.
        editor.scroll_manager.set_forbid_vertical_scroll(true);
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([
                MultiBufferOffset(selection.start)..MultiBufferOffset(selection.end)
            ])
        });
        refresh_hidden_markup(&mut editor, window, cx);
        editor
    })
}

/// Runs `command` on the newest selection of the block editor, which is shown between the two
/// renderings of `around`; a cell of a table has nothing around it.
fn apply_command(
    editor: &mut Editor,
    command: Command,
    around: Option<(&Entity<Markdown>, &Entity<Markdown>)>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let display_snapshot = editor.display_snapshot(cx);
    let newest = editor
        .selections
        .newest::<MultiBufferOffset>(&display_snapshot);
    // The other cursors stay where they are, wherever the edits push that.
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let others = editor
        .selections
        .all::<MultiBufferOffset>(&display_snapshot)
        .into_iter()
        .filter(|selection| selection.id != newest.id)
        .map(|selection| {
            let start = snapshot.anchor_after(selection.start);
            if selection.is_empty() {
                start..start
            } else {
                start..snapshot.anchor_before(selection.end)
            }
        })
        .collect::<Vec<_>>();
    let selection = newest.start.0..newest.end.0;
    let surroundings = Surroundings {
        before: around.map_or("", |(before, _)| last_block(before.read(cx))),
        after: around.map_or("", |(_, after)| first_block(after.read(cx))),
    };
    let format = format(command, &editor.text(cx), selection, surroundings);
    editor.transact(window, cx, |editor, window, cx| {
        editor.edit(
            format.edits.into_iter().map(|(range, replacement)| {
                (
                    MultiBufferOffset(range.start)..MultiBufferOffset(range.end),
                    replacement,
                )
            }),
            cx,
        );
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let mut ranges = others
            .into_iter()
            .map(|range| range.start.to_offset(&snapshot)..range.end.to_offset(&snapshot))
            .collect::<Vec<_>>();
        // Last, so that it is still the newest.
        ranges.push(
            MultiBufferOffset(format.selection.start)..MultiBufferOffset(format.selection.end),
        );
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges(ranges)
        });
    });
}

/// Where the newest cursor of `editor` is in the window, and how tall its line is, once painted.
pub(crate) fn caret_position(
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Point<Pixels>, Pixels)> {
    editor.update(cx, |editor, cx| {
        let origin = editor.last_bounds()?.origin;
        let display_snapshot = editor.display_snapshot(cx);
        let head = editor.selections.newest_display(&display_snapshot).head();
        let snapshot = editor.snapshot(window, cx);
        let offset = editor.display_to_pixel_point(head, &snapshot, window, cx)?;
        let line_height = editor
            .style(cx)
            .text
            .line_height_in_pixels(window.rem_size());
        Some((origin + offset, line_height))
    })
}

/// The rendered document, or a piece of it.
pub(crate) fn preview_markdown(
    source: SharedString,
    language_registry: Arc<LanguageRegistry>,
    cx: &mut Context<Markdown>,
) -> Markdown {
    Markdown::new_with_options(
        source,
        Some(language_registry),
        None,
        MarkdownOptions {
            parse_html: true,
            render_mermaid_diagrams: true,
            parse_heading_slugs: true,
            ..Default::default()
        },
        cx,
    )
}

/// Replaces `range` with `text`, finalized on both sides so that it is one step to undo.
pub(crate) fn edit_as_one_step(
    buffer: &Entity<Buffer>,
    range: Range<usize>,
    text: &str,
    cx: &mut App,
) -> Option<TransactionId> {
    buffer.update(cx, |buffer, cx| {
        buffer.finalize_last_transaction();
        buffer.start_transaction();
        buffer.edit([(range, text)], None, cx);
        let transaction = buffer.end_transaction(cx);
        buffer.finalize_last_transaction();
        transaction
    })
}

/// The text before and after `range`.
fn text_around(text: &str, range: &Range<usize>) -> Option<(SharedString, SharedString)> {
    let before = text.get(..range.start)?;
    let after = text.get(range.end..)?;
    Some((before.to_string().into(), after.to_string().into()))
}

/// Where each top-level block starts, counted the way the rendered document counts them.
pub(crate) fn root_block_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut depth = 0usize;
    // Front matter is read apart from the Markdown after it.
    let text = mask_front_matter(text);
    for (event, range) in Parser::new_ext(&text, PARSE_OPTIONS).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                // Metadata further down is not rendered, so it is not a block.
                if depth == 0 && !matches!(tag, Tag::MetadataBlock(_)) {
                    starts.push(range.start);
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Rule if depth == 0 => starts.push(range.start),
            _ => {}
        }
    }
    starts
}

/// The source range of the top-level block `index` falls in, trailing blank lines excluded.
pub(crate) fn block_range_for_source_index(text: &str, index: usize) -> Option<Range<usize>> {
    let starts = root_block_starts(text);
    let block = starts
        .partition_point(|start| *start <= index)
        .saturating_sub(1);
    let block_start = *starts.get(block)?;
    let line_start = |offset: usize| {
        text.get(..offset)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |newline| newline + 1)
    };
    let start = line_start(block_start);
    let limit = match starts.get(block + 1) {
        Some(next) if line_start(*next) > block_start => line_start(*next),
        Some(next) => *next,
        None => text.len(),
    };
    let content_end = start + text.get(start..limit)?.trim_end().len();
    let end = text
        .get(content_end..limit)?
        .find('\n')
        .map_or(limit, |newline| content_end + newline);
    Some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn block_at<'a>(text: &'a str, needle: &str) -> Option<&'a str> {
        let index = text.find(needle).expect("the needle is in the text");
        block_range_for_source_index(text, index).and_then(|range| text.get(range))
    }

    const DOCUMENT: &str = "# Title\n\nA paragraph\nover two lines.\n\n\n- one\n\n- two\n\n> quoted\n\n```\ncode\n\n```\n\n| a |\n|---|\n| 1 |\n\n---\n\n    indented\n\nlast\n";

    #[test]
    fn finds_each_block_without_its_trailing_blank_lines() {
        assert_eq!(block_at(DOCUMENT, "Title"), Some("# Title"));
        assert_eq!(
            block_at(DOCUMENT, "two lines"),
            Some("A paragraph\nover two lines.")
        );
        assert_eq!(block_at(DOCUMENT, "two\n\n>"), Some("- one\n\n- two"));
        assert_eq!(block_at(DOCUMENT, "quoted"), Some("> quoted"));
        assert_eq!(block_at(DOCUMENT, "code"), Some("```\ncode\n\n```"));
        assert_eq!(block_at(DOCUMENT, "| 1"), Some("| a |\n|---|\n| 1 |"));
        assert_eq!(block_at(DOCUMENT, "---\n\n    "), Some("---"));
        assert_eq!(block_at(DOCUMENT, "indented"), Some("    indented"));
        assert_eq!(block_at(DOCUMENT, "last"), Some("last"));
    }

    #[test]
    fn handles_the_edges_of_a_document() {
        assert_eq!(block_range_for_source_index("", 0), None);
        assert_eq!(block_range_for_source_index("\n\n  \n", 2), None);
        assert_eq!(block_range_for_source_index("one\n\ntwo", 800), Some(5..8));
        // A blank line between blocks belongs to the block above it.
        assert_eq!(block_range_for_source_index("one\n\ntwo", 4), Some(0..3));
        assert_eq!(
            block_range_for_source_index("+++\na = 1\n+++\n\ntext\n", 0),
            Some(15..19)
        );
        assert_eq!(block_range_for_source_index("đoạn\n\n🎉\n", 9), Some(9..13));
    }
}
