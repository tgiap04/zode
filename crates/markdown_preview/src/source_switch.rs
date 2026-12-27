//! The switch between the rendered page and the editor of its source.

use editor::{Editor, MultiBufferOffset};
use gpui::{Context, Entity, Window};
use i18n::t;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

use crate::markdown_preview_view::MarkdownPreviewView;

impl MarkdownPreviewView {
    pub(crate) fn render_source_switch(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .flex_none()
            .gap_0p5()
            .child(
                div()
                    .debug_selector(|| "markdown-preview-source-switch".to_string())
                    .child(
                        Button::new("markdown-preview-source", t("Source"))
                            .label_size(LabelSize::Small)
                            .tooltip(Tooltip::text(t("Edit the Markdown source")))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.show_source(window, cx)),
                            ),
                    ),
            )
            .child(
                Button::new("markdown-preview-rendered", t("Preview"))
                    .label_size(LabelSize::Small)
                    .toggle_state(true),
            )
    }

    /// Goes to the editor of the source, with its cursor where the open block had it.
    fn show_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .active_editor
            .as_ref()
            .map(|state| state.editor.clone())
        else {
            return;
        };
        if let Some(edit) = &self.block_edit {
            let head = edit.editor.update(cx, |block_editor, cx| {
                let snapshot = block_editor.display_snapshot(cx);
                block_editor
                    .selections
                    .newest::<MultiBufferOffset>(&snapshot)
                    .head()
            });
            // In a table the editor holds one cell, not the block, and reads it decoded.
            let in_block = edit
                .grid
                .as_ref()
                .map_or(head.0, |grid| grid.table.source_offset(grid.cell, head.0));
            let caret = edit.source_range(cx).start + in_block;
            Self::select_source_index(&editor, caret, window, cx);
        }
        self.close_block(window, cx);
        let workspace = self.workspace.clone();
        let preview = cx.entity();
        // Changing tabs reads this view, which is being updated right now.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    Self::activate_source_editor(workspace, preview, editor, window, cx)
                })
                .log_err();
        });
    }

    fn activate_source_editor(
        workspace: &mut Workspace,
        preview: Entity<Self>,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if preview.read(cx).replaces_editor {
            Self::give_tab_back_to_editor(workspace, preview, window, cx);
        } else if !workspace.activate_item(&editor, true, true, window, cx) {
            // Its tab was closed, so it gets a new one.
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
        }
    }
}
