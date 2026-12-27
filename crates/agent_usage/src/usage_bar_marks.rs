//! How a chip, the unit word and the refresh button look on the status bar.
//! What they say is decided in [`crate::usage_chips`].

use gpui::{Div, FontWeight, Stateful};
use i18n::t;
use settings::AgentUsagePercent;
use ui::{Tooltip, prelude::*};

use crate::{
    agent_icon,
    usage_bar_slide::render_bar,
    usage_chip_values::ValueGroup,
    usage_chips::{Chip, ChipBody},
};

/// The bar's text, always on one line: a template, a balance or a status may
/// hold line breaks.
fn words(text: impl Into<SharedString>, color: Color) -> Label {
    let text: SharedString = text.into();
    let text = if text.contains(['\n', '\r']) {
        text.lines().collect::<Vec<_>>().join(" ").into()
    } else {
        text
    };
    Label::new(text).size(LabelSize::Caption).color(color)
}

fn separator() -> Label {
    words("·", Color::Muted)
}

fn alert_icon() -> Icon {
    Icon::new(IconName::Warning)
        .size(IconSize::XSmall)
        .color(Color::Muted)
}

/// An element a test can find by `agent-usage-{what}-{agent}`.
fn marked(what: &str, chip: &Chip) -> Div {
    let selector = format!("agent-usage-{what}-{}", chip.agent.as_ref());
    h_flex().debug_selector(move || selector)
}

/// The values of each pool, a thin line between pools. In Compact the number
/// stands out from its name and its sign.
fn render_values(groups: &[ValueGroup], compact: bool, gap: Pixels, cx: &App) -> Vec<AnyElement> {
    let mut elements = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            elements.push(
                div()
                    .w(px(1.))
                    .h(px(12.))
                    .flex_none()
                    .bg(cx.theme().colors().border)
                    .into_any_element(),
            );
        }
        if let Some(name) = &group.name {
            elements.push(
                div()
                    .max_w(px(120.))
                    .child(words(name.clone(), Color::Default).truncate())
                    .into_any_element(),
            );
        }
        for (position, value) in group.values.iter().enumerate() {
            if position > 0 {
                elements.push(separator().into_any_element());
            }
            let number = if compact {
                h_flex()
                    .child(words(value.percent.to_string(), Color::Default))
                    .child(Label::new("%").size(LabelSize::XSmall).color(Color::Muted))
            } else {
                h_flex().child(words(format!("{}%", value.percent), Color::Default))
            };
            let name_color = if compact {
                Color::Muted
            } else {
                Color::Default
            };
            elements.push(
                h_flex()
                    .gap(gap / 2.)
                    .children(value.name.clone().map(|name| words(name, name_color)))
                    .child(number)
                    .children(value.after.clone().map(|after| words(after, name_color)))
                    .into_any_element(),
            );
        }
    }
    elements
}

/// One agent's chip: its mark, then the mini bar, the words, the balance and
/// the mark of kept numbers.
pub(crate) fn render_chip(
    chip: &Chip,
    compact: bool,
    bar_percent: Option<f32>,
    cx: &App,
) -> Stateful<Div> {
    let gap = px(if compact { 5. } else { 6. });
    let selector = format!("agent-usage-chip-{}", chip.agent.as_ref());
    let mut element = h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .gap(gap)
        .child(
            Icon::new(agent_icon(&chip.agent))
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .children(bar_percent.map(|percent| render_bar(&chip.agent, percent, cx)));
    element = match &chip.body {
        ChipBody::Pending(mark) => {
            element.child(marked("loading", chip).child(words(*mark, Color::Muted)))
        }
        ChipBody::Dash => element.child(marked("dash", chip).child(words("--", Color::Muted))),
        ChipBody::Alert => element.child(marked("alert", chip).child(alert_icon())),
        ChipBody::Status(label) => element.child(
            marked("status", chip)
                .child(words(label.clone(), Color::Muted).weight(FontWeight::MEDIUM)),
        ),
        ChipBody::Spend { amount, unit, idle } => {
            let color = if *idle { Color::Muted } else { Color::Default };
            element
                .child(words(amount.clone(), color))
                .children((!unit.is_empty()).then(|| words(*unit, Color::Muted)))
        }
        ChipBody::Template(rendered) => element.child(words(rendered.clone(), Color::Default)),
        ChipBody::Values(groups) => element.children(render_values(groups, compact, gap, cx)),
    };
    if let Some(balance) = &chip.balance {
        let after_values = matches!(&chip.body, ChipBody::Values(groups) if !groups.is_empty());
        element = element
            .children(after_values.then(separator))
            .child(marked("balance", chip).child(words(balance.clone(), Color::Default)));
    }
    element
        .children(
            chip.stale
                .then(|| marked("stale", chip).child(alert_icon())),
        )
        .when_some(chip.tooltip.clone(), |element, tooltip| {
            element.tooltip(Tooltip::text(tooltip))
        })
}

/// The word said once before the chips, so that no number needs it.
pub(crate) fn render_unit_word(percent: AgentUsagePercent) -> Div {
    let (word, selector) = match percent {
        AgentUsagePercent::Used => (t("Used"), "agent-usage-unit-used"),
        AgentUsagePercent::Remaining => (t("Remaining"), "agent-usage-unit-remaining"),
    };
    div()
        .debug_selector(|| "agent-usage-unit".to_string())
        .child(
            div()
                .debug_selector(move || selector.to_string())
                .child(words(word, Color::Muted)),
        )
}
