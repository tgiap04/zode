//! The `+N` pill that stands for the chips a narrow bar leaves out. Ported from
//! Orca's `usage-overflow-chip.tsx` (MIT).

use gpui::{Div, FontWeight, Stateful};
use i18n::tr;
use ui::{Tooltip, design_metrics::overlay, prelude::*};

use crate::usage_chips::Chip;

/// `Also: Claude 64% used, Codex 3% used`.
fn also<'a>(folded: impl Iterator<Item = &'a Chip>) -> String {
    let names: Vec<&str> = folded.map(|chip| chip.summary.as_str()).collect();
    tr!("Also: {names}", names = names.join(", "))
}

/// The pill reading `+{count}`.
fn pill(count: usize) -> Stateful<Div> {
    h_flex()
        .id("agent-usage-more")
        .flex_none()
        .justify_center()
        .h(px(overlay::USAGE_MORE_HEIGHT))
        .px(px(overlay::USAGE_MORE_PADDING_X))
        .rounded_full()
        .border_1()
        .child(
            Label::new(format!("+{count}"))
                .size(LabelSize::XSmall)
                .weight(FontWeight::MEDIUM),
        )
}

/// The pill at its widest, with every one of `count` chips folded: the width
/// the row reserves for it, so that how many are folded does not move the fit.
pub(crate) fn widest_overflow_pill(count: usize) -> Stateful<Div> {
    pill(count)
}

/// The pill standing for `folded`, `width` wide.
pub(crate) fn overflow_pill(folded: &[&Chip], width: Pixels, cx: &App) -> Stateful<Div> {
    let count = folded.len();
    let title = also(folded.iter().copied());
    pill(count)
        .debug_selector(move || format!("agent-usage-more-{count}"))
        .w(width)
        .border_color(cx.theme().colors().border)
        .tooltip(Tooltip::text(title))
}

#[cfg(test)]
#[path = "usage_overflow_chip_tests.rs"]
mod tests;
