//! The keys inside an open detail: its controls and accounts are items, walked
//! and pressed like the rows of the list, as in Orca's menu.

use std::{cell::Cell, rc::Rc};

use agent_toolkit::accounts::Provider;
use gpui::{AnyElement, Bounds, EntityId, ScrollHandle, canvas, point};
use settings::AgentUsagePercent;
use ui::{design_metrics::overlay, prelude::*};
use workspace::{StatusBarSettings, item::Settings as _};
use zode_actions::agent::ManageAgents;

use super::{Detail, UsagePanel};
use crate::{
    usage_account_list::{AccountList, Group},
    usage_options_menu::{Choice, write},
    usage_panel::Item,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::usage_panel) enum DetailItem {
    Refresh,
    /// Which side of a quota the figures state.
    Unit,
    /// Uses a reset of the account, once the question is answered.
    Reset,
    Account(Option<String>),
    /// The button of an account whose row does something else.
    SignIn(Option<String>),
    /// Into the agent manager.
    Footer,
}

impl Detail {
    /// What the keys can be on, from the top down.
    pub(super) fn items(&self) -> Vec<DetailItem> {
        let mut items = Vec::new();
        if self.offers_refresh {
            items.push(DetailItem::Refresh);
        }
        if self.card.updated.is_some() && self.card.offers_unit {
            items.push(DetailItem::Unit);
        }
        if self.reset.as_ref().is_some_and(|reset| !reset.busy) {
            items.push(DetailItem::Reset);
        }
        let Some(accounts) = &self.accounts else {
            return items;
        };
        if let AccountList::Rows(rows) = &accounts.list {
            // The account in use has nothing to press.
            for row in rows.iter().filter(|row| !row.active) {
                items.push(DetailItem::Account(row.id.clone()));
                if row.sign_in && row.group == Group::Unavailable {
                    items.push(DetailItem::SignIn(row.id.clone()));
                }
            }
        }
        items.push(DetailItem::Footer);
        items
    }

    /// Where the account `id` stands, and whether pressing it asks to sign in.
    fn account(&self, id: Option<&str>) -> Option<(Provider, bool)> {
        let accounts = self.accounts.as_ref()?;
        let AccountList::Rows(rows) = &accounts.list else {
            return None;
        };
        let row = rows.iter().find(|row| row.id.as_deref() == id)?;
        Some((accounts.provider, row.group == Group::SignedOut))
    }
}

impl UsagePanel {
    fn detail_item(&self) -> Option<&DetailItem> {
        match &self.selected {
            Some(Item::Detail(item)) => Some(item),
            _ => None,
        }
    }

    fn row_of_open_detail(&self) -> Option<Item> {
        let open = self.open.as_ref()?;
        let rows = self.rows.as_ref()?;
        let index = rows.iter().position(|row| row.agent == open.agent)?;
        Some(Item::Row(index))
    }

    fn select_item(&mut self, item: DetailItem, cx: &mut Context<Self>) {
        self.detail_reveal.set(true);
        self.selected = Some(Item::Detail(item));
        cx.notify();
    }

    /// Opens the detail of the row at `index` and puts the keys on the first
    /// thing in it. A row that asks to sign in has none.
    pub(in crate::usage_panel) fn enter_detail(&mut self, index: usize, cx: &mut Context<Self>) {
        // Opening a row leaves them to be built again.
        if self.rows.is_none() {
            self.build_rows(cx);
        }
        let Some(row) = self.rows.as_ref().and_then(|rows| rows.get(index)) else {
            return;
        };
        if row.signs_in() {
            return;
        }
        let agent = row.agent.clone();
        self.open_detail(agent, cx);
        if self.rows.is_none() {
            self.build_rows(cx);
        }
        if let Some(first) = self
            .detail
            .as_ref()
            .and_then(|detail| detail.items().into_iter().next())
        {
            self.select_item(first, cx);
        }
    }

    /// Puts the keys back on the row whose detail is open.
    pub(in crate::usage_panel) fn leave_detail(&mut self, cx: &mut Context<Self>) {
        if self.detail_item().is_some() {
            self.selected = self.row_of_open_detail();
            cx.notify();
        }
    }

