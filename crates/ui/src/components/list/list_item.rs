use std::sync::Arc;

use component::{Component, ComponentScope, example_group_with_title, single_example};
use gpui::{AnyElement, AnyView, ClickEvent, Hsla, MouseButton, MouseDownEvent, Pixels, px};
use i18n::t;
use smallvec::SmallVec;

use crate::design_metrics::{overlay, row as metrics};
use crate::{Disclosure, inset_ring, prelude::*};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum ListItemSpacing {
    #[default]
    Dense,
    ExtraDense,
    Sparse,
}

#[derive(Default)]
enum EndSlotVisibility {
    #[default]
    Always,
    OnHover,
    SwapOnHover(AnyElement),
}

#[derive(IntoElement, RegisterComponent)]
pub struct ListItem {
    id: ElementId,
    group_name: Option<SharedString>,
    disabled: bool,
    selected: bool,
    spacing: ListItemSpacing,
    indent_level: usize,
    indent_step_size: Pixels,
    /// A slot for content that appears before the children, like an icon or avatar.
    start_slot: Option<AnyElement>,
    /// A slot for content that appears after the children, usually on the other side of the header.
    /// This might be a button, a disclosure arrow, a face pile, etc.
    end_slot: Option<AnyElement>,
    end_slot_visibility: EndSlotVisibility,
    toggle: Option<bool>,
    inset: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
    on_toggle: Option<Arc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>>,
    on_secondary_mouse_down: Option<Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>>,
    children: SmallVec<[AnyElement; 2]>,
    selectable: bool,
    always_show_disclosure_icon: bool,
    outlined: bool,
    rounded: bool,
    overflow_x: bool,
    focused: Option<bool>,
    docked_right: bool,
    height: Option<DefiniteLength>,
    radius: Option<Pixels>,
    menu_height: Option<Rems>,
}

impl ListItem {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            group_name: None,
            disabled: false,
            selected: false,
            spacing: ListItemSpacing::Dense,
            indent_level: 0,
            indent_step_size: px(metrics::TREE_INDENT),
            start_slot: None,
            end_slot: None,
            end_slot_visibility: EndSlotVisibility::default(),
            toggle: None,
            inset: false,
            on_click: None,
            on_secondary_mouse_down: None,
            on_toggle: None,
            on_hover: None,
            tooltip: None,
            children: SmallVec::new(),
            selectable: true,
            always_show_disclosure_icon: false,
            outlined: false,
            rounded: false,
            overflow_x: false,
            focused: None,
            docked_right: false,
            height: None,
            radius: None,
            menu_height: None,
        }
    }

    pub fn group_name(mut self, group_name: impl Into<SharedString>) -> Self {
        self.group_name = Some(group_name.into());
        self
    }

    pub fn spacing(mut self, spacing: ListItemSpacing) -> Self {
        self.spacing = spacing;
        self
    }

    pub fn selectable(mut self, has_hover: bool) -> Self {
        self.selectable = has_hover;
        self
    }

    pub fn always_show_disclosure_icon(mut self, show: bool) -> Self {
        self.always_show_disclosure_icon = show;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(handler));
        self
    }

    pub fn on_secondary_mouse_down(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_secondary_mouse_down = Some(Box::new(handler));
        self
    }

    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    pub fn inset(mut self, inset: bool) -> Self {
        self.inset = inset;
        self
    }

    pub fn indent_level(mut self, indent_level: usize) -> Self {
        self.indent_level = indent_level;
        self
    }

    pub fn indent_step_size(mut self, indent_step_size: Pixels) -> Self {
        self.indent_step_size = indent_step_size;
        self
    }

    pub fn toggle(mut self, toggle: impl Into<Option<bool>>) -> Self {
        self.toggle = toggle.into();
        self
    }

    pub fn on_toggle(
        mut self,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Arc::new(on_toggle));
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, start_slot: impl Into<Option<E>>) -> Self {
        self.start_slot = start_slot.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, end_slot: impl Into<Option<E>>) -> Self {
        self.end_slot = end_slot.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot_on_hover<E: IntoElement>(mut self, end_slot_on_hover: E) -> Self {
        self.end_slot_visibility =
            EndSlotVisibility::SwapOnHover(end_slot_on_hover.into_any_element());
        self
    }

    pub fn show_end_slot_on_hover(mut self) -> Self {
        self.end_slot_visibility = EndSlotVisibility::OnHover;
        self
    }

    pub fn outlined(mut self) -> Self {
        self.outlined = true;
        self
    }

    pub fn rounded(mut self) -> Self {
        self.rounded = true;
        self
    }

    pub fn overflow_x(mut self) -> Self {
        self.overflow_x = true;
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = Some(focused);
        self
    }

    pub fn docked_right(mut self, docked_right: bool) -> Self {
        self.docked_right = docked_right;
        self
    }

    pub fn height(mut self, height: impl Into<DefiniteLength>) -> Self {
        self.height = Some(height.into());
        self
    }

    /// Draws the row the way a menu or palette item is drawn: at least `height`
    /// tall, with corner `radius` (both in pixels), filling the width its container
    /// leaves after its own padding, with the design's 10px of room either side of
    /// the content. Content taller than `height` grows the row rather than being
    /// clipped. Only meaningful together with [`inset`](Self::inset).
    pub fn menu_entry(mut self, height: f32, radius: f32) -> Self {
        self.menu_height = Some(rems_from_px(height));
        self.radius = Some(px(radius));
        self
    }
}

