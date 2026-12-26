//! The style of a markdown document read on its own, as the preview tab does:
//! the type of the Settings window, code set apart on the chrome fill, and links
//! that are underlined rather than coloured.

use gpui::{
    AbsoluteLength, App, BorderStyle, CornersRefinement, DefiniteLength, EdgesRefinement, Hsla,
    Pixels, StyleRefinement, TextStyleRefinement, UnderlineStyle, Window, px, relative,
};
use settings::Settings as _;
use theme::ActiveTheme as _;
use theme_settings::ThemeSettings;
use ui::design_metrics::markdown as metrics;
use ui::{brand_text_secondary, rems_from_px};

use crate::MarkdownStyle;

/// The colours a document draws, kept apart from the style they end up in so a
/// test can read them for both appearances.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DocumentColors {
    pub link: Hsla,
    pub link_underline: Hsla,
    pub inline_code_fill: Hsla,
    pub code_block_fill: Hsla,
    pub code_block_border: Hsla,
    pub code_block_text: Hsla,
    pub rule: Hsla,
}

impl DocumentColors {
    pub(crate) fn resolve(cx: &App) -> Self {
        let colors = cx.theme().colors();
        Self {
            link: brand_text_secondary(cx),
            link_underline: colors.border_focused,
            inline_code_fill: colors.element_background,
            code_block_fill: colors.background,
            code_block_border: colors.border,
            code_block_text: brand_text_secondary(cx),
            rule: colors.border,
        }
    }
}

/// How far the reader has zoomed. The zoom keys move the buffer font for the
/// session only; the size it is set to in the settings is the code's own and
/// leaves a document alone.
fn zoom(cx: &App) -> f32 {
    let settings = ThemeSettings::get_global(cx);
    settings.buffer_font_size(cx) / settings.buffer_font_size_settings()
}

impl MarkdownStyle {
    /// The height of one line of body text in a document: what a scroll by one
    /// line moves.
    pub fn document_line_height(window: &Window, cx: &App) -> Pixels {
        let body = rems_from_px(metrics::BODY_SIZE * zoom(cx));
        body.to_pixels(window.rem_size()) * metrics::BODY_LINE_HEIGHT
    }

    pub fn document(window: &Window, cx: &App) -> Self {
        let colors = DocumentColors::resolve(cx);
        let mut style = Self::scaled(zoom(cx), window, cx);

        style.heading_two_rule = true;
        style.rule_color = colors.rule;
        style.code_block = code_block(&style.code_block, colors);
        style.inline_code.background_color = Some(colors.inline_code_fill);

        style.link = TextStyleRefinement {
            color: Some(colors.link),
            underline: Some(UnderlineStyle {
                color: Some(colors.link_underline),
                thickness: px(1.),
                ..Default::default()
            }),
            ..Default::default()
        };
        style
    }
}

