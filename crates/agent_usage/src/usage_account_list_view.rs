//! The saved accounts under a Claude or Codex card. Layout from Orca's
//! `AccountSwitchList.tsx` and `AccountSwitchRowItem.tsx` (MIT).

use agent_toolkit::accounts::Provider;
use gpui::{AnyElement, ClickEvent, MouseButton};
use i18n::t;
use settings::AgentUsagePercent;
use ui::{ButtonLike, design_metrics::overlay, prelude::*};
use workspace::{StatusBarSettings, item::Settings as _};
use zode_actions::agent::ManageAgents;

use super::{Accounts, UsagePanel, keys::DetailItem, note, section};
use crate::{
    usage_account_gauge::render_gauge,
    usage_account_list::{AccountList, AccountRow, Group},
    usage_roster_metrics::text,
    usage_roster_view::pulsing_as,
};

impl UsagePanel {
    fn account_row(
        &self,
        provider: Provider,
        index: usize,
        row: &AccountRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors().clone();
        let selector = format!("usage-account-{}", row.label);
        let id = row.id.clone();
        let (active, signed_out) = (row.active, row.group == Group::SignedOut);
        let gauge = row.gauge.as_ref().map(|gauge| {
            let name = row.id.as_deref().unwrap_or("system");
            pulsing_as(
                format!("usage-gauge-pulsing-{name}"),
                row.refreshing,
                div().w_full().child(render_gauge(name, gauge, cx)),
            )
        });
        let sign_in = row.sign_in.then(|| {
            let button = div()
                .flex_none()
                // A press here is not a press of the row.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    ButtonLike::new(("usage-account-sign-in", index))
                        .style(ButtonStyle::Outlined)
                        .child(Label::new(t("Sign in")).size(LabelSize::XSmall))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.leave_for(&ManageAgents, window, cx);
                        })),
                );
            // Claude's signed-out row leads where its button does.
            if signed_out {
                button.into_any_element()
            } else {
                let item = DetailItem::SignIn(row.id.clone());
                self.keyed(item, format!("sign-in-{}", row.label), button, cx)
            }
        });
        let element = h_flex()
            .id(("usage-account", index))
            .debug_selector(move || selector)
            .w_full()
            .gap(px(8.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(overlay::MENU_ITEM_RADIUS))
            .when(!active, |element| {
                element
                    .cursor_pointer()
                    .hover(|element| element.bg(colors.element_hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if signed_out {
                            this.leave_for(&ManageAgents, window, cx);
                        } else {
                            this.choose_account(provider, id.clone(), cx);
                        }
                    }))
            })
            .child(
                h_flex()
                    .flex_none()
                    .w(rems_from_px(overlay::USAGE_PANEL_ICON_BOX))
                    .when(active, |check| {
                        check.child(Icon::new(IconName::Check).size(IconSize::XSmall))
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(text(row.label.clone(), overlay::USAGE_PANEL_VALUE_SIZE).truncate())
                    .children(row.detail.clone().map(|detail| note(detail).truncate())),
            )
            .children(gauge.map(|gauge| {
                div()
                    .flex_none()
                    .w(relative(0.5))
                    .max_w(rems_from_px(overlay::USAGE_GAUGE_WIDTH))
                    .child(gauge)
            }))
            .children(sign_in);
        let item = DetailItem::Account(row.id.clone());
        self.keyed(item, format!("account-{}", row.label), element, cx)
    }

    pub(super) fn account_section(&self, accounts: &Accounts, cx: &mut Context<Self>) -> Div {
        let side = match StatusBarSettings::get_global(cx).agent_usage_percent {
            AgentUsagePercent::Used => t("Used"),
            AgentUsagePercent::Remaining => t("Left"),
        };
        let mut list = section()
            .debug_selector(|| "usage-account-list".into())
            .gap(px(2.));
        let link = match &accounts.list {
            AccountList::AddAnother => t("Add another account…"),
            AccountList::Rows(rows) => {
                list = list.child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .child(note(t("Accounts")))
                        .child(note(side)),
                );
                let mut group = Group::Listed;
                for (index, row) in rows.iter().enumerate() {
                    if row.group != group {
                        group = row.group;
                        let heading = if group == Group::SignedOut {
                            t("Signed out")
                        } else {
                            t("Usage unavailable")
                        };
                        list = list.child(note(heading));
                    }
                    list = list.child(self.account_row(accounts.provider, index, row, cx));
                }
                t("Manage Accounts…")
            }
        };
        let footer = Button::new("usage-detail-accounts", link)
            .label_size(LabelSize::Small)
            .full_width()
            .on_click(cx.listener(|this, _, window, cx| this.leave_for(&ManageAgents, window, cx)));
        list.child(self.keyed(DetailItem::Footer, "accounts".into(), footer, cx))
    }
}
