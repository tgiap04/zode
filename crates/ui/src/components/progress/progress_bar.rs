use documented::Documented;
use gpui::Hsla;

use crate::design_metrics::badge as metrics;
use i18n::t;

use crate::components::Label;
use crate::prelude::*;

/// A progress bar is a horizontal bar that communicates the status of a process.
///
/// A progress bar should not be used to represent indeterminate progress.
#[derive(IntoElement, RegisterComponent, Documented)]
pub struct ProgressBar {
    id: ElementId,
    value: f32,
    max_value: f32,
    bg_color: Hsla,
    over_color: Hsla,
    fg_color: Hsla,
    compact: bool,
}

impl ProgressBar {
    pub fn new(id: impl Into<ElementId>, value: f32, max_value: f32, cx: &App) -> Self {
        Self {
            id: id.into(),
            value,
            max_value,
            bg_color: cx.theme().colors().element_background,
            over_color: cx.theme().status().error,
            // Neutral rather than `status().info` (which also colours LSP
            // information diagnostics) or the link blue: the design's bars are
            // grey, and the usage meter turns green or red by passing its own colour.
            fg_color: crate::brand_text_secondary(cx),
            compact: false,
        }
    }

    /// The status bar's thinner bar: 4 high with 2 radius instead of 6 and 3.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// Sets the current value of the progress bar.
    pub fn value(mut self, value: f32) -> Self {
        self.value = value;
        self
    }

    /// Sets the maximum value of the progress bar.
    pub fn max_value(mut self, max_value: f32) -> Self {
        self.max_value = max_value;
        self
    }

    /// Sets the background color of the progress bar.
    pub fn bg_color(mut self, color: Hsla) -> Self {
        self.bg_color = color;
        self
    }

    /// Sets the foreground color of the progress bar.
    pub fn fg_color(mut self, color: Hsla) -> Self {
        self.fg_color = color;
        self
    }

    /// Sets the over limit color of the progress bar.
    pub fn over_color(mut self, color: Hsla) -> Self {
        self.over_color = color;
        self
    }
}

impl RenderOnce for ProgressBar {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let fill_width = (self.value / self.max_value).clamp(0.02, 1.0);
        let (height, radius) = if self.compact {
            (
                metrics::PROGRESS_COMPACT_HEIGHT,
                metrics::PROGRESS_COMPACT_RADIUS,
            )
        } else {
            (metrics::PROGRESS_HEIGHT, metrics::PROGRESS_RADIUS)
        };

        div()
            .id(self.id.clone())
            .w_full()
            .h(px(height))
            .rounded(px(radius))
            .overflow_hidden()
            .bg(self.bg_color)
            .child(
                div()
                    .h_full()
                    .rounded(px(radius))
                    .when(self.value > self.max_value, |div| div.bg(self.over_color))
                    .when(self.value <= self.max_value, |div| div.bg(self.fg_color))
                    .w(relative(fill_width)),
            )
    }
}

impl Component for ProgressBar {
    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> Option<&'static str> {
        Some(Self::DOCS)
    }

    fn preview(_window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let max_value = 180.0;
        let container = || v_flex().w_full().gap_1();

        Some(
            example_group(vec![single_example(
                "Examples",
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        container()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(Label::new("0%"))
                                    .child(Label::new(t("Empty"))),
                            )
                            .child(ProgressBar::new("empty", 0.0, max_value, cx)),
                    )
                    .child(
                        container()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(Label::new("38%"))
                                    .child(Label::new(t("Partial"))),
                            )
                            .child(ProgressBar::new("partial", max_value * 0.35, max_value, cx)),
                    )
                    .child(
                        container()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(Label::new("100%"))
                                    .child(Label::new(t("Complete"))),
                            )
                            .child(ProgressBar::new("filled", max_value, max_value, cx)),
                    )
                    .into_any_element(),
            )])
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use theme::ActiveTheme;

    use super::*;
    use crate::styles::test_support::{APPEARANCES, use_appearance};

    /// The bar is grey in both appearances; the link blue it used to draw is
    /// the accent of text, not of a meter.
    #[gpui::test]
    fn a_progress_bar_is_a_neutral_fill_on_a_raised_track(cx: &mut TestAppContext) {
        for appearance in APPEARANCES {
            cx.update(|cx| {
                use_appearance(cx, appearance);
                let bar = ProgressBar::new("bar", 1., 2., cx);
                assert_eq!(
                    bar.bg_color,
                    cx.theme().colors().element_background,
                    "{appearance:?}"
                );
                assert_eq!(
                    bar.fg_color,
                    crate::brand_text_secondary(cx),
                    "{appearance:?}"
                );
                assert!(bar.fg_color.s < 0.1, "{appearance:?}: {:?}", bar.fg_color);
            });
        }
    }

    #[gpui::test]
    fn a_compact_bar_is_4_high_inside_a_28_wide_slot_and_the_regular_one_is_6(
        cx: &mut TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| use_appearance(cx, theme::Appearance::Dark));
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(
                gpui::AvailableSpace::Definite(gpui::px(200.)),
                gpui::AvailableSpace::Definite(gpui::px(200.)),
            ),
            |_, cx| {
                v_flex()
                    .child(
                        div()
                            .w(px(28.))
                            .debug_selector(|| "compact-slot".into())
                            .child(ProgressBar::new("compact", 1., 2., cx).compact()),
                    )
                    .child(
                        div()
                            .w(px(28.))
                            .debug_selector(|| "regular-slot".into())
                            .child(ProgressBar::new("regular", 1., 2., cx)),
                    )
            },
        );
        let compact = cx.debug_bounds("compact-slot").expect("compact bar drawn");
        assert_eq!(compact.size.width, px(28.));
        assert_eq!(compact.size.height, px(4.));
        let regular = cx.debug_bounds("regular-slot").expect("regular bar drawn");
        assert_eq!(regular.size.height, px(6.));
    }
}