impl Disableable for ListItem {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Toggleable for ListItem {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for ListItem {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

/// The colours a row draws: the fill under the pointer, while pressed, and when
/// selected, and the ring that goes round a selected row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RowColors {
    pub hover: Hsla,
    pub active: Hsla,
    pub selected: Hsla,
    pub ring: Hsla,
}

impl RowColors {
    pub(crate) fn resolve(cx: &App) -> Self {
        let colors = cx.theme().colors();
        Self {
            hover: colors.ghost_element_hover,
            active: colors.ghost_element_active,
            selected: colors.ghost_element_selected,
            ring: colors.border_selected,
        }
    }
}

impl RenderOnce for ListItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let row = RowColors::resolve(cx);
        let radius = self.radius.unwrap_or(px(metrics::RADIUS));
        let shows_selection = self.selected && self.selectable && !self.disabled;
        h_flex()
            .id(self.id)
            .when_some(self.group_name, |this, group| this.group(group))
            .w_full()
            .when_some(self.height, |this, height| this.h(height))
            .when_some(self.menu_height, |this, height| this.min_h(height))
            .relative()
            // When an item is inset draw the indent spacing outside of the item
            .when(self.inset, |this| {
                this.ml(self.indent_level as f32 * self.indent_step_size)
                    .when(self.menu_height.is_none(), |this| {
                        this.px(DynamicSpacing::Base04.rems(cx))
                    })
            })
            .when(!self.inset, |this| {
                this.when_some(self.focused, |this, focused| {
                    if focused && !self.disabled {
                        this.border_1()
                            .when(self.docked_right, |this| this.border_r_2())
                            .border_color(cx.theme().colors().border_focused)
                    } else {
                        this.border_1()
                    }
                })
                .when(self.selectable && !self.disabled, |this| {
                    this.hover(|style| style.bg(row.hover))
                        .active(|style| style.bg(row.active))
                        .rounded(radius)
                        .when(self.selected, |this| this.bg(row.selected))
                })
                .when(shows_selection, |this| {
                    this.child(inset_ring(row.ring, radius))
                })
            })
            .when(self.rounded, |this| this.rounded(radius))
            .when_some(self.on_hover, |this, on_hover| this.on_hover(on_hover))
            .child(
                h_flex()
                    .id("inner_list_item")
                    .group("list_item")
                    .w_full()
                    .relative()
                    .gap_1()
                    .map(|this| {
                        if let Some(height) = self.menu_height {
                            this.min_h(height)
                                .px(rems_from_px(overlay::MENU_ITEM_PADDING_X))
                        } else {
                            this.px(DynamicSpacing::Base06.rems(cx))
                        }
                    })
                    .map(|this| match self.spacing {
                        ListItemSpacing::Dense => this,
                        ListItemSpacing::ExtraDense => this.py_neg_px(),
                        ListItemSpacing::Sparse => this.py_1(),
                    })
                    .when(self.inset, |this| {
                        this.when_some(self.focused, |this, focused| {
                            if focused && !self.disabled {
                                this.border_1()
                                    .border_color(cx.theme().colors().border_focused)
                            } else {
                                this.border_1()
                            }
                        })
                        .when(self.selectable && !self.disabled, |this| {
                            this.hover(|style| style.bg(row.hover))
                                .active(|style| style.bg(row.active))
                                .when(self.selected, |this| this.bg(row.selected))
                        })
                        .when(shows_selection, |this| {
                            this.child(inset_ring(row.ring, radius))
                        })
                    })
                    .when_some(
                        self.on_click.filter(|_| !self.disabled),
                        |this, on_click| this.cursor_pointer().on_click(on_click),
                    )
                    .when(self.outlined, |this| {
                        this.border_1()
                            .border_color(cx.theme().colors().border)
                            .rounded(radius)
                            .overflow_hidden()
                    })
                    .when_some(self.on_secondary_mouse_down, |this, on_mouse_down| {
                        this.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                            (on_mouse_down)(event, window, cx)
                        })
                    })
                    .when_some(self.tooltip, |this, tooltip| this.tooltip(tooltip))
                    .map(|this| {
                        if self.inset {
                            this.rounded(radius)
                        } else {
                            // When an item is not inset draw the indent spacing inside of the item
                            this.ml(self.indent_level as f32 * self.indent_step_size)
                        }
                    })
                    .children(self.toggle.map(|is_open| {
                        div()
                            .flex()
                            .absolute()
                            .left(px(-metrics::TREE_INDENT))
                            .when(is_open && !self.always_show_disclosure_icon, |this| {
                                this.visible_on_hover("")
                            })
                            .child(
                                Disclosure::new("toggle", is_open)
                                    .on_toggle_expanded(self.on_toggle),
                            )
                    }))
                    .child(
                        h_flex()
                            .flex_grow()
                            .flex_shrink_0()
                            .flex_basis(relative(0.25))
                            .gap(DynamicSpacing::Base06.rems(cx))
                            .map(|list_content| {
                                if self.overflow_x {
                                    list_content
                                } else {
                                    list_content.overflow_hidden()
                                }
                            })
                            .children(self.start_slot)
                            .children(self.children),
                    )
                    .when(self.end_slot.is_some(), |this| this.justify_between())
                    .when_some(self.end_slot, |this, end_slot| {
                        this.child(match self.end_slot_visibility {
                            EndSlotVisibility::Always => {
                                h_flex().flex_shrink().overflow_hidden().child(end_slot)
                            }
                            EndSlotVisibility::OnHover => h_flex()
                                .flex_shrink()
                                .overflow_hidden()
                                .visible_on_hover("list_item")
                                .child(end_slot),
                            EndSlotVisibility::SwapOnHover(hover_slot) => h_flex()
                                .relative()
                                .flex_shrink()
                                .child(h_flex().visible_on_hover("list_item").child(hover_slot))
                                .child(
                                    h_flex()
                                        .absolute()
                                        .inset_0()
                                        .justify_end()
                                        .overflow_hidden()
                                        .group_hover("list_item", |this| this.invisible())
                                        .child(end_slot),
                                ),
                        })
                    }),
            )
    }
}

