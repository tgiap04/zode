use crate::prelude::*;
use gpui::{
    AnyElement, App, IntoElement, ParentElement, Rems, RenderOnce, SharedString, Styled, Window,
    div, rems,
};
use i18n::t;
use theme::ActiveTheme;

use crate::{Color, rems_from_px};

/// The text style that makes an embedded editor draw in the data font (see
/// [`StyledTypography::font_data`]) at `font_size` and `line_height`.
pub fn data_font_text_style(
    font_size: gpui::Pixels,
    line_height: f32,
    cx: &App,
) -> gpui::TextStyleRefinement {
    let font = theme::theme_settings(cx).data_font(cx);
    gpui::TextStyleRefinement {
        font_family: Some(font.family.clone()),
        font_features: Some(font.features.clone()),
        font_fallbacks: font.fallbacks.clone(),
        font_weight: Some(font.weight),
        font_size: Some(font_size.into()),
        line_height: Some(gpui::relative(line_height)),
        ..Default::default()
    }
}

/// Extends [`gpui::Styled`] with typography-related styling methods.
pub trait StyledTypography: Styled + Sized {
    /// Sets the font family to the buffer font.
    fn font_buffer(self, cx: &App) -> Self {
        let settings = theme::theme_settings(cx);
        let buffer_font_family = settings.buffer_font(cx).family.clone();

        self.font_family(buffer_font_family)
    }

    /// Sets the font family to the one the Docker and Database views use for
    /// their monospace text.
    fn font_data(self, cx: &App) -> Self {
        let data_font_family = theme::theme_settings(cx).data_font(cx).family.clone();
        self.font_family(data_font_family)
    }

    /// Sets the font family to the UI font.
    fn font_ui(self, cx: &App) -> Self {
        let settings = theme::theme_settings(cx);
        let ui_font_family = settings.ui_font(cx).family.clone();

        self.font_family(ui_font_family)
    }

    /// Sets the text size using a [`TextSize`].
    fn text_ui_size(self, size: TextSize, cx: &App) -> Self {
        self.text_size(size.rems(cx))
    }

    /// The large size for UI text.
    ///
    /// `15px` at the default scale of `1rem` = `16px`; the size of a modal title.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    ///
    /// Use `text_ui` for regular-sized text.
    fn text_ui_lg(self, cx: &App) -> Self {
        self.text_size(TextSize::Large.rems(cx))
    }

    /// The default size for UI text.
    ///
    /// `13px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    ///
    /// Use `text_ui_sm` for smaller text.
    fn text_ui(self, cx: &App) -> Self {
        self.text_size(TextSize::default().rems(cx))
    }

    /// The small size for UI text.
    ///
    /// `0.75rem` or `12px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    ///
    /// Use `text_ui` for regular-sized text.
    fn text_ui_sm(self, cx: &App) -> Self {
        self.text_size(TextSize::Small.rems(cx))
    }

    /// The extra small size for UI text.
    ///
    /// `11px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    ///
    /// Use `text_ui` for regular-sized text.
    fn text_ui_xs(self, cx: &App) -> Self {
        self.text_size(TextSize::XSmall.rems(cx))
    }

    /// The font size for buffer text.
    ///
    /// Retrieves the default font size, or the user's custom font size if set.
    ///
    /// This should only be used for text that is displayed in a buffer,
    /// or other places that text needs to match the user's buffer font size.
    fn text_buffer(self, cx: &App) -> Self {
        let settings = theme::theme_settings(cx);
        self.text_size(settings.buffer_font_size(cx))
    }
}

impl<E: Styled> StyledTypography for E {}

/// A utility for getting the size of various semantic text sizes.
#[derive(Debug, Default, Clone)]
pub enum TextSize {
    /// The default size for UI text.
    ///
    /// `13px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    #[default]
    Default,
    /// The large size for UI text.
    ///
    /// `15px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    Large,

    /// The small size for UI text.
    ///
    /// `0.75rem` or `12px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    Small,

    /// The extra small size for UI text.
    ///
    /// `11px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    XSmall,

    /// The size of a list or tree row: `12.5px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    Row,

    /// The size of secondary text such as the status bar, descriptions and
    /// footnotes: `11.5px` at the default scale of `1rem` = `16px`.
    ///
    /// Note: The absolute size of this text will change based on a user's `ui_scale` setting.
    Caption,

    /// The `ui_font_size` set by the user.
    Ui,
    /// The `buffer_font_size` set by the user.
    Editor,
    // TODO: The terminal settings will need to be passed to
    // ThemeSettings before we can enable this.
    //// The `terminal.font_size` set by the user.
    // Terminal,
}

impl TextSize {
    /// The size in pixels for the variants that do not follow a setting.
    fn fixed_pixels(&self) -> Option<f32> {
        match self {
            Self::Large => Some(15.),
            Self::Default => Some(13.),
            Self::Small => Some(12.),
            Self::XSmall => Some(11.),
            Self::Row => Some(12.5),
            Self::Caption => Some(11.5),
            Self::Ui | Self::Editor => None,
        }
    }

    /// Returns the text size in rems.
    pub fn rems(self, cx: &App) -> Rems {
        if let Some(pixels) = self.fixed_pixels() {
            return rems_from_px(pixels);
        }
        rems_from_px(self.pixels(cx))
    }

