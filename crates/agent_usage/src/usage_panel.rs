//! The popover behind the status bar's usage figures: a header, one row per
//! agent on the bar, and the way into the agent manager. Layout from Orca's
//! `UsageRosterPanel.tsx` (MIT).
//!
//! The panel holds no copy of what was read: its rows are built from the store
//! the bar draws, and built again when that, the settings or a countdown's words
//! change.

use std::{cell::Cell, rc::Rc, time::Duration};

use chrono::{DateTime, Utc};
use gpui::{
    Action, DismissEvent, EventEmitter, FocusHandle, Focusable, ScrollHandle, Subscription, Task,
    WeakEntity,
};
use i18n::t;
use project::AgentId;
use settings::{AgentUsageDisplay, SettingsStore};
use ui::{PopoverMenuHandle, design_metrics::overlay, prelude::*};
use util::ResultExt as _;
use workspace::{StatusBarSettings, item::Settings as _};
use zode_actions::agent::{ManageAgents, ReviewAgentUsage};

use crate::{
    AgentUsageIndicator, Resets, SourceState,
    usage_chips::{ChipOptions, next_midnight},
    usage_countdown::next_change,
    usage_options_menu::UsageOptionsMenu,
    usage_roster::{RosterRow, roster_rows},
    usage_roster_view::{RowView, render_row},
    usage_store::resetting::use_reset_of,
};

#[path = "usage_panel_chrome.rs"]
mod chrome;
#[path = "usage_detail_view.rs"]
mod detail_view;
pub(crate) use detail_view::body as detail_body;

use chrome::divider;
use detail_view::keys::DetailItem;

/// What the keyboard can be on, in the order the arrows walk it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Refresh,
    Options,
    Row(usize),
    UsageDetails,
    ManageAccounts,
    /// Something inside the open detail.
    Detail(DetailItem),
}

pub struct UsagePanel {
    indicator: WeakEntity<AgentUsageIndicator>,
    focus_handle: FocusHandle,
    /// `None` once something the rows are built from has changed.
    rows: Option<Vec<RosterRow>>,
    selected: Option<Item>,
    /// The row whose detail stands beside the list, and what it is drawn from.
    open: Option<detail_view::Open>,
    detail: Option<detail_view::Detail>,
    /// The list of rows, to bring the selected one into view.
    scroll: ScrollHandle,
    /// The same for the detail, whose items are not its direct children.
    detail_scroll: ScrollHandle,
    /// The keys have moved in it, and what they are on is to be shown.
    detail_reveal: Rc<Cell<bool>>,
    options: PopoverMenuHandle<UsageOptionsMenu>,
    /// Builds the rows again when a countdown in them next reads differently.
    countdown: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl UsagePanel {
    pub fn new(
        indicator: WeakEntity<AgentUsageIndicator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let mut subscriptions = vec![
            // Not `on_blur`: the options menu takes the focus from within.
            cx.on_focus_out(&focus_handle, window, |_, _, _, cx| cx.emit(DismissEvent)),
            cx.observe_global::<SettingsStore>(Self::forget_rows),
        ];
        if let Some(indicator) = indicator.upgrade() {
            subscriptions.push(cx.observe(&indicator, |this, _, cx| this.forget_rows(cx)));
        }
        Self {
            indicator,
            focus_handle,
            rows: None,
            selected: None,
            open: None,
            detail: None,
            scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            detail_reveal: Rc::default(),
            options: PopoverMenuHandle::default(),
            countdown: None,
            _subscriptions: subscriptions,
        }
    }

    fn forget_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = None;
        cx.notify();
    }

    fn build_rows(&mut self, cx: &mut Context<Self>) {
        let Some(indicator) = self.indicator.upgrade() else {
            return;
        };
        let now = Utc::now();
        let indicator = indicator.read(cx);
        let store = indicator.store.read(cx);
        let settings = StatusBarSettings::get_global(cx);
        let sources = store.source_states();
        let options = ChipOptions {
            display: settings.agent_usage_display,
            percent: settings.agent_usage_percent,
            template: &settings.agent_usage_format,
            says_why: store.says_why_nothing_is_shown(),
            fetching: store.is_fetching(),
            saved: &indicator.saved_accounts,
        };
        let mut rows = roster_rows(&sources, settings, &options, now);
        for row in &mut rows {
            row.offers_refresh &= store.reads_agent(&row.agent, settings);
            row.reset = detail_view::provider_of(&row.agent)
                .and_then(|provider| store.reset_button(provider, now));
        }
        let detail = self.open.as_ref().and_then(|open| {
            detail_view::detail_of(&open.agent, &rows, &sources, store, settings, now)
        });
        // Its row is gone, and the accounts stop being read with it.
        if detail.is_none() {
            self.open = None;
        }
        self.rows = Some(rows);
        self.follow_detail(detail);
        self.wait_for_changes(&sources, now, cx);
    }

