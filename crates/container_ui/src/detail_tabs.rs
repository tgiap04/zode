//! The tabs of an open row: Logs, Inspect, Stats, and an image's History.
//!
//! Which tabs a kind has is the backend's answer, never this crate's guess: a
//! tab for something the engine cannot say would open onto an error, and an
//! image has never run, so Logs is not offered for it while Inspect is.

use container::{ContainerBackend, Op, ResourceKind};
use gpui::{AnyElement, Window};
use i18n::t;
use ui::design_metrics::container as metrics;
use ui::prelude::*;

use crate::container_panel::ContainerPanel;
use crate::segments::{Segment, segmented_control};

/// One tab of the open row.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum DetailTab {
    Logs,
    Inspect,
    Stats,
    History,
}

impl DetailTab {
    pub(crate) fn label(self) -> &'static str {
        match self {
            DetailTab::Logs => t("Logs"),
            DetailTab::Inspect => t("Inspect"),
            DetailTab::Stats => t("Stats"),
            DetailTab::History => t("History"),
        }
    }
}

/// The tabs `backend` offers for `kind`, in the order they are drawn.
///
/// Stats is asked of the kinds that run something. The backend's
/// `supports_stats` is one answer for the whole engine, so the kinds that have
/// nothing running (an image, a volume) are left out here rather than drawn as
/// a tab that could only ever say "no metrics".
pub(crate) fn tabs_for(backend: &dyn ContainerBackend, kind: ResourceKind) -> Vec<DetailTab> {
    let mut tabs = Vec::new();
    if backend.logs_command(kind, "probe").is_some() {
        tabs.push(DetailTab::Logs);
    }
    if backend.supports_inspect(kind) {
        tabs.push(DetailTab::Inspect);
    }
    if backend.supports_stats()
        && matches!(
            kind,
            ResourceKind::Container | ResourceKind::Pod | ResourceKind::ComposeProject
        )
    {
        tabs.push(DetailTab::Stats);
    }
    if kind == ResourceKind::Image && backend.offers(Op::ImageHistory) {
        tabs.push(DetailTab::History);
    }
    tabs
}

impl ContainerPanel {
    /// The tabs a row of the kind on screen opens onto.
    pub(crate) fn detail_tabs(&self) -> Vec<DetailTab> {
        self.backend()
            .map(|backend| tabs_for(backend.as_ref(), self.active_kind))
            .unwrap_or_default()
    }

    /// Whether a row of this kind opens onto anything: any tab at all.
    pub(crate) fn rows_open_a_detail(&self) -> bool {
        !self.detail_tabs().is_empty()
    }

    /// Shows `tab` of the open row, starting whatever it needs.
    ///
    /// Leaving Stats stops the polling; leaving Logs keeps the terminal, so
    /// coming back finds its scrollback instead of a fresh `logs -f`.
    pub(crate) fn select_detail_tab(
        &mut self,
        tab: DetailTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.detail_tabs().contains(&tab) {
            return;
        }
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if detail.tab == tab {
            return;
        }
        detail.tab = tab;
        if tab != DetailTab::Stats {
            detail.stats.stop_polling();
        }
        self.enter_detail_tab(tab, window, cx);
        cx.notify();
    }

    /// Starts what `tab` shows if it is not already running or loaded.
    pub(crate) fn enter_detail_tab(
        &mut self,
        tab: DetailTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tab {
            DetailTab::Logs => self.start_logs_if_needed(window, cx),
            DetailTab::Inspect => {
                let loaded = self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.inspect.has_started());
                if !loaded {
                    self.load_inspect(window, cx);
                }
            }
            DetailTab::Stats => self.ensure_stats_polling(cx),
            DetailTab::History => {
                let loaded = self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.history.has_started());
                if !loaded {
                    self.load_history(window, cx);
                }
            }
        }
    }

    /// The row of tabs, or `None` when there is only one -- a bar holding a
    /// single tab says nothing the header does not.
    pub(crate) fn render_detail_tabs(
        &self,
        active: DetailTab,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tabs = self.detail_tabs();
        if tabs.len() < 2 {
            return None;
        }
        let segments = tabs
            .iter()
            .copied()
            .map(|tab| Segment {
                id: ("container-detail-tab", tab as usize).into(),
                label: tab.label().into(),
                selected: tab == active,
                disabled: false,
                on_click: Box::new(
                    cx.listener(move |this, _, window, cx| this.select_detail_tab(tab, window, cx)),
                ),
            })
            .collect();
        Some(
            h_flex()
                .id("container-detail-tabs")
                .flex_none()
                .h(rems_from_px(metrics::DETAIL_HEADER_HEIGHT))
                .px(rems_from_px(metrics::HEADER_PADDING_X))
                .border_b_1()
                .border_color(cx.theme().colors().border)
                .child(segmented_control(
                    segments,
                    metrics::DETAIL_SEGMENT_HEIGHT,
                    cx,
                ))
                .into_any_element(),
        )
    }
}