    pub fn pixels(self, cx: &App) -> Pixels {
        if let Some(pixels) = self.fixed_pixels() {
            return px(pixels);
        }
        let settings = theme::theme_settings(cx);
        match self {
            Self::Editor => settings.buffer_font_size(cx),
            _ => settings.ui_font_size(cx),
        }
    }
}

/// The size of a [`Headline`] element
///
/// The steps are the sizes the design draws for titles.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum HeadlineSize {
    /// An extra small headline - `14px` @16px/rem
    XSmall,
    /// A small headline - `15px` @16px/rem
    Small,
    #[default]
    /// A medium headline - `16px` @16px/rem
    Medium,
    /// A large headline - `18px` @16px/rem
    Large,
    /// An extra large headline - `20px` @16px/rem
    XLarge,
}

impl HeadlineSize {
    /// Returns the headline size in rems.
    pub fn rems(self) -> Rems {
        match self {
            Self::XSmall => rems_from_px(14.),
            Self::Small => rems_from_px(15.),
            Self::Medium => rems_from_px(16.),
            Self::Large => rems_from_px(18.),
            Self::XLarge => rems_from_px(20.),
        }
    }

    /// Returns the line height for the headline size.
    pub fn line_height(self) -> Rems {
        match self {
            Self::XSmall => rems(1.6),
            Self::Small => rems(1.6),
            Self::Medium => rems(1.6),
            Self::Large => rems(1.6),
            Self::XLarge => rems(1.6),
        }
    }
}

/// A headline element, used to emphasize some text and
/// create a visual hierarchy.
#[derive(IntoElement, RegisterComponent)]
pub struct Headline {
    size: HeadlineSize,
    text: SharedString,
    color: Color,
}

impl RenderOnce for Headline {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ui_font = theme::theme_settings(cx).ui_font(cx).clone();

        div()
            .font(ui_font)
            .line_height(self.size.line_height())
            .text_size(self.size.rems())
            .text_color(cx.theme().colors().text)
            .child(self.text)
    }
}

impl Headline {
    /// Create a new headline element.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            size: HeadlineSize::default(),
            text: text.into(),
            color: Color::default(),
        }
    }

    /// Set the size of the headline.
    pub fn size(mut self, size: HeadlineSize) -> Self {
        self.size = size;
        self
    }

    /// Set the color of the headline.
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }
}

impl Component for Headline {
    fn scope() -> ComponentScope {
        ComponentScope::Typography
    }

    fn description() -> Option<&'static str> {
        Some("A headline element used to emphasize text and create visual hierarchy in the UI.")
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> Option<AnyElement> {
        Some(
            v_flex()
                .gap_1()
                .children(vec![
                    single_example(
                        "XLarge",
                        Headline::new(t("XLarge Headline"))
                            .size(HeadlineSize::XLarge)
                            .into_any_element(),
                    ),
                    single_example(
                        "Large",
                        Headline::new(t("Large Headline"))
                            .size(HeadlineSize::Large)
                            .into_any_element(),
                    ),
                    single_example(
                        "Medium (Default)",
                        Headline::new(t("Medium Headline")).into_any_element(),
                    ),
                    single_example(
                        "Small",
                        Headline::new(t("Small Headline"))
                            .size(HeadlineSize::Small)
                            .into_any_element(),
                    ),
                    single_example(
                        "XSmall",
                        Headline::new(t("XSmall Headline"))
                            .size(HeadlineSize::XSmall)
                            .into_any_element(),
                    ),
                ])
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    // The window's rem is `ui_font_size`, which the defaults set to 16, so a size
    // written as `rems_from_px(n)` has to come out as exactly `n` pixels there.
    fn rendered_pixels(size: TextSize) -> f32 {
        let rems = size.fixed_pixels().map(rems_from_px).expect("fixed size");
        f32::from(rems.to_pixels(px(16.)))
    }

    #[test]
    fn the_text_sizes_render_at_the_designs_pixels() {
        assert_eq!(rendered_pixels(TextSize::Default), 13.);
        assert_eq!(rendered_pixels(TextSize::Small), 12.);
        assert_eq!(rendered_pixels(TextSize::XSmall), 11.);
        assert_eq!(rendered_pixels(TextSize::Large), 15.);
        assert_eq!(rendered_pixels(TextSize::Row), 12.5);
        assert_eq!(rendered_pixels(TextSize::Caption), 11.5);
    }

    #[test]
    fn the_headline_sizes_render_at_the_designs_pixels() {
        let rendered = |size: HeadlineSize| f32::from(size.rems().to_pixels(px(16.)));
        assert_eq!(rendered(HeadlineSize::XSmall), 14.);
        assert_eq!(rendered(HeadlineSize::Small), 15.);
        assert_eq!(rendered(HeadlineSize::Medium), 16.);
        assert_eq!(rendered(HeadlineSize::Large), 18.);
        assert_eq!(rendered(HeadlineSize::XLarge), 20.);
    }

    #[test]
    fn the_ui_and_editor_sizes_follow_the_settings() {
        assert_eq!(TextSize::Ui.fixed_pixels(), None);
        assert_eq!(TextSize::Editor.fixed_pixels(), None);
    }
}
