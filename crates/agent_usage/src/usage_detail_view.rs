//! The detail of one row beside the list: the agent's card and, for Claude and
//! Codex, the saved accounts. Layout from Orca's `ProviderIdentityCard.tsx`,
//! `ProviderPanel` and `AccountSwitchList.tsx` (MIT).

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use gpui::{AnyElement, FontWeight};
use i18n::{t, tr};
use project::{AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX};
use settings::AgentUsagePercent;
use ui::{Tooltip, design_metrics::overlay, prelude::*};
use util::ResultExt as _;
use workspace::{StatusBarSettings, item::Settings as _};

use super::{UsagePanel, chrome::divider};

#[path = "usage_account_list_view.rs"]
mod accounts_view;
#[path = "usage_detail_keys.rs"]
pub(super) mod keys;
use crate::{
    REFRESH_ICON, Resets, SourceState, UsageTone, agent_icon,
    inactive_accounts::AccountsWatch,
    usage_account_gauge::{bar_tone, health_bar, spend_tone},
    usage_account_list::{AccountList, ListOptions, account_list},
    usage_detail::{Card, CardBody, DetailWindow, Extra, card},
    usage_options_menu::{Choice, write},
    usage_reset_button::reset_control,
    usage_resets::lines,
    usage_roster::RosterRow,
    usage_roster_metrics::{hinted, muted, text},
    usage_roster_view::pulsing_as,
    usage_store::{AgentUsageStore, resetting::ResetButton},
};
use keys::DetailItem;

/// The row whose detail is open.
pub(super) struct Open {
    pub(super) agent: AgentId,
    /// Held while the accounts are listed, so that they are read.
    _watch: Option<AccountsWatch>,
}

struct Accounts {
    provider: Provider,
    /// Who the account in use is, above its card.
    label: Option<SharedString>,
    list: AccountList,
}

/// What the open row's detail is drawn from.
pub(super) struct Detail {
    card: Card,
    accounts: Option<Accounts>,
    offers_refresh: bool,
    /// How many resets the account holds and when the first of them lapses.
    resets_left: Option<(String, Option<String>)>,
    reset: Option<ResetButton>,
    /// A read of the agent is under way.
    reading: bool,
    /// When the windows of the listed accounts reset, whose countdowns change.
    pub(super) resets: Vec<DateTime<Utc>>,
}

pub(super) fn provider_of(agent: &AgentId) -> Option<Provider> {
    match agent.as_ref() {
        CLAUDE => Some(Provider::Claude),
        CODEX => Some(Provider::Codex),
        _ => None,
    }
}

/// The detail of `agent`, or `None` once it has no row to stand beside.
pub(super) fn detail_of(
    agent: &AgentId,
    rows: &[RosterRow],
    sources: &[SourceState],
    store: &AgentUsageStore,
    settings: &StatusBarSettings,
    now: DateTime<Utc>,
) -> Option<Detail> {
    let row = rows.iter().find(|row| row.agent == *agent)?;
    let source = sources.iter().find(|source| source.agent == *agent)?;
    let options = ListOptions {
        display: settings.agent_usage_display,
        percent: settings.agent_usage_percent,
        now,
    };
    let mut resets = Vec::new();
    let accounts = provider_of(agent).and_then(|provider| {
        let listing = store.account_listing(provider)?;
        for account in &listing.accounts {
            let usage = store.account_usage(provider, account.id.as_deref());
            resets.extend(
                usage
                    .source
                    .windows
                    .iter()
                    .filter_map(|window| window.resets_at),
            );
        }
        let selected = listing
            .accounts
            .iter()
            .find(|account| account.id == listing.selected);
        Some(Accounts {
            provider,
            label: selected.map(|account| {
                account
                    .identity
                    .clone()
                    .map_or_else(|| account.label.clone(), Into::into)
            }),
            list: account_list(
                provider,
                listing,
                |id| store.account_usage(provider, id),
                options,
            ),
        })
    });
    let reading = store.is_reading_agent(agent);
    let resets_left = source
        .resets
        .as_ref()
        .and_then(Resets::left)
        .map(|left| lines(left, now));
    Some(Detail {
        card: card(source, reading, settings.agent_usage_percent, now),
        accounts,
        offers_refresh: row.offers_refresh,
        resets_left,
        reset: row.reset.clone(),
        reading,
        resets,
    })
}

fn section() -> Div {
    v_flex()
        .w_full()
        .flex_none()
        .px(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_X))
        .py(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_Y))
        .gap(px(8.))
}

