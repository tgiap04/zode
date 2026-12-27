//! The rows of the footprint popover: a header with the total, a caption row
//! for the columns, one row per tracked project and a note under them.

use gpui::{AnyElement, App, FontWeight, SharedString};
use i18n::{t, tr};
use ui::design_metrics::footprint;
use ui::{Indicator, prelude::*};

use super::{Footprints, ProjectFootprint, format_cpu, format_memory};

/// What a column says when the sampler has nothing for it, which is not the
/// same as saying zero.
const NOT_MEASURED: &str = "\u{2014}";

const NOT_MEASURED_NOTE: &str = "\u{201c}\u{2014}\u{201d} means not measured.";

fn figure(text: impl Into<SharedString>, cx: &App) -> Label {
    Label::new(text)
        .size(LabelSize::Small)
        .color(Color::Default)
        .buffer_font(cx)
}

pub(crate) fn header(footprints: &Footprints, cx: &App) -> AnyElement {
    let total = footprints
        .combined()
        .memory_bytes
        .map(|bytes| tr!("{memory} total", memory = format_memory(bytes)));
    h_flex()
        .debug_selector(|| "footprint-header".into())
        .w_full()
        .py(px(footprint::HEADER_PADDING_Y))
        .items_center()
        .child(Label::new(t("Footprint per workspace")).weight(FontWeight::SEMIBOLD))
        .children(total.map(|total| {
            div().ml_auto().child(
                Label::new(total)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .buffer_font(cx),
            )
        }))
        .into_any_element()
}

pub(crate) fn captions() -> AnyElement {
    h_flex()
        .w_full()
        .pt_2()
        .pb_1()
        .child(div().flex_1().child(Label::section_caption(t("Workspace"))))
        .child(
            div()
                .w(px(footprint::RAM_COLUMN))
                .child(Label::section_caption("RAM")),
        )
        .child(
            h_flex()
                .w(px(footprint::CPU_COLUMN))
                .justify_end()
                .child(Label::section_caption("CPU")),
        )
        .into_any_element()
}

/// One workspace. `largest` is the biggest memory figure in the list, which a
/// row's bar is drawn against.
pub(crate) fn row(
    label: SharedString,
    measured: ProjectFootprint,
    largest: u64,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let memory = measured.memory_bytes.map(format_memory);
    let share = match (measured.memory_bytes, largest) {
        (Some(bytes), largest) if largest > 0 => (bytes as f32 / largest as f32).clamp(0., 1.),
        _ => 0.,
    };
    let dot = if measured.memory_bytes.is_some() {
        Color::Success
    } else {
        Color::Disabled
    };
    h_flex()
        .w_full()
        .py(px(footprint::ROW_PADDING_Y))
        .items_center()
        .border_t_1()
        .border_color(colors.border_variant)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_center()
                .child(Indicator::dot().size(footprint::DOT).color(dot))
                .child(Label::new(label).weight(FontWeight::MEDIUM).truncate()),
        )
        .child(
            v_flex()
                .w(px(footprint::RAM_COLUMN))
                .gap(px(3.))
                .child(figure(memory.unwrap_or_else(|| NOT_MEASURED.into()), cx))
                .child(
                    div()
                        .w(px(footprint::BAR_WIDTH))
                        .h(px(footprint::BAR_HEIGHT))
                        .rounded(px(footprint::BAR_RADIUS))
                        .overflow_hidden()
                        .bg(colors.element_background)
                        .child(div().h_full().w(relative(share)).bg(colors.text_muted)),
                ),
        )
        .child(
            h_flex()
                .w(px(footprint::CPU_COLUMN))
                .justify_end()
                .child(figure(
                    measured
                        .cpu_percent
                        .map(format_cpu)
                        .unwrap_or_else(|| NOT_MEASURED.into()),
                    cx,
                )),
        )
        .into_any_element()
}

pub(crate) fn note(cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .py(px(footprint::HEADER_PADDING_Y))
        .border_t_1()
        .border_color(cx.theme().colors().border_variant)
        .child(
            Label::new(NOT_MEASURED_NOTE)
                .size(LabelSize::Caption)
                .color(Color::Muted),
        )
        .into_any_element()
}