    fn wait_for_changes(
        &mut self,
        sources: &[SourceState],
        now: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        let mut instants = changes_of(sources, now);
        if let Some(detail) = &self.detail {
            instants.extend(&detail.resets);
        }
        let open = self
            .open
            .as_ref()
            .and_then(|open| sources.iter().find(|source| source.agent == open.agent));
        // The open card says how long ago it was read, to the minute.
        let aging = open
            .and_then(|source| source.fetched_at.max(source.reported_at))
            .and_then(|at| (now - at).to_std().ok())
            .map(|passed| Duration::from_millis(60_000 - (passed.as_millis() % 60_000) as u64));
        let delay = [next_change(now, &instants), aging]
            .into_iter()
            .flatten()
            .min();
        self.countdown = delay.map(|delay| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update(cx, |this, cx| this.forget_rows(cx)).log_err();
            })
        });
    }

    fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.indicator
            .update(cx, |indicator, cx| indicator.refresh_now(cx))
            .log_err();
        cx.notify();
    }

    fn refresh_row(&mut self, agent: &AgentId, cx: &mut Context<Self>) {
        self.indicator
            .update(cx, |indicator, cx| {
                indicator
                    .store
                    .update(cx, |store, cx| store.refresh_agent(agent, true, cx));
            })
            .log_err();
        cx.notify();
    }

    fn use_reset(&mut self, agent: &AgentId, window: &mut Window, cx: &mut Context<Self>) {
        let store = self
            .indicator
            .read_with(cx, |indicator, _| indicator.store.clone())
            .log_err();
        if let Some((provider, store)) = detail_view::provider_of(agent).zip(store) {
            use_reset_of(&store, provider, window, cx);
        }
    }

    fn activate(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        match item {
            Item::Detail(item) => self.press_in_detail(item, window, cx),
            Item::Refresh => self.refresh_all(cx),
            Item::Options => self.options.show(window, cx),
            // A row that asks to sign in leads there; any other opens.
            Item::Row(index) => {
                // A click on a row brings the keys back to the list.
                if matches!(self.selected, Some(Item::Detail(_))) {
                    self.selected = Some(Item::Row(index));
                }
                let Some(row) = self.rows.as_ref().and_then(|rows| rows.get(index)) else {
                    return;
                };
                if row.signs_in() {
                    self.leave_for(&ManageAgents, window, cx);
                } else {
                    let agent = row.agent.clone();
                    self.open_detail(agent, cx);
                }
            }
            Item::UsageDetails => self.leave_for(&ReviewAgentUsage, window, cx),
            Item::ManageAccounts => self.leave_for(&ManageAgents, window, cx),
        }
    }

    /// Asks the window for `action` and closes.
    fn leave_for(&self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(action.boxed_clone(), cx);
        cx.emit(DismissEvent);
    }

    /// What Enter presses. A row's detail opens with the keys inside it.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected.clone() {
            Some(Item::Row(index)) => {
                self.activate(Item::Row(index), window, cx);
                self.enter_detail(index, cx);
            }
            Some(item) => self.activate(item, window, cx),
            None => {}
        }
    }

    fn select(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.select_in_detail(step, cx) {
            return;
        }
        let rows = self.rows.as_ref().map_or(0, Vec::len);
        let items: Vec<Item> = [Item::Refresh, Item::Options]
            .into_iter()
            .chain((0..rows).map(Item::Row))
            .chain([Item::UsageDetails, Item::ManageAccounts])
            .collect();
        let last = items.len() as isize - 1;
        let at = self
            .selected
            .as_ref()
            .and_then(|selected| items.iter().position(|item| item == selected));
        let next = match at {
            Some(at) => (at as isize + step).clamp(0, last),
            None if step > 0 => 0,
            None => last,
        };
        self.selected = items.get(next as usize).cloned();
        if let Some(Item::Row(index)) = self.selected {
            self.scroll.scroll_to_item(index);
        }
        cx.notify();
    }
}