fn title(content: impl Into<SharedString>) -> Label {
    text(content, overlay::USAGE_PANEL_VALUE_SIZE).weight(FontWeight::MEDIUM)
}

fn note(content: impl Into<SharedString>) -> Label {
    muted(content, overlay::USAGE_PANEL_STATUS_SIZE)
}

fn bar(tone: Option<UsageTone>, percent: u8, cx: &App) -> Div {
    health_bar(tone, percent, overlay::USAGE_DETAIL_BAR_HEIGHT, cx).w_full()
}

fn window(index: usize, window: &DetailWindow, cx: &App) -> AnyElement {
    let selector = format!("usage-detail-window-{index}");
    let element = v_flex()
        .debug_selector(move || selector)
        .w_full()
        .gap(px(4.))
        .when(window.blocked.is_some(), |element| element.opacity(0.5))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .min_w_0()
                        .child(title(window.label.clone()))
                        .children(
                            window
                                .reset
                                .as_ref()
                                .map(|reset| note(format!("\u{a0}· {reset}")).truncate()),
                        ),
                )
                .child(title(format!("{}%", window.percent))),
        )
        .child(bar(
            bar_tone(window.used, window.blocked.is_some()),
            window.percent,
            cx,
        ));
    hinted(
        format!("usage-detail-window-{index}"),
        window.blocked.clone().map(SharedString::from),
        element,
    )
}

fn extra(extra: &Extra, cx: &App) -> Div {
    match extra {
        Extra::Line { title: name, line } => v_flex()
            .gap(px(2.))
            .child(title(*name))
            .child(note(line.clone())),
        Extra::Unread {
            title: name,
            status,
            why,
        } => v_flex()
            .gap(px(2.))
            .child(title(*name))
            .child(note(*status))
            .children(why.map(note)),
        Extra::Prepaid { blocks, notice } => v_flex()
            .gap(px(10.))
            .children(blocks.iter().map(|block| {
                v_flex()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .child(title(block.title.clone()))
                            .child(title(block.total.clone())),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_x(px(12.))
                            .child(note(block.topped_up.clone()))
                            .child(note(block.granted.clone())),
                    )
            }))
            .children(notice.map(note)),
        Extra::Capped {
            title: name,
            used,
            percent,
            amounts,
            share,
            balance,
        } => v_flex()
            .gap(px(4.))
            .child(title(*name))
            .child(bar(spend_tone(*used), *percent, cx))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(note(amounts.clone()))
                    .child(note(share.clone())),
            )
            .children(balance.clone().map(note)),
    }
}

pub(crate) fn body(card: &Card, cx: &App) -> Div {
    let body = v_flex().w_full().gap(px(10.));
    match &card.body {
        CardBody::Unavailable(message) => body.child(note(message.clone())),
        CardBody::Failed { label, message } => body
            .child(title(label.clone()))
            .child(note(message.clone())),
        CardBody::NoData => body.child(note(t("No data available"))),
        CardBody::Numbers {
            windows,
            extra: more,
            note: failure,
        } => body
            .children(
                windows
                    .iter()
                    .enumerate()
                    .map(|(index, row)| window(index, row, cx)),
            )
            .children(more.as_ref().map(|more| extra(more, cx)))
            .children(failure.as_ref().map(|failure| {
                v_flex()
                    .debug_selector(|| "usage-detail-failure".into())
                    .gap(px(2.))
                    .children(failure.label.clone().map(title))
                    .child(note(failure.message.clone()))
            })),
    }
}

