//! How the slash menu is drawn, hung under the cursor.

use gpui::{AnyElement, Context, MouseButton, Window, anchored, deferred};
use ui::prelude::*;

use crate::block_editing::caret_position;
use crate::markdown_preview_view::MarkdownPreviewView;
use crate::slash_commands::{SlashCommand, matching_commands};

impl MarkdownPreviewView {
    pub(crate) fn render_slash_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let edit = self.block_edit.as_ref()?;
        let menu = edit.slash_menu.as_ref()?;
        let commands = matching_commands(&menu.query);
        if commands.is_empty() {
            return None;
        }
        let position = caret_position(&edit.editor, window, cx)
            .map(|(top, line_height)| gpui::point(top.x, top.y + line_height));
        let selected = menu.selected;
        let rows = commands.into_iter().enumerate().map(|(index, entry)| {
            let SlashCommand {
                id, label, command, ..
            } = *entry;
            h_flex()
                .id(id)
                .debug_selector(move || format!("markdown-slash-{id}"))
                .flex_none()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .when(index == selected, |row| {
                    row.bg(cx.theme().colors().element_selected)
                })
                .hover(|row| row.bg(cx.theme().colors().element_hover))
                .child(Label::new(i18n::translate(label)).size(LabelSize::Small))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_slash_command(command, window, cx)
                }))
        });
        let list = v_flex()
            .id("markdown-slash-menu")
            .debug_selector(|| "markdown-slash-menu".to_string())
            .occlude()
            .elevation_2(cx)
            .p_1()
            .w(rems(14.))
            .max_h(rems(18.))
            .overflow_y_scroll()
            .track_scroll(&menu.scroll_handle)
            // A click here must leave the focus, and the cursor with it, in the block.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .children(rows);
        Some(match position {
            Some(position) => deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.))
                    .child(list),
            )
            .with_priority(1)
            .into_any_element(),
            // Before the block is first painted there is no cursor to hang the menu from.
            None => list.into_any_element(),
        })
    }
}