/// The instants at which time alone changes what the rows say.
fn changes_of(sources: &[SourceState], now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    // Today's spend is yesterday's from midnight on.
    let midnight = sources
        .iter()
        .any(|source| source.api_spend.is_some())
        .then(|| next_midnight(now));
    sources
        .iter()
        .flat_map(|source| {
            let retry = source.failure.as_ref().and_then(|failure| failure.retry_at);
            let lapses = source
                .resets
                .as_ref()
                .and_then(Resets::left)
                .and_then(|left| left.next_expires_at);
            source
                .windows
                .iter()
                .filter_map(|window| window.resets_at)
                .chain(retry)
                .chain(lapses)
        })
        .chain(midnight)
        .collect()
}

#[cfg(test)]
impl UsagePanel {
    fn selected_row_selector(&self) -> Option<&'static str> {
        let Some(Item::Row(index)) = self.selected else {
            return None;
        };
        let agent = self.rows.as_ref()?.get(index)?.agent.as_ref();
        Some(format!("usage-row-{agent}").leak())
    }
}

impl Focusable for UsagePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for UsagePanel {}

impl Render for UsagePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_none() {
            self.build_rows(cx);
        }
        let rem = window.rem_size();
        let viewport = window.viewport_size();
        let room = viewport.width - px(overlay::USAGE_PANEL_MARGIN);
        // With a row open the two columns share what the window leaves.
        let room = if self.detail.is_some() {
            (room - px(overlay::USAGE_DETAIL_GAP)) * 0.5
        } else {
            room
        };
        let width = rems_from_px(overlay::USAGE_PANEL_WIDTH)
            .to_pixels(rem)
            .min(room);
        let max_height = viewport.height - px(overlay::USAGE_PANEL_BOTTOM_ROOM);
        // The row's cut-offs are widths at the design's scale.
        let panel_width = width / rems_from_px(1.).to_pixels(rem);
        let settings = StatusBarSettings::get_global(cx);
        let compact = settings.agent_usage_display == AgentUsageDisplay::Compact;

        let rows = self.rows.as_deref().unwrap_or_default();
        // Which reads are under way changes without the rows changing.
        let (reading, states) = self
            .indicator
            .read_with(cx, |indicator, cx| {
                let store = indicator.store.read(cx);
                let states: Vec<(bool, bool)> = rows
                    .iter()
                    .map(|row| {
                        (
                            store.is_refreshing_agent(&row.agent),
                            store.is_reading_agent(&row.agent),
                        )
                    })
                    .collect();
                (store.is_fetching(), states)
            })
            .unwrap_or_default();
        let list: Vec<AnyElement> = rows
            .iter()
            .zip(states)
            .enumerate()
            .map(|(index, (row, (refreshing, reading)))| {
                let view = RowView {
                    row,
                    compact,
                    selected: self.selected == Some(Item::Row(index))
                        || self
                            .open
                            .as_ref()
                            .is_some_and(|open| open.agent == row.agent),
                    refreshing,
                    reading,
                    panel_width,
                };
                let agent = row.agent.clone();
                let of_reset = agent.clone();
                render_row(
                    view,
                    Box::new(cx.listener(move |this, _, window, cx| {
                        this.activate(Item::Row(index), window, cx)
                    })),
                    Box::new(cx.listener(move |this, _, _, cx| this.refresh_row(&agent, cx))),
                    Box::new(cx.listener(move |this, _, window, cx| {
                        this.use_reset(&of_reset, window, cx)
                    })),
                    cx,
                )
            })
            .collect();

        let roster = v_flex()
            .debug_selector(|| "usage-panel".to_string())
            .elevation_2(cx)
            .flex_none()
            .w(width)
            .max_h(max_height)
            .child(self.header(reading, cx))
            .child(divider(cx))
            .child(
                v_flex()
                    .id("usage-panel-rows")
                    .debug_selector(|| "usage-panel-rows".into())
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(list),
            )
            .child(divider(cx))
            .child(self.footer_link(
                Item::UsageDetails,
                "usage-panel-details",
                t("Usage details & history"),
                cx,
            ))
            .child(self.footer_link(
                Item::ManageAccounts,
                "usage-panel-accounts",
                t("Manage Accounts…"),
                cx,
            ));

        h_flex()
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select(-1, cx)))
            // Right goes into a row's detail and left comes back out.
            .on_action(cx.listener(|this, _: &menu::SelectChild, _, cx| {
                if let Some(Item::Row(index)) = this.selected {
                    this.enter_detail(index, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &menu::SelectParent, _, cx| this.leave_detail(cx)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            // Both stand on the status bar, each as high as what it says.
            .items_end()
            .gap(px(overlay::USAGE_DETAIL_GAP))
            .child(roster)
            .children(self.detail_panel(width, max_height, cx))
    }
}

#[cfg(test)]
#[path = "usage_panel_tests.rs"]
mod tests;
