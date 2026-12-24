use std::time::Instant;

use editor::actions::{Copy, Redo, Undo};
use ui::{div, prelude::*};

use crate::{
    CsvPreviewView, MoveColumnLeft, MoveColumnRight, MoveRowDown, MoveRowUp, can_add_column,
    settings::FontType, table_writes::TableOperation,
};

impl Render for CsvPreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.restore_focus) {
            window.focus(&self.focus_handle, cx);
        }
        if std::mem::take(&mut self.reveal_selection) {
            self.scroll_to_selection(window, cx);
        }
        let theme = cx.theme();

        self.performance_metrics.rendered_indices.clear();
        let render_prep_start = Instant::now();
        let table_with_settings = v_flex()
            .size_full()
            .p_4()
            .bg(theme.colors().editor_background)
            .track_focus(&self.focus_handle)
            .key_context("CsvPreview")
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_action(cx.listener(Self::handle_cancel))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy_selection(cx)))
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.undo(window, cx)))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.redo(window, cx)))
            .on_action(cx.listener(|this, _: &MoveRowUp, window, cx| {
                this.move_selected(TableOperation::MoveRowUp, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveRowDown, window, cx| {
                this.move_selected(TableOperation::MoveRowDown, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveColumnLeft, window, cx| {
                this.move_selected(TableOperation::MoveColumnLeft, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveColumnRight, window, cx| {
                this.move_selected(TableOperation::MoveColumnRight, window, cx)
            }))
            .child(self.render_filter_field(cx))
            .children(self.render_hidden_columns_notice(cx))
            .child({
                if self.engine.contents.number_of_cols == 0 {
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .h_32()
                        .text_ui(cx)
                        .map(|div| match self.settings.font_type {
                            FontType::Ui => div.font_ui(cx),
                            FontType::Monospace => div.font_buffer(cx),
                        })
                        .text_color(cx.theme().colors().text_muted)
                        .child("No CSV content to display")
                        .into_any_element()
                } else {
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .child(self.create_table(&self.column_widths.widths, cx))
                        .into_any_element()
                }
            })
            .child(self.render_footer(cx));

        let render_prep_duration = render_prep_start.elapsed();
        self.performance_metrics.timings.insert(
            "render_prep",
            (render_prep_duration, std::time::Instant::now()),
        );

        div()
            .relative()
            .w_full()
            .h_full()
            .child(table_with_settings)
            .children(self.render_context_menu())
    }
}

impl CsvPreviewView {
    fn render_hidden_columns_notice(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let (shown, total) = (
            self.shown_column_count(),
            self.engine.contents.number_of_cols,
        );
        (!can_add_column(total)).then(|| {
            let notice = if shown < total {
                format!(
                    "Showing the first {shown} of {total} columns. Open the file as text to see the rest or to add a column."
                )
            } else {
                format!(
                    "The table shows no more than {shown} columns. Open the file as text to add another."
                )
            };
            div()
                .debug_selector(|| "csv-hidden-columns".into())
                .pb_2()
                .text_ui(cx)
                .text_color(cx.theme().colors().text_muted)
                .child(notice)
        })
    }
}