impl Component for ListItem {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> Option<&'static str> {
        Some(
            "A flexible list item component with support for icons, actions, disclosure toggles, and hierarchical display.",
        )
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> Option<AnyElement> {
        Some(
            v_flex()
                .gap_6()
                .children(vec![
                    example_group_with_title(
                        "Basic List Items",
                        vec![
                            single_example(
                                "Simple",
                                ListItem::new("simple")
                                    .child(Label::new(t("Simple list item")))
                                    .into_any_element(),
                            ),
                            single_example(
                                "With Icon",
                                ListItem::new("with_icon")
                                    .start_slot(Icon::new(IconName::File))
                                    .child(Label::new(t("List item with icon")))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Selected",
                                ListItem::new("selected")
                                    .toggle_state(true)
                                    .start_slot(Icon::new(IconName::Check))
                                    .child(Label::new(t("Selected item")))
                                    .into_any_element(),
                            ),
                        ],
                    ),
                    example_group_with_title(
                        "List Item Spacing",
                        vec![
                            single_example(
                                "Dense",
                                ListItem::new("dense")
                                    .spacing(ListItemSpacing::Dense)
                                    .child(Label::new(t("Dense spacing")))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Extra Dense",
                                ListItem::new("extra_dense")
                                    .spacing(ListItemSpacing::ExtraDense)
                                    .child(Label::new(t("Extra dense spacing")))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Sparse",
                                ListItem::new("sparse")
                                    .spacing(ListItemSpacing::Sparse)
                                    .child(Label::new(t("Sparse spacing")))
                                    .into_any_element(),
                            ),
                        ],
                    ),
                    example_group_with_title(
                        "With Slots",
                        vec![
                            single_example(
                                "End Slot",
                                ListItem::new("end_slot")
                                    .child(Label::new(t("Item with end slot")))
                                    .end_slot(Icon::new(IconName::ChevronRight))
                                    .into_any_element(),
                            ),
                            single_example(
                                "With Toggle",
                                ListItem::new("with_toggle")
                                    .toggle(Some(true))
                                    .child(Label::new(t("Expandable item")))
                                    .into_any_element(),
                            ),
                        ],
                    ),
                    example_group_with_title(
                        "States",
                        vec![
                            single_example(
                                "Disabled",
                                ListItem::new("disabled")
                                    .disabled(true)
                                    .child(Label::new(t("Disabled item")))
                                    .into_any_element(),
                            ),
                            single_example(
                                "Non-selectable",
                                ListItem::new("non_selectable")
                                    .selectable(false)
                                    .child(Label::new(t("Non-selectable item")))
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
    use gpui::TestAppContext;
    use theme::ActiveTheme;

    use super::*;
    use crate::styles::test_support::{APPEARANCES, use_appearance};

    /// Design section 1.6: a selected row is the raised fill with a one-pixel ring
    /// in the control border; hover is the raised fill alone.
    #[gpui::test]
    fn a_selected_row_is_raised_and_ringed_in_the_control_border(cx: &mut TestAppContext) {
        for appearance in APPEARANCES {
            cx.update(|cx| {
                use_appearance(cx, appearance);
                let colors = cx.theme().colors().clone();
                let row = RowColors::resolve(cx);
                assert_eq!(
                    row.selected, colors.ghost_element_selected,
                    "{appearance:?}"
                );
                assert_eq!(row.ring, colors.border_selected, "{appearance:?}");
                assert_eq!(row.hover, colors.ghost_element_hover, "{appearance:?}");
                assert_eq!(row.active, colors.ghost_element_active, "{appearance:?}");
            });
        }
    }

    #[test]
    fn rows_are_indented_sixteen_pixels_a_level() {
        assert_eq!(ListItem::new("row").indent_step_size, px(16.));
    }
}