impl UsagePanel {
    /// Opens the detail of `agent` beside the list and, for an agent with
    /// accounts, has them read for as long as it is open.
    pub(super) fn open_detail(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|open| open.agent == agent) {
            return;
        }
        let store = self
            .indicator
            .read_with(cx, |indicator, _| indicator.store.clone())
            .log_err();
        let watch = provider_of(&agent).zip(store).map(|(provider, store)| {
            store.update(cx, |store, cx| store.read_inactive_accounts(provider, cx))
        });
        self.open = Some(Open {
            agent,
            _watch: watch,
        });
        self.forget_rows(cx);
    }

    fn choose_account(&mut self, provider: Provider, id: Option<String>, cx: &mut Context<Self>) {
        self.indicator
            .update(cx, |indicator, cx| {
                indicator
                    .store
                    .update(cx, |store, cx| store.select_account(provider, id, cx));
            })
            .log_err();
    }

    fn card_header(&self, detail: &Detail, cx: &mut Context<Self>) -> Div {
        let card = &detail.card;
        let agent = card.agent.clone();
        let refresh = detail.offers_refresh.then(|| {
            IconButton::new("usage-detail-refresh", REFRESH_ICON)
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Muted)
                .loading(detail.reading)
                .tooltip(Tooltip::text(tr!("Refresh {name} usage", name = card.name)))
                .on_click(cx.listener(move |this, _, _, cx| this.refresh_row(&agent, cx)))
        });
        let refresh =
            refresh.map(|button| self.keyed(DetailItem::Refresh, "refresh".into(), button, cx));
        h_flex()
            .w_full()
            .justify_between()
            .gap(px(8.))
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(6.))
                    .child(Icon::new(agent_icon(&card.agent)).size(IconSize::Small))
                    .child(title(card.name.clone()))
                    .children(card.plan.as_ref().map(|plan| note(format!("· {plan}")))),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .children(
                        card.updated
                            .clone()
                            .filter(|updated| !updated.is_empty())
                            .map(note),
                    )
                    .children(refresh),
            )
    }

    /// The account in use and which side of a quota the figures state.
    fn card_account(&self, detail: &Detail, cx: &Context<Self>) -> Option<Div> {
        // No figures, no side of them to choose.
        detail.card.updated.as_ref()?;
        let setting = StatusBarSettings::get_global(cx).agent_usage_percent;
        let (words, other, action) = match setting {
            AgentUsagePercent::Used => (
                t("Used ⇅"),
                AgentUsagePercent::Remaining,
                t("Show remaining usage"),
            ),
            AgentUsagePercent::Remaining => {
                (t("Left ⇅"), AgentUsagePercent::Used, t("Show used usage"))
            }
        };
        let label = detail
            .accounts
            .as_ref()
            .and_then(|accounts| accounts.label.clone());
        let unit = detail.card.offers_unit.then(|| {
            let button = div()
                .debug_selector(|| "usage-detail-unit".into())
                .flex_none()
                .child(
                    Button::new("usage-detail-unit", words)
                        .label_size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .tooltip(Tooltip::text(action))
                        .on_click(move |_, _, cx| write(Choice::Show(other), cx)),
                );
            self.keyed(DetailItem::Unit, "unit".into(), button, cx)
        });
        Some(
            h_flex()
                .w_full()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .children(label.map(|label| title(label).truncate())),
                )
                .children(unit),
        )
    }

    /// The resets the account holds, and the button that uses one.
    fn card_resets(&self, detail: &Detail, cx: &mut Context<Self>) -> Option<Div> {
        if detail.reset.is_none() && detail.resets_left.is_none() {
            return None;
        }
        let agent = detail.card.agent.clone();
        let button = detail.reset.as_ref().map(|button| {
            let control = reset_control(
                "usage-detail-use-reset".into(),
                button,
                cx.listener(move |this, _, window, cx| this.use_reset(&agent, window, cx)),
            );
            self.keyed(DetailItem::Reset, "use-reset".into(), control, cx)
        });
        let lines = detail.resets_left.clone().map(|(available, expires)| {
            v_flex()
                .debug_selector(|| "usage-detail-resets".into())
                .min_w_0()
                .child(note(available))
                .children(expires.map(note))
        });
        Some(
            h_flex()
                .w_full()
                .justify_between()
                .gap(px(8.))
                .child(div().min_w_0().children(lines))
                .children(button),
        )
    }

    /// The panel beside the list, while a row is open.
    pub(super) fn detail_panel(
        &self,
        width: Pixels,
        max_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let detail = self.detail.as_ref()?;
        // The meters pulse while they are read again.
        let has_meters = matches!(
            &detail.card.body,
            CardBody::Numbers { windows, .. } if !windows.is_empty()
        );
        let meters = pulsing_as(
            "usage-detail-pulsing".into(),
            detail.reading && has_meters,
            body(&detail.card, cx),
        );
        let head = section()
            .child(self.card_header(detail, cx))
            .children(self.card_account(detail, cx))
            .children(self.card_resets(detail, cx))
            .child(meters);
        Some(
            v_flex()
                .id("usage-detail")
                .debug_selector(|| "usage-detail".into())
                .elevation_2(cx)
                .flex_none()
                .w(width)
                .max_h(max_height)
                .overflow_y_scroll()
                .track_scroll(&self.detail_scroll)
                .child(head)
                .children(detail.accounts.as_ref().map(|accounts| {
                    v_flex()
                        .w_full()
                        .flex_none()
                        .child(divider(cx))
                        .child(self.account_section(accounts, cx))
                }))
                .into_any_element(),
        )
    }
}
