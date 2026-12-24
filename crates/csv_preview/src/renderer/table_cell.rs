//! Table Cell Rendering

use editor::actions::{Backtab, Cancel, Tab};
use gpui::{
    AnyElement, ClickEvent, ElementId, MouseButton, MouseDownEvent, anchored, deferred, px,
};
use ui::{ColumnWidthConfig, SharedString, Tooltip, div, inset_ring, prelude::*};

use crate::{
    CsvPreviewView,
    renderer::link_cell::web_link,
    selection::{CellPosition, Movement},
    settings::{FontType, VerticalAlignment},
};

impl CsvPreviewView {
    /// Create selectable table cell with mouse event handlers.
    pub(crate) fn create_selectable_cell(
        &self,
        cell: CellPosition,
        cell_content: SharedString,
        cx: &Context<CsvPreviewView>,
    ) -> AnyElement {
        let is_edited = self
            .cell_editor
            .as_ref()
            .is_some_and(|cell_editor| cell_editor.cell == cell);
        let name = match cell.row {
            Some(row) => format!("csv-cell-{}-{}", row.0, cell.column.0),
            None => format!("csv-header-{}", cell.column.0),
        };

        let link = web_link(&cell_content).map(str::to_string);

        div()
            .id(ElementId::Name(name.clone().into()))
            .debug_selector(move || name)
            .relative()
            .cursor_pointer()
            .flex()
            .size_full()
            // A header's own height comes from its text, so an empty one still needs a line.
            .when(cell.row.is_none(), |div| div.min_h_6())
            .when(cell.row.is_some(), |div| {
                div.px_1()
                    .bg(cx.theme().colors().editor_background)
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
            })
            .map(|div| match self.settings.vertical_alignment {
                VerticalAlignment::Top => div.items_start().content_start(),
                VerticalAlignment::Center => div.items_center().content_center(),
            })
            .map(|div| match self.settings.font_type {
                FontType::Ui => div.font_ui(cx),
                FontType::Monospace => div.font_buffer(cx),
            })
            // A link has a tooltip of its own.
            .when(
                !is_edited && !cell_content.is_empty() && link.is_none(),
                |div| div.tooltip(Tooltip::text(cell_content.clone())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, _| {
                    this.press_cell(cell, event.click_count);
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // The header around this cell resets the column width on a double click.
                cx.stop_propagation();
                this.click_cell(cell, event.click_count(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // The menu takes the focus; the table under the pointer must not.
                    window.prevent_default();
                    cx.stop_propagation();
                    this.deploy_context_menu(
                        event.position,
                        cell.row,
                        Some(cell.column),
                        window,
                        cx,
                    );
                }),
            )
            .child(match link {
                Some(link) => self.render_link(cell, link, cell_content, cx),
                None => div().child(cell_content).into_any_element(),
            })
            .when(self.selected == Some(cell), |parent| {
                parent.child(inset_ring(cx.theme().colors().border_focused, px(0.)))
            })
            .when(is_edited, |parent| {
                parent.children(self.render_cell_editor(cell, cx))
            })
            .into_any_element()
    }

    /// Drawn above the table, so that it can grow past the row without changing its height.
    fn render_cell_editor(
        &self,
        cell: CellPosition,
        cx: &Context<CsvPreviewView>,
    ) -> Option<AnyElement> {
        let editor = self.cell_editor.as_ref()?.editor.clone();
        // Column 0 of the table is the row number.
        let width = ColumnWidthConfig::Resizable(self.column_widths.widths.clone())
            .widths_to_render(cx)?
            .as_slice()
            .get(cell.column.0 + 1)
            .copied()?;

        let overlay = div()
            .debug_selector(|| "csv-cell-editor".into())
            .occlude()
            .w(width)
            .px_1()
            .bg(cx.theme().colors().editor_background)
            .border_1()
            .border_color(cx.theme().colors().border_focused)
            // Captured, so that these keys end the edit rather than act inside the editor.
            .capture_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                cx.stop_propagation();
                this.commit_and_move(Movement::Down, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Tab, window, cx| {
                cx.stop_propagation();
                this.commit_and_move(Movement::Right, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Backtab, window, cx| {
                cx.stop_propagation();
                this.commit_and_move(Movement::Left, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Cancel, window, cx| {
                cx.stop_propagation();
                this.cancel_edit(window, cx);
            }))
            .child(editor);

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .child(deferred(anchored().child(overlay)).with_priority(1))
                .into_any_element(),
        )
    }
}
