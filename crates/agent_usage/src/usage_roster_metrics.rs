//! The bars and figures of a popover row. Ported from Orca's
//! `usage-roster-metrics.tsx` and `UsageRosterRowSummary.tsx` (MIT).

use gpui::{AnyElement, FontWeight};
use i18n::t;
use ui::{Tooltip, design_metrics::overlay, prelude::*};

use crate::{
    usage_roster_view::RowView,
    usage_roster_windows::{CompactUsage, Lead, Meter, lead_is_shown},
};

pub(crate) fn text(content: impl Into<SharedString>, size: f32) -> Label {
    Label::new(content).size(LabelSize::Custom(rems_from_px(size)))
}

pub(crate) fn muted(content: impl Into<SharedString>, size: f32) -> Label {
    text(content, size).color(Color::Muted)
}

/// `element`, saying `hint` on hover where there is one.
pub(crate) fn hinted(id: String, hint: Option<SharedString>, element: Div) -> AnyElement {
    match hint {
        Some(hint) => element
            .id(SharedString::from(id))
            .tooltip(Tooltip::text(hint))
            .into_any_element(),
        None => element.into_any_element(),
    }
}

/// A grey bar: the popover is not coloured by how full a window is.
fn bar(width: f32, percent: u8, cx: &App) -> Div {
    let colors = cx.theme().colors();
    div()
        .flex_none()
        .w(rems_from_px(width))
        .h(rems_from_px(overlay::USAGE_PANEL_BAR_HEIGHT))
        .rounded_full()
        .overflow_hidden()
        .bg(colors.border)
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(colors.text_muted.opacity(0.4))
                .w(relative(f32::from(percent.min(100)) / 100.)),
        )
}

pub(crate) fn detail_meter(agent: &str, index: usize, meter: &Meter, cx: &App) -> AnyElement {
    let selector = format!("usage-meter-{agent}-{index}");
    let element = h_flex()
        .debug_selector(move || selector)
        .flex_none()
        .gap(px(6.))
        .when(meter.blocked, |meter| meter.opacity(0.5))
        .child(muted(meter.label.clone(), overlay::USAGE_PANEL_SMALL_SIZE))
        .child(bar(overlay::USAGE_PANEL_METER_BAR, meter.percent, cx))
        .child(text(
            format!("{}%", meter.percent),
            overlay::USAGE_PANEL_STATUS_SIZE,
        ));
    hinted(
        format!("usage-meter-{agent}-{index}"),
        meter.hint.clone().map(SharedString::from),
        element,
    )
}

fn value(percent: u8) -> Div {
    h_flex()
        .flex_none()
        .justify_end()
        .w(rems_from_px(overlay::USAGE_PANEL_VALUE_WIDTH))
        .child(
            text(format!("{percent}%"), overlay::USAGE_PANEL_VALUE_SIZE).weight(FontWeight::MEDIUM),
        )
}

fn lead_parts(agent: &str, lead: &Lead, has_pool: bool) -> Vec<AnyElement> {
    match lead {
        Lead::Reset(reset) => {
            let selector = format!("usage-row-reset-{agent}");
            vec![
                div()
                    .debug_selector(move || selector)
                    .child(muted(reset.clone(), overlay::USAGE_PANEL_SMALL_SIZE))
                    .into_any_element(),
            ]
        }
        Lead::Flag { text, hint } => {
            let selector = format!("usage-row-flag-{agent}");
            let flag = div()
                .debug_selector(move || selector)
                .child(muted(text.clone(), overlay::USAGE_PANEL_SMALL_SIZE));
            let hint = hint.clone().map(SharedString::from);
            let mut parts = vec![hinted(format!("usage-row-flag-{agent}"), hint, flag)];
            if has_pool {
                parts.push(muted("·", overlay::USAGE_PANEL_SMALL_SIZE).into_any_element());
            }
            parts
        }
    }
}

/// The right side of a compact row with numbers.
pub(crate) fn summary(view: &RowView, usage: &CompactUsage, cx: &App) -> Div {
    let agent = view.row.agent.as_ref();
    let selector = format!("usage-row-numbers-{agent}");
    let right = h_flex()
        .debug_selector(move || selector)
        .flex_none()
        .gap(px(8.));
    match usage {
        CompactUsage::Headline { lead, pool, meter } => right
            .children(
                lead.as_ref()
                    .filter(|lead| lead_is_shown(lead, pool.is_some(), view.panel_width))
                    .map(|lead| lead_parts(agent, lead, pool.is_some()))
                    .into_iter()
                    .flatten(),
            )
            .children(pool.as_ref().map(|pool| {
                let element = div()
                    .max_w(rems_from_px(overlay::USAGE_PANEL_POOL_MAX_WIDTH))
                    .child(muted(pool.clone(), overlay::USAGE_PANEL_SMALL_SIZE).truncate());
                hinted(
                    format!("usage-row-pool-{agent}"),
                    Some(SharedString::from(pool.clone())),
                    element,
                )
            }))
            .child(bar(overlay::USAGE_PANEL_SUMMARY_BAR, meter.percent, cx))
            .child(value(meter.percent)),
        CompactUsage::ScopedOnly(meter) => {
            let element = h_flex()
                .gap(px(4.))
                .child(muted(meter.label.clone(), overlay::USAGE_PANEL_STATUS_SIZE))
                .child(
                    text(
                        format!("{}%", meter.percent),
                        overlay::USAGE_PANEL_VALUE_SIZE,
                    )
                    .weight(FontWeight::MEDIUM),
                );
            right.child(hinted(
                format!("usage-row-scoped-{agent}"),
                meter.hint.clone().map(SharedString::from),
                element,
            ))
        }
        CompactUsage::NotChecked => {
            right.child(muted(t("No reading yet"), overlay::USAGE_PANEL_STATUS_SIZE))
        }
    }
}
