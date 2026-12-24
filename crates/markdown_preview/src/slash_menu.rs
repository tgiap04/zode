//! The menu a `/` typed on an empty line of the open block brings up. The `/` and what follows it
//! stay in the buffer until something is chosen.

use std::ops::Range;

use editor::actions::{Cancel, Newline, Tab};
use editor::{Editor, EditorEvent, MultiBufferOffset};
use gpui::{Context, Entity, InteractiveElement, ScrollHandle, Window};
use zode_actions::editor::{MoveDown, MoveUp};

use crate::markdown_preview_view::MarkdownPreviewView;
use crate::markdown_toolbar::ToolbarCommand;
use crate::slash_commands::{SlashCommand, is_in_code, matching_commands, slash_query};

pub(crate) struct SlashMenu {
    /// Where the `/` is in the text of the block.
    slash: usize,
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) scroll_handle: ScrollHandle,
}

/// The `/` the lone cursor stands after, and what has been typed behind it.
fn typed_slash(editor: &mut Editor, cx: &mut Context<Editor>) -> Option<(usize, String)> {
    let snapshot = editor.display_snapshot(cx);
    let selection = editor.selections.newest::<MultiBufferOffset>(&snapshot);
    if editor.selections.count() != 1 || !selection.is_empty() {
        return None;
    }
    let text = editor.text(cx);
    let (slash, query) = slash_query(&text, selection.head().0)?;
    (!is_in_code(&text, slash)).then(|| (slash, query.to_string()))
}

impl MarkdownPreviewView {
    /// Opens the menu on a typed `/`, and follows what is typed after it.
    pub(crate) fn update_slash_menu(
        &mut self,
        editor: &Entity<Editor>,
        event: &EditorEvent,
        cx: &mut Context<Self>,
    ) {
        let opening =
            matches!(event, EditorEvent::InputHandled { text, .. } if text.as_ref() == "/");
        let following = matches!(
            event,
            EditorEvent::SelectionsChanged { .. }
                | EditorEvent::BufferEdited
                | EditorEvent::Edited { .. }
        );
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        if !opening && !(following && edit.slash_menu.is_some()) {
            return;
        }
        let typed = editor.update(cx, typed_slash);
        if opening {
            edit.slash_menu = typed
                .filter(|(_, query)| query.is_empty())
                .map(|(slash, query)| SlashMenu {
                    slash,
                    query,
                    selected: 0,
                    scroll_handle: ScrollHandle::new(),
                });
        } else {
            match (typed, &mut edit.slash_menu) {
                (Some((slash, query)), Some(menu)) if slash == menu.slash => {
                    if menu.query != query {
                        menu.query = query;
                        menu.selected = 0;
                        menu.scroll_handle.scroll_to_item(0);
                    }
                }
                _ => edit.slash_menu = None,
            }
        }
        cx.notify();
    }

    /// Closes the menu and leaves the text as typed. Says whether there was one on screen.
    pub(crate) fn close_slash_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let shown = !self.offered_commands().is_empty();
        if let Some(edit) = &mut self.block_edit {
            edit.slash_menu = None;
            cx.notify();
        }
        shown
    }

    fn offered_commands(&self) -> Vec<&'static SlashCommand> {
        self.block_edit
            .as_ref()
            .and_then(|edit| edit.slash_menu.as_ref())
            .map(|menu| matching_commands(&menu.query))
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn shown_slash_commands(&self, _cx: &gpui::App) -> Vec<&'static str> {
        self.offered_commands()
            .iter()
            .map(|command| command.id)
            .collect()
    }

    /// The keys that work the menu while it is on screen, taken before the block editor and the
    /// hand over to the next block get them.
    pub(crate) fn slash_menu_actions<E: InteractiveElement>(
        element: E,
        cx: &mut Context<Self>,
    ) -> E {
        element
            .capture_action(
                cx.listener(|this, _: &MoveUp, _, cx| this.step_in_slash_menu(false, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &MoveDown, _, cx| this.step_in_slash_menu(true, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &Newline, window, cx| this.choose_in_slash_menu(window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &Tab, window, cx| this.choose_in_slash_menu(window, cx)),
            )
            .capture_action(cx.listener(|this, _: &Cancel, _, cx| {
                if this.close_slash_menu(cx) {
                    cx.stop_propagation();
                }
            }))
    }

    fn step_in_slash_menu(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.offered_commands().len();
        let Some(menu) = self
            .block_edit
            .as_mut()
            .and_then(|edit| edit.slash_menu.as_mut())
            .filter(|_| count > 0)
        else {
            return;
        };
        let step = if down { 1 } else { count - 1 };
        menu.selected = (menu.selected + step) % count;
        menu.scroll_handle.scroll_to_item(menu.selected);
        cx.stop_propagation();
        cx.notify();
    }

    fn choose_in_slash_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self
            .block_edit
            .as_ref()
            .and_then(|edit| edit.slash_menu.as_ref())
            .map_or(0, |menu| menu.selected);
        let Some(command) = self
            .offered_commands()
            .get(selected)
            .map(|entry| entry.command)
        else {
            return;
        };
        cx.stop_propagation();
        self.run_slash_command(command, window, cx);
    }

    pub(crate) fn run_slash_command(
        &mut self,
        command: ToolbarCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &mut self.block_edit else {
            return;
        };
        let Some(menu) = edit.slash_menu.take() else {
            return;
        };
        let block_start = edit.source_range(cx).start;
        let text = edit.editor.read(cx).text(cx);
        let line = line_around(&text, menu.slash);
        match command {
            ToolbarCommand::Insert(template) => {
                let line = block_start + line.start..block_start + line.end;
                self.insert_block_over(line, template, window, cx);
            }
            ToolbarCommand::Image => {
                let line = block_start + line.start..block_start + line.end;
                self.pick_image(Some(line), window, cx);
            }
            _ => self.format_empty_line(command, line, window, cx),
        }
        cx.notify();
    }
}

/// The line of `text` holding `offset`, without its line break.
fn line_around(text: &str, offset: usize) -> Range<usize> {
    let start = text
        .get(..offset)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |line_break| line_break + 1);
    let end = text
        .get(offset..)
        .and_then(|after| after.find('\n'))
        .map_or(text.len(), |line_break| offset + line_break);
    start..end
}
