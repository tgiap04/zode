//! The line under the table: how much there is of it, and what splits it into columns.

use gpui::{Context, Window};
use i18n::{t, tr};
use ui::{ContextMenu, IconPosition, PopoverMenu, div, prelude::*};
use util::ResultExt as _;

use crate::{CsvPreviewView, delimiter::Delimiter};

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

impl CsvPreviewView {
    /// The header is not counted as a row.
    pub(crate) fn count_label(&self) -> String {
        let mut rows = counted(self.engine.contents.rows.len(), "row");
        if self.engine.is_filtered() {
            let shown = self.engine.d2d_mapping().visible_row_count();
            rows = tr!("{shown} of {rows}", shown, rows);
        }
        let columns = counted(self.engine.contents.number_of_cols, "column");
        format!("{rows} · {columns}")
    }

    pub(crate) fn render_footer(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .debug_selector(|| "csv-footer".into())
            .pt_2()
            .gap_2()
            .justify_between()
            .text_ui_sm(cx)
            .text_color(cx.theme().colors().text_muted)
            .child(self.count_label())
            .child(self.render_delimiter_picker(cx))
    }

    fn render_delimiter_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let chosen = self.chosen_delimiter;
        let automatic = match chosen {
            // What the file would be split by is not known while another one is in use.
            Some(_) => t("Auto").to_string(),
            None => tr!(
                "Auto ({label})",
                label = self.engine.contents.delimiter.label()
            ),
        };
        let label = chosen.map_or_else(|| automatic.clone(), |chosen| chosen.label().to_string());
        let view = cx.entity().downgrade();

        div().debug_selector(|| "csv-delimiter".into()).child(
            PopoverMenu::new("csv-delimiter")
                .trigger(
                    Button::new("csv-delimiter-trigger", tr!("Delimiter: {label}", label))
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Compact),
                )
                .menu(move |window: &mut Window, cx| {
                    let view = view.clone();
                    let automatic = automatic.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        let choices =
                            std::iter::once(None).chain(Delimiter::PICKABLE.into_iter().map(Some));
                        for choice in choices {
                            let view = view.clone();
                            let name = choice.map_or_else(
                                || automatic.clone(),
                                |delimiter| delimiter.label().to_string(),
                            );
                            menu = menu.toggleable_entry(
                                name,
                                choice == chosen,
                                IconPosition::End,
                                None,
                                move |window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.pick_delimiter(choice, window, cx);
                                    })
                                    .log_err();
                                },
                            );
                        }
                        menu
                    }))
                }),
        )
    }
}
