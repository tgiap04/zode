use extension::{PanelEvent, TextStyle};
use gpui::{AnyElement, ClickEvent, FontWeight, IntoElement, Render, ScrollHandle};
use i18n::t;
use markdown::{MarkdownElement, MarkdownFont, MarkdownStyle};
use ui::{Checkbox, Divider, ProgressBar, SpinnerLabel, prelude::*};

use crate::drawn::{Document, DrawnElement, DrawnPart};
use crate::links::open_link;
use crate::surface::{Surface, View};

impl Render for Surface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.draw_if_stale(window, cx);
        let content = match &self.view {
            View::Waiting => Label::new(t("Waiting for the extension…"))
                .color(Color::Muted)
                .into_any_element(),
            View::Failed(message) => render_failure(message.clone(), cx),
            View::Drawn(element) => self.render_element(element, window, cx),
        };
        let scroll_handle: &ScrollHandle = &self.scroll_handle;
        v_flex()
            .size_full()
            .min_h_0()
            .when(
                self.is_slow && matches!(self.view, View::Drawn(_)),
                |this| this.child(notice(t("Waiting for the extension…"))),
            )
            .when(self.ignored_events, |this| {
                this.child(notice(t(
                    "The extension is too slow to follow. Some of what you did was left out.",
                )))
            })
            .child(
                div()
                    .id("extension-content")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_3()
                    .overflow_y_scroll()
                    .track_scroll(scroll_handle)
                    .child(content),
            )
    }
}

fn notice(text: &'static str) -> impl IntoElement {
    div().px_3().py_1().child(
        Label::new(text)
            .size(LabelSize::Small)
            .color(Color::Warning),
    )
}

fn render_failure(message: SharedString, cx: &mut Context<Surface>) -> AnyElement {
    v_flex()
        .gap_2()
        .items_start()
        .child(Label::new(t("The extension could not draw this.")).color(Color::Error))
        .child(
            Label::new(message)
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .child(
            Button::new("reload-extension-view", t("Reload"))
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
        )
        .into_any_element()
}

impl Surface {
    fn render_element(
        &self,
        element: &DrawnElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &element.part {
            DrawnPart::Text { content, style } => render_text(content.clone(), *style),
            DrawnPart::Document(document) => render_document(document, window, cx),
            DrawnPart::Button {
                id,
                label,
                primary,
                disabled,
            } => {
                let event_id = id.to_string();
                Button::new(id.clone(), label.clone())
                    .style(if *primary {
                        ButtonStyle::Filled
                    } else {
                        ButtonStyle::Outlined
                    })
                    .disabled(*disabled)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let id = event_id.clone();
                        this.send(PanelEvent::Pressed { id }, window, cx)
                    }))
                    .into_any_element()
            }
            DrawnPart::TextField {
                id,
                label,
                disabled,
            } => self.render_field(id, label.clone(), *disabled, cx),
            DrawnPart::Checkbox {
                id,
                label,
                checked,
                disabled,
            } => {
                let checked = self.toggled.get(id.as_ref()).copied().unwrap_or(*checked);
                let event_id = id.clone();
                Checkbox::new(id.clone(), checked.into())
                    .label(label.clone())
                    .disabled(*disabled)
                    .on_click(cx.listener(move |this, state: &ToggleState, window, cx| {
                        this.toggle(&event_id, state.selected(), window, cx)
                    }))
                    .into_any_element()
            }
            DrawnPart::List { numbered } => v_flex()
                .w_full()
                .gap_1()
                .children(element.children.iter().enumerate().map(|(index, child)| {
                    let marker = if *numbered {
                        format!("{}.", index + 1)
                    } else {
                        "•".to_string()
                    };
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .child(Label::new(marker).color(Color::Muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.render_element(child, window, cx)),
                        )
                }))
                .into_any_element(),
            DrawnPart::Table {
                index,
                columns,
                rows,
            } => render_table(*index, columns, rows, cx),
            DrawnPart::Progress {
                index,
                label,
                value,
            } => v_flex()
                .w_full()
                .gap_1()
                .children(
                    label
                        .clone()
                        .map(|label| Label::new(label).size(LabelSize::Small)),
                )
                .child(match value {
                    Some(value) => ProgressBar::new(("extension-progress", *index), *value, 1., cx)
                        .into_any_element(),
                    None => SpinnerLabel::new().into_any_element(),
                })
                .into_any_element(),
            DrawnPart::Separator => Divider::horizontal().into_any_element(),
            DrawnPart::Column => v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_start()
                .children(
                    element
                        .children
                        .iter()
                        .map(|child| self.render_element(child, window, cx)),
                )
                .into_any_element(),
            DrawnPart::Row => h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .children(
                    element
                        .children
                        .iter()
                        .map(|child| self.render_element(child, window, cx)),
                )
                .into_any_element(),
        }
    }

    fn render_field(
        &self,
        id: &SharedString,
        label: Option<SharedString>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(field) = self.fields.get(id.as_ref()) else {
            return div().into_any_element();
        };
        let submit_id = id.clone();
        v_flex()
            .id(id.clone())
            .flex_1()
            .min_w(px(160.))
            .max_w_full()
            .gap_1()
            .children(label.map(|label| Label::new(label).size(LabelSize::Small)))
            .map(|this| {
                if disabled {
                    this.child(
                        div()
                            .px_2()
                            .py_1()
                            .border_1()
                            .rounded_sm()
                            .border_color(cx.theme().colors().border_variant)
                            .child(
                                Label::new(field.input.read(cx).text(cx)).color(Color::Disabled),
                            ),
                    )
                } else {
                    this.child(field.input.clone()).on_action(cx.listener(
                        move |this, _: &menu::Confirm, window, cx| {
                            this.submit(&submit_id, window, cx)
                        },
                    ))
                }
            })
            .into_any_element()
    }
}

