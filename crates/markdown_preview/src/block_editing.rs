use std::ops::Range;
use std::sync::Arc;

use editor::{
    Editor, EditorEvent, EditorMode, MultiBuffer, MultiBufferOffset, PathKey, SizingBehavior,
    ToOffset as _,
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, Focusable as _,
    InteractiveElement, MouseDownEvent, SharedString, Subscription, Window, point,
};
use language::{
    Buffer, BufferEvent, BufferSnapshot, LanguageRegistry, TransactionId,
    language_settings::SoftWrap,
};
use markdown::{Markdown, MarkdownOptions, parser::PARSE_OPTIONS};
use pulldown_cmark::{Event, Parser, Tag};
use ui::{ContextMenu, prelude::*, right_click_menu};
use workspace::notifications::DetachAndPromptErr as _;
use workspace::{Pane, Save, SaveIntent, Workspace};

use crate::markdown_formatting::{BlockTemplate, Command, Surroundings, format, insert_block};
use crate::markdown_preview_view::{MarkdownPreviewView, Piece};
use crate::markdown_toolbar::ToolbarCommand;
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
    reveal_cursor: bool,
    /// The transaction that put this block in the document, for a block made by the toolbar.
    inserted: Option<TransactionId>,
    /// Whether the block is empty because the user left it so in this editor.
    emptied_by_hand: bool,
    /// How many times `before` and `after` were rebuilt, which typing must not do.
    #[cfg(test)]
    pub(crate) piece_updates: usize,
    _subscriptions: Vec<Subscription>,
}

/// Where a click on rendered text landed, and in which text.
pub(crate) struct ClickedSource {
    index: usize,
    text: BufferSnapshot,
}

