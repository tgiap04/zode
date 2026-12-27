use std::time::SystemTime;

use gpui::{Context, Render, SharedString, Subscription, Window};
use i18n::t;
use time_format::TimestampFormat;
use ui::prelude::*;

use super::parts::{agent_glyph, card, empty, page, row};
use crate::activity_feed::{self, ActivityFeed, FeedEntry};
use crate::agent_view::AgentView;

/// What agents did in every window since Zode started, newest first.
pub(super) struct ActivityPage {
    _feed: Subscription,
}

impl ActivityPage {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            _feed: cx.observe_global::<ActivityFeed>(|_, cx| cx.notify()),
        }
    }

    fn open_tab(
        &mut self,
        tab: &gpui::Entity<AgentView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // This page sits in a window over the tabs, which has to go first.
        window.dispatch_action(Box::new(menu::Cancel), cx);
        crate::agent_tabs::go_to_tab(tab, window, cx);
    }

    fn render_entry(&self, index: usize, entry: &FeedEntry, cx: &mut Context<Self>) -> gpui::Div {
        let name = project::builtin_agent(entry.agent.as_ref())
            .map_or_else(|| entry.agent.0.clone(), |agent| agent.display_name.into());
        let detail: SharedString =
            format!("{} · {name} · {}", entry.happening.label(), when(entry.at)).into();
        let tab = entry.tab.upgrade();
        row(
            agent_glyph(entry.agent.as_ref()),
            Label::new(entry.title.clone()).truncate(),
            Some(detail),
            Button::new(("open-tab", index), t("Open Tab"))
                .disabled(tab.is_none())
                .when_some(tab, |button, tab| {
                    button.on_click(
                        cx.listener(move |this, _, window, cx| this.open_tab(&tab, window, cx)),
                    )
                }),
        )
    }
}

fn when(at: SystemTime) -> String {
    let timezone = chrono::Local::now().offset().local_minus_utc();
    let timezone = time::UtcOffset::from_whole_seconds(timezone).unwrap_or(time::UtcOffset::UTC);
    time_format::format_localized_timestamp(
        time::OffsetDateTime::from(at),
        time::OffsetDateTime::now_utc(),
        timezone,
        TimestampFormat::Relative,
    )
}

impl Render for ActivityPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries: Vec<FeedEntry> = cx
            .try_global::<ActivityFeed>()
            .map(|feed| feed.entries().cloned().collect())
            .unwrap_or_default();
        let rows: Vec<_> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| self.render_entry(index, entry, cx))
            .collect();
        page(
            t("Activity"),
            t("What agents did in every window since Zode started."),
            None,
        )
        .action(
            Button::new("clear", t("Clear"))
                .disabled(rows.is_empty())
                .on_click(cx.listener(|_, _, _, cx| activity_feed::clear(cx))),
        )
        .child(if rows.is_empty() {
            empty(
                IconName::Clock,
                t("Nothing yet"),
                t("Turns that start, finish or ask, and agents that fail or end, are listed here"),
                cx,
            )
        } else {
            card(rows, cx)
        })
    }
}