    /// Moves `step` items within the detail, stopping at either end. `false`
    /// while the keys are on the list.
    pub(in crate::usage_panel) fn select_in_detail(
        &mut self,
        step: isize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(selected) = self.detail_item() else {
            return false;
        };
        let items = self.detail.as_ref().map_or_else(Vec::new, Detail::items);
        let at = items.iter().position(|item| item == selected).unwrap_or(0);
        let next = at
            .saturating_add_signed(step)
            .min(items.len().saturating_sub(1));
        if let Some(item) = items.into_iter().nth(next) {
            self.select_item(item, cx);
        }
        true
    }

    /// Takes up `detail`, built afresh, keeping the keys where they were: on
    /// the same thing, or on what now stands in its place.
    pub(in crate::usage_panel) fn follow_detail(&mut self, detail: Option<Detail>) {
        if let Some(selected) = self.detail_item() {
            let items = detail.as_ref().map_or_else(Vec::new, Detail::items);
            if !items.contains(selected) {
                let at = self
                    .detail
                    .as_ref()
                    .and_then(|before| before.items().iter().position(|item| item == selected))
                    .unwrap_or(0);
                let stand_in = items.get(at.min(items.len().saturating_sub(1))).cloned();
                self.selected = stand_in
                    .map(Item::Detail)
                    .or_else(|| detail.as_ref().and_then(|_| self.row_of_open_detail()));
            }
        }
        self.detail = detail;
    }

    pub(in crate::usage_panel) fn press_in_detail(
        &mut self,
        item: DetailItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = &self.detail else {
            return;
        };
        match item {
            DetailItem::Refresh => {
                let agent = detail.card.agent.clone();
                self.refresh_row(&agent, cx);
            }
            DetailItem::Reset => {
                let agent = detail.card.agent.clone();
                self.use_reset(&agent, window, cx);
            }
            DetailItem::Unit => {
                let other = match StatusBarSettings::get_global(cx).agent_usage_percent {
                    AgentUsagePercent::Used => AgentUsagePercent::Remaining,
                    AgentUsagePercent::Remaining => AgentUsagePercent::Used,
                };
                write(Choice::Show(other), cx);
            }
            DetailItem::Account(id) => match detail.account(id.as_deref()) {
                Some((_, true)) => self.leave_for(&ManageAgents, window, cx),
                Some((provider, false)) => self.choose_account(provider, id, cx),
                None => {}
            },
            DetailItem::SignIn(_) | DetailItem::Footer => self.leave_for(&ManageAgents, window, cx),
        }
    }

    /// `element`, marked while the keys are on `item` and brought into view
    /// when they get there.
    pub(super) fn keyed(
        &self,
        item: DetailItem,
        name: String,
        element: impl IntoElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected = self.detail_item() == Some(&item);
        div()
            .when(selected, |wrapper| {
                wrapper
                    .debug_selector(move || format!("usage-detail-at-{name}"))
                    .relative()
                    .rounded(px(overlay::MENU_ITEM_RADIUS))
                    .bg(cx.theme().colors().element_selected)
                    .child(revealing(
                        self.detail_scroll.clone(),
                        self.detail_reveal.clone(),
                        cx.entity_id(),
                    ))
            })
            .child(element)
            .into_any_element()
    }
}

/// Laid over the item the keys have just reached: scrolls `scroll` no further
/// than it takes to show the whole of it.
fn revealing(scroll: ScrollHandle, due: Rc<Cell<bool>>, view: EntityId) -> impl IntoElement {
    canvas(
        move |item: Bounds<Pixels>, window, cx| {
            if !due.replace(false) {
                return;
            }
            let within = scroll.bounds();
            let by = if item.top() < within.top() {
                within.top() - item.top()
            } else {
                (within.bottom() - item.bottom()).min(px(0.))
            };
            if by != px(0.) {
                let offset = scroll.offset();
                scroll.set_offset(point(offset.x, offset.y + by));
                window.defer(cx, move |_, cx| cx.notify(view));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}
