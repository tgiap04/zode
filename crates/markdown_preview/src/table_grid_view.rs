//! How the open table is drawn: the cell being edited holds its editor, the others their text as
//! the page shows it.

use std::rc::Rc;

use editor::Editor;
use gpui::{
    AnyElement, Context, Entity, FontWeight, MouseButton, MouseDownEvent, SharedString, StyledText,
    Window, combine_highlights, relative,
};
use markdown::MarkdownStyle;
use pulldown_cmark::Alignment;
use ui::{prelude::*, right_click_menu};

use crate::markdown_preview_view::MarkdownPreviewView;
use crate::markup_hiding::mark_style;
use crate::table_cell_editor::CellSelection;
use crate::table_menu::table_menu;
use crate::table_model::CellPosition;
use crate::table_shown::{ShownCell, ShownTable};

impl MarkdownPreviewView {
    /// The grid of `table`. `editing` is the cell with its editor, and is `None` for a page that
    /// is on its way out, which takes no clicks.
    pub(crate) fn render_table(
        &self,
        table: &Rc<ShownTable>,
        editing: Option<(CellPosition, Entity<Editor>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let style = MarkdownStyle::document(window, cx);
        let base = &style.base_text_style;
        let border = cx.theme().colors().border;
        let header_background = cx.theme().colors().title_bar_background;
        let columns = table.widths.len();
        let rows = table.rows.iter().enumerate().map(|(row, cells)| {
            let cells = cells.iter().enumerate().map(|(column, shown)| {
                let position = CellPosition { row, column };
                let index = row * columns + column;
                let editor = editing
                    .as_ref()
                    .filter(|(cell, _)| *cell == position)
                    .map(|(_, editor)| editor.clone());
                let text = if shown.text.is_empty() {
                    // An empty cell still needs the height of a line to be clicked.
                    SharedString::from("\u{a0}")
                } else {
                    shown.text.clone()
                };
                let marks = shown
                    .marks
                    .iter()
                    .map(|(range, mark)| (range.clone(), mark_style(*mark, &style)));
                let highlights = combine_highlights(marks, []).collect::<Vec<_>>();
                let text = StyledText::new(text).with_highlights(highlights);
                let layout = text.layout().clone();
                let hidden = shown.hidden.clone();
                let cell = div()
                    .id(("markdown-cell", index))
                    .debug_selector(move || format!("markdown-cell-{row}-{column}"))
                    .flex()
                    .flex_col()
                    .w(relative(
                        table.widths.get(column).copied().unwrap_or_default(),
                    ))
                    .min_w(rems(4.))
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .when(row == 0, |cell| {
                        cell.bg(header_background).font_weight(FontWeight::SEMIBOLD)
                    })
                    .map(|cell| match table.alignments.get(column) {
                        Some(Alignment::Center) => cell.text_center(),
                        Some(Alignment::Right) => cell.text_right(),
                        _ => cell,
                    });
                let content = div().w_full().px_2().py_1();
                if let Some(editor) = editor {
                    return cell
                        // A press beside the text must not take the focus off the cell.
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .child(content.child(editor))
                        .into_any_element();
                }
                let content = content.child(text);
                if editing.is_none() {
                    return cell.child(content).into_any_element();
                }
                let view = cx.weak_entity();
                cell.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        let offset = layout
                            .index_for_position(event.position)
                            .unwrap_or_else(|closest| closest);
                        let offset = ShownCell::source_offset(&hidden, offset);
                        window.focus(&this.focus_handle, cx);
                        this.focus_cell(position, CellSelection::At(offset), window, cx);
                    }),
                )
                .child(
                    right_click_menu(("markdown-cell-menu", index))
                        .trigger(move |_, _, _| content)
                        .menu(move |window, cx| {
                            table_menu(view.clone(), position, columns, None, window, cx)
                        }),
                )
                .into_any_element()
            });
            div().flex().flex_row().w_full().children(cells)
        });
        div()
            .id("markdown-table-grid")
            .flex()
            .flex_col()
            .w_full()
            .mb_2()
            .overflow_x_scroll()
            .border_t_1()
            .border_l_1()
            .border_color(border)
            .font_family(base.font_family.clone())
            .text_size(base.font_size)
            .line_height(base.line_height)
            .text_color(base.color)
            .children(rows)
            .into_any_element()
    }
}
