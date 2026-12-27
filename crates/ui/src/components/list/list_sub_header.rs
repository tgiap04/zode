use super::list_header::section_header_text;
use crate::prelude::*;
use component::{Component, ComponentScope, example_group_with_title, single_example};
use i18n::t;

#[derive(IntoElement, RegisterComponent)]
pub struct ListSubHeader {
    label: SharedString,
    start_slot: Option<IconName>,
    end_slot: Option<AnyElement>,
    inset: bool,
    selected: bool,
}

impl ListSubHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            start_slot: None,
            end_slot: None,
            inset: false,
            selected: false,
        }
    }

    pub fn left_icon(mut self, left_icon: Option<IconName>) -> Self {
        self.start_slot = left_icon;
        self
    }

    pub fn end_slot(mut self, end_slot: AnyElement) -> Self {
        self.end_slot = Some(end_slot);
        self
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }
}

impl Toggleable for ListSubHeader {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl RenderOnce for ListSubHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .flex_1()
            .w_full()
            .relative()
            .pb(DynamicSpacing::Base04.rems(cx))
            .when(self.inset, |this| this.pt(rems_from_px(6.)))
            .px(DynamicSpacing::Base02.rems(cx))
            .child(
                div()
                    .when(self.inset, |this| this.px_2())
                    .when(self.selected, |this| {
                        this.bg(cx.theme().colors().ghost_element_selected)
                    })
                    .flex()
                    .flex_1()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .gap_1()
                            .items_center()
                            .children(
                                self.start_slot.map(|i| {
                                    Icon::new(i).color(Color::Muted).size(IconSize::Small)
                                }),
                            )
                            .child(
                                Label::new(section_header_text(&self.label))
                                    .color(Color::Muted)
                                    .weight(gpui::FontWeight::SEMIBOLD)
                                    .size(LabelSize::XSmall)
                                    .truncate(),
                            ),
                    )
                    .children(self.end_slot),
            )
    }
}

impl Component for ListSubHeader {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> Option<&'static str> {
        Some(
            "A sub-header component for organizing list content into subsections with optional icons and end slots.",
        )
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> Option<AnyElement> {
        Some(
            v_flex()
                .gap_6()
                .children(vec![
                    example_group_with_title(
                        "Basic Sub-headers",
                        vec![
                            single_example(
                                "Simple",
                                ListSubHeader::new(t("Subsection")).into_any_element(),
                            ),
                            single_example(
                                "With Icon",
                                ListSubHeader::new(t("Documents"))
                                    .left_icon(Some(IconName::File))
                                    .into_any_element(),
                            ),
                            single_example(
                                "With End Slot",
                                ListSubHeader::new(t("Recent"))
                                    .end_slot(
                                        Label::new("3").color(Color::Muted).into_any_element(),
                                    )
                                    .into_any_element(),
                            ),
                        ],
                    ),
                    example_group_with_title(
                        "States",
                        vec![
                            single_example(
                                "Selected",
                                ListSubHeader::new(t("Selected"))
                                    .toggle_state(true)
                                    .into_any_element(),
                            ),
                            single_example(
                                "Inset",
                                ListSubHeader::new(t("Inset Sub-header"))
                                    .inset(true)
                                    .into_any_element(),
                            ),
                        ],
                    ),
                ])
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styles::test_support::use_appearance;
    use gpui::{AvailableSpace, TestAppContext, point, px, size};

    #[gpui::test]
    fn an_inset_header_is_as_tall_as_its_text_and_padding(cx: &mut TestAppContext) {
        cx.update(|cx| use_appearance(cx, theme::Appearance::Dark));
        let cx = cx.add_empty_window();
        cx.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(300.)),
                AvailableSpace::Definite(px(300.)),
            ),
            |_, _| {
                div()
                    .debug_selector(|| "HEADER".to_string())
                    .child(ListSubHeader::new("Recent").inset(true))
            },
        );
        let height = cx
            .debug_bounds("HEADER")
            .expect("the header is drawn")
            .size
            .height;
        assert!(
            height < px(30.),
            "6 above, 4 below and a 20px box would be 30; the text alone is shorter, got {height:?}"
        );
    }
}
