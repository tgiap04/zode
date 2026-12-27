//! What stands above and below the popover's rows: the header's buttons and the
//! ways into the agent manager. Layout from Orca's `UsageRosterPanel.tsx` and
//! `UsageOptionsMenu.tsx` (MIT).

use gpui::{Anchor, FontWeight, Stateful, point};
use i18n::t;
use ui::{PopoverMenu, Tooltip, design_metrics::overlay, prelude::*};

use super::{Item, UsagePanel};
use crate::{REFRESH_ICON, usage_options_menu::UsageOptionsMenu};

pub(super) fn divider(cx: &App) -> Div {
    // A fill: a border around nothing is not drawn.
    div()
        .flex_none()
        .w_full()
        .h_px()
        .bg(cx.theme().colors().border.opacity(0.7))
}

impl UsagePanel {
    /// A header button, outlined while the keyboard is on it.
    fn outlined(
        &self,
        item: Item,
        selector: &'static str,
        button: impl IntoElement,
        cx: &App,
    ) -> Div {
        div()
            .debug_selector(move || selector.to_string())
            .rounded(px(overlay::MENU_ITEM_RADIUS))
            .border_1()
            .border_color(if self.selected.as_ref() == Some(&item) {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            .child(button)
    }

    pub(super) fn header(&self, reading: bool, cx: &mut Context<Self>) -> Div {
        let refresh = IconButton::new("agent-usage-refresh", REFRESH_ICON)
            .icon_size(IconSize::Small)
            .icon_color(Color::Muted)
            .loading(reading)
            .tooltip(Tooltip::text(t("Refresh rate limits")))
            .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx)));
        let options = PopoverMenu::new("agent-usage-options")
            .menu(|window, cx| Some(cx.new(|cx| UsageOptionsMenu::new(window, cx))))
            .trigger_with_tooltip(
                IconButton::new("agent-usage-options-button", IconName::Sliders)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted),
                Tooltip::text(t("Usage options")),
            )
            // Beside the panel, so that the rows it changes stay in sight.
            .anchor(Anchor::TopLeft)
            .attach(Anchor::TopRight)
            .offset(point(px(overlay::USAGE_PANEL_OFFSET), px(0.)))
            .with_handle(self.options.clone());
        h_flex()
            .w_full()
            .justify_between()
            .gap(px(8.))
            .px(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_X))
            .pt(rems_from_px(overlay::USAGE_PANEL_HEADER_PADDING_TOP))
            .pb(rems_from_px(overlay::USAGE_PANEL_HEADER_PADDING_BOTTOM))
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        Label::new(t("Usage"))
                            .size(LabelSize::Custom(rems_from_px(
                                overlay::USAGE_PANEL_NAME_SIZE,
                            )))
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(t("· all agents"))
                            .size(LabelSize::Custom(rems_from_px(
                                overlay::USAGE_PANEL_STATUS_SIZE,
                            )))
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(2.))
                    .child(self.outlined(Item::Refresh, "usage-panel-refresh", refresh, cx))
                    .child(self.outlined(Item::Options, "usage-panel-options", options, cx)),
            )
    }

    /// A way into the agent manager, under the rows.
    pub(super) fn footer_link(
        &self,
        item: Item,
        selector: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let colors = cx.theme().colors();
        h_flex()
            .id(selector)
            .debug_selector(move || selector.to_string())
            .w_full()
            .justify_between()
            .px(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_X))
            .py(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_Y))
            .cursor_pointer()
            .hover(|link| link.bg(colors.element_hover))
            .when(self.selected.as_ref() == Some(&item), |link| {
                link.bg(colors.element_selected)
            })
            .child(Label::new(label).size(LabelSize::Custom(rems_from_px(
                overlay::USAGE_PANEL_NAME_SIZE,
            ))))
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.activate(item.clone(), window, cx)),
            )
    }
}
