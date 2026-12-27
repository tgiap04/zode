//! Draws an account's gauge and summary. Layout from Orca's
//! `AccountUsageGauge.tsx` and `account-card-usage.tsx` (MIT).

use gpui::{AnyElement, FontWeight};
use i18n::t;
use settings::Settings as _;
use ui::{design_metrics::overlay, prelude::*};
use workspace::StatusBarSettings;

use super::{AccountUsage, Gauge, GaugeRow, Summary, SummaryRow, bar_tone, summary};
use crate::{
    UsageTone, usage_bar_colors,
    usage_roster_metrics::{hinted, muted, text},
    usage_tone,
};

/// A bar `height` high in the colour of `tone`, or a plain one without it,
/// filled to the `percent` shown.
pub(crate) fn health_bar(tone: Option<UsageTone>, percent: u8, height: f32, cx: &App) -> Div {
    let colors = usage_bar_colors(tone.unwrap_or(UsageTone::Healthy), cx);
    let fill = match tone {
        Some(_) => colors.fill,
        None => cx.theme().colors().text_muted.opacity(0.4),
    };
    div()
        .h(rems_from_px(height))
        .rounded_full()
        .overflow_hidden()
        .bg(colors.track)
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(fill)
                .w(relative(f32::from(percent.min(100)) / 100.)),
        )
}

fn short_bar(tone: Option<UsageTone>, percent: u8, cx: &App) -> Div {
    health_bar(tone, percent, overlay::USAGE_PANEL_BAR_HEIGHT, cx)
        .flex_none()
        .w(rems_from_px(overlay::USAGE_PANEL_SUMMARY_BAR))
}

/// A few muted words at the gauge's right, saying `hint` on hover.
fn words(id: &str, part: &str, words: &str, hint: Option<SharedString>) -> AnyElement {
    let element = h_flex()
        .justify_end()
        .child(muted(words.to_string(), overlay::USAGE_PANEL_STATUS_SIZE));
    hinted(format!("usage-gauge-{part}-{id}"), hint, element)
}

fn stacked_row(id: &str, index: usize, row: &GaugeRow, cx: &App) -> AnyElement {
    let element = h_flex()
        .w_full()
        .gap(px(6.))
        .when(row.blocked.is_some(), |element| element.opacity(0.5))
        .child(
            div()
                .flex_none()
                .w(rems_from_px(overlay::USAGE_GAUGE_LABEL_WIDTH))
                .child(muted(row.label.clone(), overlay::USAGE_PANEL_SMALL_SIZE).truncate()),
        )
        .child(
            health_bar(
                bar_tone(row.used, row.blocked.is_some()),
                row.percent,
                overlay::USAGE_GAUGE_BAR_HEIGHT,
                cx,
            )
            .flex_1()
            .min_w_0(),
        )
        .child(text(
            format!("{}%", row.percent),
            overlay::USAGE_PANEL_SMALL_SIZE,
        ))
        .children(
            row.reset
                .as_ref()
                .map(|reset| muted(reset.clone(), overlay::USAGE_PANEL_SMALL_SIZE)),
        );
    hinted(
        format!("usage-gauge-row-{id}-{index}"),
        row.blocked.clone().map(SharedString::from),
        element,
    )
}

/// The gauge of the account called `id` in the popover's list.
pub(crate) fn render_gauge(id: &str, gauge: &Gauge, cx: &App) -> AnyElement {
    match gauge {
        Gauge::Nothing => div().into_any_element(),
        Gauge::Reading => words(id, "reading", t("Reading usage…"), None),
        Gauge::Unavailable(why) => {
            words(id, "unavailable", t("Usage unavailable"), Some(why.clone()))
        }
        Gauge::NotChecked(why) => words(id, "unchecked", t("No reading yet"), Some(why.clone())),
        Gauge::Text(said) => words(id, "text", said, None),
        Gauge::Stacked(rows) => v_flex()
            .w_full()
            .gap(px(2.))
            .children(
                rows.iter()
                    .enumerate()
                    .map(|(index, row)| stacked_row(id, index, row, cx)),
            )
            .into_any_element(),
        Gauge::Single {
            used,
            percent,
            reset,
        } => v_flex()
            .items_end()
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(short_bar(bar_tone(*used, false), *percent, cx))
                    .child(
                        text(format!("{percent}%"), overlay::USAGE_PANEL_VALUE_SIZE)
                            .weight(FontWeight::MEDIUM),
                    ),
            )
            .children(
                reset
                    .as_ref()
                    .map(|reset| muted(reset.clone(), overlay::USAGE_PANEL_SMALL_SIZE)),
            )
            .into_any_element(),
    }
}

/// One window of a card: its bar and figure, or `Stale` in their place.
fn summary_row(id: &str, row: &SummaryRow, cx: &App) -> AnyElement {
    let element = h_flex()
        .justify_end()
        .gap(px(6.))
        .when(row.blocked.is_some(), |element| element.opacity(0.5))
        .child(muted(row.period.clone(), overlay::USAGE_PANEL_SMALL_SIZE));
    let element = if row.stale {
        element.child(text(t("Stale"), overlay::USAGE_PANEL_STATUS_SIZE).color(Color::Warning))
    } else {
        let color = match usage_tone(row.used) {
            UsageTone::Healthy => Color::Default,
            UsageTone::Warning => Color::Warning,
            UsageTone::Urgent => Color::Error,
        };
        element
            .child(short_bar(
                bar_tone(row.used, row.blocked.is_some()),
                row.percent,
                cx,
            ))
            .child(text(row.value.clone(), overlay::USAGE_PANEL_STATUS_SIZE).color(color))
    };
    hinted(
        format!("usage-summary-{id}-{}", row.period),
        row.blocked.clone().map(SharedString::from),
        element,
    )
}

/// What an account's card says of its usage. `id` tells the cards apart.
pub fn account_summary(id: &str, usage: &AccountUsage, cx: &App) -> AnyElement {
    let setting = StatusBarSettings::get_global(cx).agent_usage_percent;
    match summary(usage, setting, chrono::Utc::now()) {
        Summary::Reading => words(id, "reading", t("Reading usage…"), None),
        Summary::Unavailable(why) => words(id, "unavailable", t("Usage unavailable"), Some(why)),
        Summary::NotChecked(why) => words(id, "unchecked", t("No reading yet"), Some(why)),
        Summary::Text(said) => words(id, "text", &said, None),
        Summary::Rows(rows) => v_flex()
            .gap(px(2.))
            .children(rows.iter().map(|row| summary_row(id, row, cx)))
            .into_any_element(),
    }
}