impl BlockEdit {
    /// Where the block is in the buffer now.
    fn source_range(&self, cx: &App) -> Range<usize> {
        let snapshot = self.buffer.read(cx).snapshot();
        snapshot.offset_for_anchor(&self.range.start)..snapshot.offset_for_anchor(&self.range.end)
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
        element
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

    pub(crate) fn new_markdown(
        &self,
        source: SharedString,
        cx: &mut Context<Self>,
    ) -> Entity<Markdown> {
        let language_registry = self.language_registry.clone();
        cx.new(|cx| preview_markdown(source, language_registry, cx))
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
                            menu.entry("Copy Link", None, move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.to_string()));
                            })
                        })
                })
            });
        div()
            .id(container_id)
            .when(piece != Piece::Whole, |container| {
                container
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
                        if event.click_count == 1 {
                            this.clicked_source = None;
                        }
                    }))
                    .on_click(cx.listener(move |this, event, window, cx| {
                        this.rendered_text_clicked(&markdown, event, window, cx)
                    }))
            })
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

    fn open_block(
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
        let excerpt = snapshot.offset_to_point(range.start)..snapshot.offset_to_point(range.end);
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = MultiBuffer::without_headers(buffer.read(cx).capability());
            let path = PathKey::for_buffer(&buffer, cx);
            multibuffer.set_excerpts_for_path(path, buffer.clone(), [excerpt], 0, cx);
            multibuffer
        });
        let project = source.read(cx).project().cloned();
        let editor = cx.new(|cx| {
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
            editor
        });

        let before = self.new_markdown(text_before, cx);
        let after = self.new_markdown(text_after, cx);
        let subscriptions = vec![
            cx.subscribe_in(&buffer, window, Self::block_buffer_changed),
            cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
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
            }),
            cx.observe(&before, |_, _, cx| cx.notify()),
            cx.observe(&after, |_, _, cx| cx.notify()),
        ];

        self.block_edit = Some(BlockEdit {
            editor,
            range: snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end),
            buffer,
            before,
            after,
            changes,
            shown: false,
            reveal_cursor: false,
            inserted: None,
            emptied_by_hand: false,
            #[cfg(test)]
            piece_updates: 0,
            _subscriptions: subscriptions,
        });
        // The block editor takes over once it is on screen, unless the focus has moved on by then.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Goes back to the fully rendered document. The edits are in the buffer already.
    pub(crate) fn close_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.block_edit.is_none() {
            return;
        }
        // What had the focus is about to go away with the block.
        let had_focus = self.focus_handle.contains_focused(window, cx);
        self.block_edit = None;
        if had_focus {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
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

    /// A click on rendered text, at `index` of the piece's own text.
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
        match click_count {
            1 => {
                self.clicked_source =
                    self.block_edit
                        .as_ref()
                        .filter(|_| current)
                        .map(|edit| ClickedSource {
                            index,
                            text: edit.buffer.read(cx).snapshot(),
                        })
            }
            2 => {
                // The first of the two clicks may have closed a block and moved the page under the
                // pointer; what it hit is what was meant.
                let index = match self.clicked_source.take() {
                    // A change from elsewhere in between has moved the text.
                    Some(clicked) if !self.is_still_the_source(&clicked.text, cx) => return,
                    Some(clicked) => clicked.index,
                    None if current => index,
                    None => return,
                };
                let Some(source) = self
                    .active_editor
                    .as_ref()
                    .map(|state| state.editor.clone())
                else {
                    return;
                };
                if self.editable_source(cx).is_some() {
                    Self::select_source_index(&source, index, window, cx);
                    self.open_block_at(index, window, cx);
                } else {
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

    pub(crate) fn rendered_text_clicked(
        &mut self,
        markdown: &Entity<Markdown>,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Dragging across rendered text to copy it does not dismiss the block, and neither does
        // following a link or a footnote: only a click on plain text has reported where it was.
        if event.click_count() == 1
            && self.clicked_source.is_some()
            && markdown.read(cx).selected_text().is_none()
        {
            self.close_block(window, cx);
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
        let Some((source, buffer)) = self.editable_source(cx) else {
            return;
        };
        let text = buffer.read(cx).text();
        let offset = self
            .block_edit
            .as_ref()
            .map_or(text.len(), |edit| edit.source_range(cx).end);
        let insertion = insert_block(&text, offset, template);
        self.close_block(window, cx);
        // Finalized on both sides so that the insertion is one step to undo.
        let inserted = buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            buffer.start_transaction();
            buffer.edit([(offset..offset, insertion.text)], None, cx);
            let inserted = buffer.end_transaction(cx);
            buffer.finalize_last_transaction();
            inserted
        });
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
        let editor = edit.editor.clone();
        let buffer = edit.buffer.clone();
        let (before, after) = (edit.before.clone(), edit.after.clone());
        buffer.update(cx, |buffer, _| {
            buffer.finalize_last_transaction();
        });
        editor.update(cx, |editor, cx| {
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
            let surroundings = Surroundings {
                before: last_block(before.read(cx)),
                after: first_block(after.read(cx)),
            };
            let selection = newest.start.0..newest.end.0;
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
                    MultiBufferOffset(format.selection.start)
                        ..MultiBufferOffset(format.selection.end),
                );
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.select_ranges(ranges)
                });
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
        .detach_and_prompt_err("Failed to save", window, cx, |_, _, _| None);
    }

    pub(crate) fn finish_editing_block(
        &mut self,
        _: &FinishEditingBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &self.block_edit else {
            cx.propagate();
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
                return None;
            }
            edit.shown = true;
            // Only now: focus given to an editor that is not on screen is taken back.
            if self.focus_handle.contains_focused(window, cx) {
                window.focus(&edit.editor.focus_handle(cx), cx);
            }
        }
        if std::mem::take(&mut edit.reveal_cursor) {
            // After this frame is drawn, when the editor knows where it is.
            cx.defer_in(window, Self::reveal_cursor);
        }
        let editor = edit.editor.clone();
        let before = edit.before.clone();
        let after = edit.after.clone();
        let before = self.render_piece(before, Piece::Before, window, cx);
        let after = self.render_piece(after, Piece::After, window, cx);
        Some(
            v_flex()
                .child(before)
                .child(
                    div()
                        .id("markdown-block-editor")
                        .key_context("MarkdownBlockEditor")
                        .capture_action(cx.listener(
                            |this, _: &editor::actions::Undo, window, cx| {
                                cx.stop_propagation();
                                this.undo_or_redo_in_buffer(false, window, cx);
                            },
                        ))
                        .capture_action(cx.listener(
                            |this, _: &editor::actions::Redo, window, cx| {
                                cx.stop_propagation();
                                this.undo_or_redo_in_buffer(true, window, cx);
                            },
                        ))
                        // Escape reaches here when the editor has nothing left to cancel.
                        .on_action(
                            cx.listener(|this, _: &editor::actions::Cancel, window, cx| {
                                this.close_block(window, cx)
                            }),
                        )
                        .mb_2()
                        .pl_3()
                        .border_l_4()
                        .border_color(cx.theme().colors().border_focused)
                        .child(editor),
                )
                .child(after)
                .into_any_element(),
        )
    }

    /// Scrolls the page so the cursor of the open block is in view.
    fn reveal_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.block_edit else {
            return;
        };
        let cursor = edit.editor.update(cx, |editor, cx| {
            let top = editor.last_bounds()?.top();
            let display_snapshot = editor.display_snapshot(cx);
            let head = editor.selections.newest_display(&display_snapshot).head();
            let snapshot = editor.snapshot(window, cx);
            let offset = editor.display_to_pixel_point(head, &snapshot, window, cx)?;
            let line_height = editor
                .style(cx)
                .text
                .line_height_in_pixels(window.rem_size());
            Some((top + offset.y, line_height))
        });
        let Some((top, line_height)) = cursor else {
            return;
        };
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
    for (event, range) in Parser::new_ext(text, PARSE_OPTIONS).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                // Front matter is not rendered, so it is not a block.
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
