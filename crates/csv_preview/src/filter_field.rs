//! The field over the table that keeps only the rows with a cell that contains its text.

use editor::{
    Editor, EditorEvent,
    actions::{Cancel, DuplicateLineDown, DuplicateLineUp, DuplicateSelection},
};
use gpui::{AnyElement, AppContext as _, Context, Entity, Focusable as _, Subscription, Window};
use i18n::mark;
use language::Buffer;
use ui::{div, prelude::*};

use crate::CsvPreviewView;

/// Cuts the line breaks out of the field as part of the step that brought them in: on its own it
/// could be undone, which would bring them back only to be cut out again.
fn keep_to_one_line(
    editor: &mut Editor,
    line: String,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    let last_step = |buffer: &Buffer| buffer.peek_undo_stack().map(|entry| entry.transaction_id());
    let brought_in = last_step(buffer.read(cx));
    editor.set_text(line, window, cx);
    if let Some((cleaning, brought_in)) = last_step(buffer.read(cx)).zip(brought_in)
        && cleaning != brought_in
    {
        buffer.update(cx, |buffer, _| {
            buffer.merge_transactions(cleaning, brought_in)
        });
    }
}

impl CsvPreviewView {
    pub(crate) fn new_filter_editor(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, Subscription) {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(mark("Filter rows"), window, cx);
            editor.set_use_modal_editing(false);
            editor
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, editor, event: &EditorEvent, window, cx| {
                if let EditorEvent::BufferEdited = event {
                    let text = editor.read(cx).text(cx);
                    // A one-line editor keeps the line breaks of what is pasted into it.
                    if text.contains(['\n', '\r']) {
                        let line = text.replace(['\n', '\r'], "");
                        editor.update(cx, |editor, cx| keep_to_one_line(editor, line, window, cx));
                    } else {
                        this.filter_rows(cx);
                    }
                }
            },
        );
        (editor, subscription)
    }

    pub(crate) fn is_filter_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.filter_editor
            .focus_handle(cx)
            .contains_focused(window, cx)
    }

    fn filter_rows(&mut self, cx: &mut Context<Self>) {
        let text = self.filter_editor.read(cx).text(cx);
        let selected = self.selected_place();
        self.engine.set_filter(&text);
        self.reset_list_state();
        // Dropped with its row, so that no key acts on a cell that is not shown.
        self.selected =
            selected.and_then(|(record_index, column)| self.cell_at(record_index, column));
        cx.notify();
    }

    pub(crate) fn render_filter_field(&self, cx: &Context<Self>) -> AnyElement {
        div()
            .debug_selector(|| "csv-filter".into())
            .mb_2()
            .px_2()
            .py_1()
            .border_1()
            .rounded_md()
            .border_color(cx.theme().colors().border_variant)
            // Captured, so that these keys leave the field rather than act inside it.
            .capture_action(cx.listener(|this, _: &Cancel, window, cx| {
                cx.stop_propagation();
                if this.filter_editor.read(cx).text(cx).is_empty() {
                    window.focus(&this.focus_handle, cx);
                } else {
                    this.filter_editor
                        .update(cx, |editor, cx| editor.set_text("", window, cx));
                }
            }))
            .capture_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                cx.stop_propagation();
                window.focus(&this.focus_handle, cx);
            }))
            // In a one-line field these only write the query a second time.
            .capture_action(|_: &DuplicateLineUp, _, cx| cx.stop_propagation())
            .capture_action(|_: &DuplicateLineDown, _, cx| cx.stop_propagation())
            .capture_action(|_: &DuplicateSelection, _, cx| cx.stop_propagation())
            .child(self.filter_editor.clone())
            .into_any_element()
    }
}