fn code_block(themed: &StyleRefinement, colors: DocumentColors) -> StyleRefinement {
    let padding = |pixels: f32| Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(pixels))));
    let mut refinement = themed.clone();
    refinement.background = Some(colors.code_block_fill.into());
    refinement.border_color = Some(colors.code_block_border);
    refinement.border_style = Some(BorderStyle::Solid);
    refinement.corner_radii = CornersRefinement {
        top_left: Some(px(metrics::CODE_RADIUS).into()),
        top_right: Some(px(metrics::CODE_RADIUS).into()),
        bottom_right: Some(px(metrics::CODE_RADIUS).into()),
        bottom_left: Some(px(metrics::CODE_RADIUS).into()),
    };
    refinement.padding = EdgesRefinement {
        top: padding(metrics::CODE_PADDING_Y),
        bottom: padding(metrics::CODE_PADDING_Y),
        left: padding(metrics::CODE_PADDING_X),
        right: padding(metrics::CODE_PADDING_X),
    };
    refinement.text.line_height = Some(relative(metrics::CODE_LINE_HEIGHT));
    refinement.text.color = Some(colors.code_block_text);
    refinement
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Markdown, MarkdownElement, MarkdownFont};
    use gpui::{
        AppContext as _, FontWeight, TestAppContext, UpdateGlobal as _, VisualTestContext, size,
    };
    use pulldown_cmark::HeadingLevel;
    use std::sync::Arc;
    use theme::{DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME, GlobalTheme, ThemeRegistry};

    fn use_theme(name: &str, cx: &mut App) {
        let theme = ThemeRegistry::global(cx)
            .get(name)
            .expect("the base themes are registered");
        GlobalTheme::update_theme(cx, Arc::new((*theme).clone()));
    }

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ui_font_size = Some(settings::FontSize(16.));
                    settings.theme.ui_font_weight = Some(settings::FontWeightContent(500.));
                });
            });
        });
    }

    #[gpui::test]
    fn a_document_takes_its_colours_from_the_theme_in_both_appearances(cx: &mut TestAppContext) {
        init(cx);
        for name in [DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME] {
            cx.update(|cx| {
                use_theme(name, cx);
                let colors = cx.theme().colors().clone();
                let document = DocumentColors::resolve(cx);
                assert_eq!(document.link, brand_text_secondary(cx), "{name}");
                assert_eq!(document.link_underline, colors.border_focused, "{name}");
                assert_eq!(
                    document.inline_code_fill, colors.element_background,
                    "{name}"
                );
                assert_eq!(document.code_block_fill, colors.background, "{name}");
                assert_eq!(document.code_block_border, colors.border, "{name}");
                assert_eq!(document.rule, colors.border, "{name}");
                assert_ne!(document.link, document.link_underline, "{name}");
            });
        }
    }

    #[gpui::test]
    fn the_document_style_sets_the_rule_link_and_code_block_of_the_design(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        for name in [DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME] {
            cx.update(|window, cx| {
                use_theme(name, cx);
                let colors = DocumentColors::resolve(cx);
                let style = MarkdownStyle::document(window, cx);

                assert_eq!(style.base_text_style.color, cx.theme().colors().text);
                assert!(style.heading_two_rule, "{name}");
                assert_eq!(style.rule_color, colors.rule, "{name}");

                assert_eq!(style.link.color, Some(colors.link), "{name}");
                let underline = style.link.underline.as_ref().expect("links are underlined");
                assert_eq!(underline.color, Some(colors.link_underline), "{name}");
                assert_eq!(underline.thickness, px(1.), "{name}");

                assert_eq!(
                    style.inline_code.background_color,
                    Some(colors.inline_code_fill),
                    "{name}"
                );
                assert_eq!(
                    style.code_block.border_color,
                    Some(colors.code_block_border),
                    "{name}"
                );
                assert_eq!(
                    style.code_block.text.color,
                    Some(colors.code_block_text),
                    "{name}"
                );
                assert_eq!(
                    style.code_block.text.font_size,
                    Some(rems_from_px(metrics::CODE_SIZE).into()),
                    "{name}"
                );
            });
        }
    }

    fn change_theme_settings(
        change: impl FnOnce(&mut settings::ThemeSettingsContent),
        cx: &mut App,
    ) {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| change(&mut settings.theme));
        });
    }

    /// The height each line of `source` is laid out at. Every line height is a
    /// ratio, so these stand for the sizes of the text.
    fn line_heights(
        source: &str,
        style: fn(&Window, &App) -> MarkdownStyle,
        cx: &mut VisualTestContext,
    ) -> Vec<Pixels> {
        let markdown = cx.new(|cx| Markdown::new(source.to_string().into(), None, None, cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            theme_settings::setup_ui_font(window, cx);
        });
        let (rendered, _) = cx.draw(
            Default::default(),
            size(px(600.), px(2000.)),
            |window, cx| MarkdownElement::new(markdown, style(window, cx)),
        );
        let lines = rendered.text.lines.iter();
        lines.map(|line| line.layout.line_height()).collect()
    }

    const EVERY_SIZE: &str =
        "# a\n\n## b\n\n### c\n\n#### d\n\n##### e\n\n###### f\n\ntext\n\n- item";

    #[track_caller]
    fn assert_drawn_at(
        scale: f32,
        style: fn(&Window, &App) -> MarkdownStyle,
        cx: &mut VisualTestContext,
    ) {
        let mut sizes = metrics::HEADING_SIZES.to_vec();
        sizes.push(metrics::BODY_SIZE);
        let heights = line_heights(EVERY_SIZE, style, cx);
        // The list item comes last, whether or not its bullet is a line of text too.
        let (item, lines) = heights.split_last().expect("the text is drawn");
        let drawn = lines
            .iter()
            .zip(&sizes)
            .chain([(item, &metrics::BODY_SIZE)]);
        assert!(lines.len() >= sizes.len(), "{heights:?}");
        for (height, size) in drawn {
            let wanted = px(size * scale * metrics::BODY_LINE_HEIGHT);
            assert!(
                (*height - wanted).abs() <= px(1.),
                "{heights:?}: {size} at {scale}x"
            );
        }
    }

    fn themed(window: &Window, cx: &App) -> MarkdownStyle {
        MarkdownStyle::themed(MarkdownFont::Editor, window, cx)
    }

    #[gpui::test]
    fn the_sizes_are_those_of_the_settings_window(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| {
            let setting_title = ui::TextSize::Default.rems(cx);
            assert_eq!(rems_from_px(metrics::BODY_SIZE), setting_title);
        });
        let page_title = ui::design_metrics::settings::PAGE_TITLE_SIZE;
        assert_eq!(metrics::HEADING_SIZES[0], page_title);
    }

    #[gpui::test]
    fn the_page_is_drawn_at_the_sizes_of_the_style(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        assert_drawn_at(1., MarkdownStyle::document, cx);
        assert_drawn_at(1., themed, cx);
    }

    #[gpui::test]
    fn a_text_size_of_ones_own_is_the_one_drawn(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        let larger = |window: &Window, cx: &App| themed(window, cx).with_text_size(px(20.));
        let heights = line_heights("text", larger, cx);
        assert_eq!(heights, [px(20. * metrics::BODY_LINE_HEIGHT)]);
    }

    #[gpui::test]
    fn a_table_is_drawn_at_the_size_of_the_body(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        cx.update(|_, cx| {
            change_theme_settings(
                |theme| theme.ui_font_size = Some(settings::FontSize(32.)),
                cx,
            )
        });
        let wanted = px(2. * metrics::BODY_SIZE * metrics::BODY_LINE_HEIGHT);
        let heights = line_heights("| a |\n| - |\n| b |", MarkdownStyle::document, cx);
        assert!(heights.len() >= 2, "{heights:?}");
        for height in &heights {
            assert!((*height - wanted).abs() <= px(1.), "{heights:?}");
        }
    }

    #[gpui::test]
    fn the_ui_font_size_sets_the_size_and_the_buffer_font_size_does_not(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        cx.update(|_, cx| {
            change_theme_settings(
                |theme| theme.buffer_font_size = Some(settings::FontSize(26.)),
                cx,
            )
        });
        assert_drawn_at(1., MarkdownStyle::document, cx);

        cx.update(|_, cx| {
            change_theme_settings(
                |theme| theme.ui_font_size = Some(settings::FontSize(32.)),
                cx,
            )
        });
        assert_drawn_at(2., MarkdownStyle::document, cx);
        assert_drawn_at(2., themed, cx);
    }

    #[gpui::test]
    fn zooming_scales_a_document_and_not_the_rest_of_the_ui(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let set_size = ThemeSettings::get_global(cx).buffer_font_size_settings();
            // One point a press: as many as it has now doubles it.
            for _ in 0..set_size.as_f32() as usize {
                theme_settings::increase_buffer_font_size(cx);
            }
            assert_eq!(
                MarkdownStyle::document_line_height(window, cx),
                rems_from_px(metrics::BODY_SIZE * 2.).to_pixels(window.rem_size())
                    * metrics::BODY_LINE_HEIGHT,
                "a scroll by one line follows"
            );
        });
        assert_drawn_at(2., MarkdownStyle::document, cx);
        assert_drawn_at(1., themed, cx);
    }

    #[gpui::test]
    fn text_has_the_weight_of_the_ui_font_and_headings_are_semibold(cx: &mut TestAppContext) {
        init(cx);
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let ui_font = ThemeSettings::get_global(cx).ui_font.clone();
            let style = MarkdownStyle::document(window, cx);
            assert_eq!(style.base_text_style.font_family, ui_font.family);
            assert_eq!(style.base_text_style.font_weight, FontWeight(500.));

            let markdown = cx.new(|cx| Markdown::new("".into(), None, None, cx));
            let element = MarkdownElement::new(markdown, style);
            for level in [HeadingLevel::H1, HeadingLevel::H6] {
                assert_eq!(
                    element.heading_text_style(level).font_weight,
                    Some(FontWeight::SEMIBOLD)
                );
            }
        });
    }

    #[gpui::test]
    fn only_the_document_style_draws_the_rule_under_a_second_level_heading(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            assert!(!themed(window, cx).heading_two_rule);
        });
    }
}