fn render_text(content: SharedString, style: TextStyle) -> AnyElement {
    let color = match style {
        TextStyle::Heading => {
            return Label::new(content)
                .size(LabelSize::Large)
                .weight(FontWeight::SEMIBOLD)
                .into_any_element();
        }
        TextStyle::Normal => Color::Default,
        TextStyle::Muted => Color::Muted,
        TextStyle::Success => Color::Success,
        TextStyle::Warning => Color::Warning,
        TextStyle::Error => Color::Error,
    };
    Label::new(content).color(color).into_any_element()
}

fn render_document(document: &Document, window: &mut Window, cx: &App) -> AnyElement {
    let link_texts = document.link_texts.clone();
    let style = MarkdownStyle::themed(MarkdownFont::Editor, window, cx);
    div()
        .w_full()
        .min_w_0()
        .child(
            MarkdownElement::new(document.markdown.clone(), style).on_url_click(
                move |destination, window, cx| open_link(&link_texts, &destination, window, cx),
            ),
        )
        .into_any_element()
}

fn render_table(
    index: usize,
    columns: &[SharedString],
    rows: &[Vec<SharedString>],
    cx: &App,
) -> AnyElement {
    let border = cx.theme().colors().border_variant;
    let cells = |texts: &[SharedString], color: Color| {
        h_flex()
            .w_full()
            .items_start()
            .border_b_1()
            .border_color(border)
            .children(texts.iter().map(|text| {
                div()
                    .flex_1()
                    .min_w(px(64.))
                    .px_2()
                    .py_1()
                    .child(Label::new(text.clone()).size(LabelSize::Small).color(color))
            }))
    };
    div()
        .id(("extension-table", index))
        .w_full()
        .overflow_x_scroll()
        .border_1()
        .border_color(border)
        .rounded_sm()
        .child(cells(columns, Color::Muted))
        .children(rows.iter().map(|row| cells(row, Color::Default)))
        .into_any_element()
}
