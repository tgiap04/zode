//! Terminal-only colour schemes: the app theme with its terminal colours
//! replaced by the scheme picked in `terminal.color_scheme`. Nothing here is a
//! UI theme, so the rest of the app keeps the theme's colours.

use std::{cell::RefCell, sync::Arc};

use collections::HashMap;
use gpui::{App, Global, Hsla, Rgba};
use settings::{Settings as _, SettingsStore, TerminalColorScheme, TerminalColorSchemeSelection};
use theme::{ActiveTheme as _, Theme};

use crate::terminal_settings::TerminalSettings;

/// How far a dim colour is mixed into the terminal background, which is how the
/// bundled themes make their own dim colours.
const DIM_MIX: f32 = 0.4;

/// A scheme read from another terminal's files.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedScheme {
    pub name: String,
    pub colors: TerminalColorScheme,
}

/// Reads `#rrggbb`, `rrggbb` or `#rgb`.
pub fn parse_hex_color(value: &str) -> Option<Rgba> {
    let value = value.trim();
    let (digits, hashed) = match value.strip_prefix('#') {
        Some(digits) => (digits, true),
        None => (value, false),
    };
    // `from_str_radix` alone would accept a sign.
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let number = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(gpui::rgb(number)),
        3 if hashed => {
            let widen = |shift: u32| ((number >> shift) & 0xf) * 0x11;
            Some(gpui::rgb(widen(8) << 16 | widen(4) << 8 | widen(0)))
        }
        _ => None,
    }
}

/// A copy of `theme` whose terminal colours are the scheme's where it has them.
pub fn apply_scheme(theme: &Theme, scheme: &TerminalColorScheme) -> Theme {
    let color = |value: &Option<String>| value.as_deref().and_then(parse_hex_color).map(Hsla::from);
    let mut theme = theme.clone();
    let colors = &mut theme.styles.colors;
    if let Some(background) = color(&scheme.background) {
        colors.terminal_background = background;
        colors.terminal_ansi_background = background;
    }
    let background = colors.terminal_background;
    if let Some(foreground) = color(&scheme.foreground) {
        colors.terminal_foreground = foreground;
        // The theme's bright foreground is picked for the theme's background
        // and may not show on the scheme's.
        colors.terminal_bright_foreground = foreground;
        colors.terminal_dim_foreground = dimmed(foreground, background);
    }
    for (value, normal, dim) in [
        (
            &scheme.black,
            &mut colors.terminal_ansi_black,
            &mut colors.terminal_ansi_dim_black,
        ),
        (
            &scheme.red,
            &mut colors.terminal_ansi_red,
            &mut colors.terminal_ansi_dim_red,
        ),
        (
            &scheme.green,
            &mut colors.terminal_ansi_green,
            &mut colors.terminal_ansi_dim_green,
        ),
        (
            &scheme.yellow,
            &mut colors.terminal_ansi_yellow,
            &mut colors.terminal_ansi_dim_yellow,
        ),
        (
            &scheme.blue,
            &mut colors.terminal_ansi_blue,
            &mut colors.terminal_ansi_dim_blue,
        ),
        (
            &scheme.magenta,
            &mut colors.terminal_ansi_magenta,
            &mut colors.terminal_ansi_dim_magenta,
        ),
        (
            &scheme.cyan,
            &mut colors.terminal_ansi_cyan,
            &mut colors.terminal_ansi_dim_cyan,
        ),
        (
            &scheme.white,
            &mut colors.terminal_ansi_white,
            &mut colors.terminal_ansi_dim_white,
        ),
    ] {
        if let Some(color) = color(value) {
            *normal = color;
            *dim = dimmed(color, background);
        }
    }
    for (value, bright) in [
        (&scheme.bright_black, &mut colors.terminal_ansi_bright_black),
        (&scheme.bright_red, &mut colors.terminal_ansi_bright_red),
        (&scheme.bright_green, &mut colors.terminal_ansi_bright_green),
        (
            &scheme.bright_yellow,
            &mut colors.terminal_ansi_bright_yellow,
        ),
        (&scheme.bright_blue, &mut colors.terminal_ansi_bright_blue),
        (
            &scheme.bright_magenta,
            &mut colors.terminal_ansi_bright_magenta,
        ),
        (&scheme.bright_cyan, &mut colors.terminal_ansi_bright_cyan),
        (&scheme.bright_white, &mut colors.terminal_ansi_bright_white),
    ] {
        if let Some(color) = color(value) {
            *bright = color;
        }
    }
    if let Some(local) = theme.styles.player.0.first_mut() {
        if let Some(cursor) = color(&scheme.cursor) {
            local.cursor = cursor;
        }
        if let Some(selection) = color(&scheme.selection_background) {
            // It is painted under the text, and terminals write it opaque.
            local.selection = selection.opacity(local.selection.a);
        }
    }
    theme
}

fn dimmed(color: Hsla, background: Hsla) -> Hsla {
    let color = Rgba::from(color);
    let background = Rgba::from(background);
    let mix = |from: f32, to: f32| from + (to - from) * DIM_MIX;
    Rgba {
        r: mix(color.r, background.r),
        g: mix(color.g, background.g),
        b: mix(color.b, background.b),
        a: color.a,
    }
    .into()
}

#[derive(Default)]
struct TerminalThemeCache(RefCell<Option<CachedTheme>>);

impl Global for TerminalThemeCache {}

struct CachedTheme {
    base: Arc<Theme>,
    scheme: TerminalColorScheme,
    themed: Arc<Theme>,
}

/// The name of the scheme picked for the app theme's appearance, whether or not
/// there is a scheme of that name.
pub fn selected_scheme_name(cx: &App) -> Option<&String> {
    let selection = &TerminalSettings::get_global(cx).color_scheme;
    if cx.theme().appearance.is_light() {
        selection.light.as_ref()
    } else {
        selection.dark.as_ref()
    }
}

/// The theme terminals are drawn with: the app theme, or a copy of it carrying
/// the colour scheme picked for its appearance.
pub fn terminal_theme(cx: &App) -> Arc<Theme> {
    let base = cx.theme();
    let schemes = &TerminalSettings::get_global(cx).color_schemes;
    let Some((name, scheme)) =
        selected_scheme_name(cx).and_then(|name| schemes.get_key_value(name))
    else {
        return base.clone();
    };
    let Some(cache) = cx.try_global::<TerminalThemeCache>() else {
        return Arc::new(apply_scheme(base, scheme));
    };
    let mut cached = cache.0.borrow_mut();
    if let Some(cached) = cached.as_ref()
        && Arc::ptr_eq(&cached.base, base)
        && cached.scheme == *scheme
    {
        return cached.themed.clone();
    }
    // Once for each value the scheme takes, not on every theme change.
    if cached
        .as_ref()
        .is_none_or(|cached| cached.scheme != *scheme)
    {
        warn_about_unreadable_colors(name, scheme);
    }
    let themed = Arc::new(apply_scheme(base, scheme));
    *cached = Some(CachedTheme {
        base: base.clone(),
        scheme: scheme.clone(),
        themed: themed.clone(),
    });
    themed
}

fn warn_about_unreadable_colors(name: &str, scheme: &TerminalColorScheme) {
    let values = [
        &scheme.background,
        &scheme.foreground,
        &scheme.cursor,
        &scheme.selection_background,
        &scheme.selection_foreground,
        &scheme.black,
        &scheme.red,
        &scheme.green,
        &scheme.yellow,
        &scheme.blue,
        &scheme.magenta,
        &scheme.cyan,
        &scheme.white,
        &scheme.bright_black,
        &scheme.bright_red,
        &scheme.bright_green,
        &scheme.bright_yellow,
        &scheme.bright_blue,
        &scheme.bright_magenta,
        &scheme.bright_cyan,
        &scheme.bright_white,
    ];
    for value in values.into_iter().flatten() {
        if parse_hex_color(value).is_none() {
            log::warn!(
                "terminal colour scheme `{name}`: `{value}` is not a colour, keeping the theme's"
            );
        }
    }
}

type SchemeSettings = (
    TerminalColorSchemeSelection,
    HashMap<String, TerminalColorScheme>,
);

/// Selected names that no scheme has, for which the theme's colours are drawn.
fn missing_schemes((selection, schemes): &SchemeSettings) -> Vec<&str> {
    let mut missing: Vec<&str> = [&selection.dark, &selection.light]
        .into_iter()
        .flatten()
        .filter(|name| !schemes.contains_key(*name))
        .map(String::as_str)
        .collect();
    missing.dedup();
    missing
}

/// Keeps the scheme's copy of the theme between draws, and redraws the windows
/// when the scheme settings change.
pub fn init_color_schemes(cx: &mut App) {
    cx.set_global(TerminalThemeCache::default());
    let mut drawn: Option<SchemeSettings> = None;
    let mut settings_changed = move |cx: &mut App| {
        let settings = TerminalSettings::get_global(cx);
        let current = (
            settings.color_scheme.clone(),
            settings.color_schemes.clone(),
        );
        if drawn.as_ref() != Some(&current) {
            for name in missing_schemes(&current) {
                log::warn!(
                    "there is no terminal colour scheme `{name}`, using the theme's colours"
                );
            }
            drawn = Some(current);
            cx.refresh_windows();
        }
    };
    // The settings are usually read before this runs.
    settings_changed(cx);
    cx.observe_global::<SettingsStore>(settings_changed)
        .detach();
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, sync::Arc};

    use alacritty_terminal::vte::ansi::Rgb;
    use futures::channel::mpsc::unbounded;
    use gpui::{
        AppContext as _, BorrowAppContext as _, Context, Hsla, IntoElement, Render, TestAppContext,
        Window,
    };
    use settings::SettingsStore;
    use util::paths::PathStyle;

    use super::*;
    use crate::{
        RemoteBackedOptions, RemoteTerminalCommand, TerminalBuilder, mappings::colors::to_alac_rgb,
    };

    fn rgb(hex: u32) -> Rgba {
        gpui::rgb(hex)
    }

    fn hsla(hex: u32) -> Hsla {
        gpui::rgb(hex).into()
    }

    #[test]
    fn hex_colours_are_read_with_or_without_a_hash() {
        assert_eq!(parse_hex_color("#1a2B3c"), Some(rgb(0x1a2b3c)));
        assert_eq!(parse_hex_color("1a2b3c"), Some(rgb(0x1a2b3c)));
        assert_eq!(parse_hex_color("#f0a"), Some(rgb(0xff00aa)));
        assert_eq!(parse_hex_color(" #000000 "), Some(rgb(0x000000)));
        for refused in [
            "", "#", "f0a", "#12345", "#1234567", "#gggggg", "+1+2+3", "#+1+2+3", "éé", "#é1",
            "red",
        ] {
            assert_eq!(parse_hex_color(refused), None, "{refused:?}");
        }
    }

    fn theme(cx: &mut TestAppContext) -> Arc<Theme> {
        init_test(cx);
        cx.update(|cx| cx.theme().clone())
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    #[gpui::test]
    fn a_scheme_replaces_the_colours_it_has_and_no_others(cx: &mut TestAppContext) {
        let theme = theme(cx);
        let scheme = TerminalColorScheme {
            red: Some("#ff0000".to_string()),
            cursor: Some("#00ff00".to_string()),
            blue: Some("not a colour".to_string()),
            ..Default::default()
        };
        let patched = apply_scheme(&theme, &scheme);

        let mut expected = (*theme).clone();
        expected.styles.colors.terminal_ansi_red = hsla(0xff0000);
        expected.styles.colors.terminal_ansi_dim_red = patched.styles.colors.terminal_ansi_dim_red;
        if let Some(local) = expected.styles.player.0.first_mut() {
            local.cursor = hsla(0x00ff00);
        }
        assert!(patched == expected, "only red and the cursor may change");
        assert_ne!(
            patched.styles.colors.terminal_ansi_dim_red,
            theme.styles.colors.terminal_ansi_dim_red
        );
    }

    #[test]
    fn a_selected_name_with_no_scheme_is_reported_once() {
        let schemes: HashMap<String, TerminalColorScheme> =
            [("Here".to_string(), TerminalColorScheme::default())]
                .into_iter()
                .collect();
        let selection = |dark: &str, light: &str| TerminalColorSchemeSelection {
            dark: Some(dark.to_string()),
            light: Some(light.to_string()),
        };
        assert_eq!(
            missing_schemes(&(selection("Gone", "Gone"), schemes.clone())),
            ["Gone"]
        );
        assert_eq!(
            missing_schemes(&(selection("Here", "Also gone"), schemes.clone())),
            ["Also gone"]
        );
        assert!(missing_schemes(&(Default::default(), schemes)).is_empty());
    }

    #[gpui::test]
    fn the_ground_colours_and_the_selection_are_replaced(cx: &mut TestAppContext) {
        let mut theme = (*theme(cx)).clone();
        if let Some(local) = theme.styles.player.0.first_mut() {
            local.selection = hsla(0x8ab4f8).opacity(0.25);
        }
        let patched = apply_scheme(
            &theme,
            &TerminalColorScheme {
                background: Some("#111113".to_string()),
                foreground: Some("#e8a0a0".to_string()),
                selection_background: Some("#283457".to_string()),
                red: Some("#e8a0a0".to_string()),
                bright_white: Some("#ffffff".to_string()),
                ..Default::default()
            },
        );
        let colors = patched.colors();
        assert_eq!(colors.terminal_background, hsla(0x111113));
        assert_eq!(colors.terminal_ansi_background, hsla(0x111113));
        assert_eq!(colors.terminal_foreground, hsla(0xe8a0a0));
        assert_eq!(colors.terminal_bright_foreground, hsla(0xe8a0a0));
        assert_eq!(colors.terminal_ansi_bright_white, hsla(0xffffff));
        // The selection is painted under the text, so it stays as see-through as
        // the theme's or the text on it could disappear.
        assert_eq!(
            patched.players().local().selection,
            hsla(0x283457).opacity(0.25)
        );
        assert_eq!(
            patched.players().local().cursor,
            theme.players().local().cursor
        );
        // The bundled theme's own dim red is its red mixed 40% into its
        // background.
        let dim_red = Rgba::from(colors.terminal_ansi_dim_red);
        for (channel, expected) in [(dim_red.r, 0x92), (dim_red.g, 0x67), (dim_red.b, 0x68)] {
            assert!(
                (channel * 255. - expected as f32).abs() <= 1.,
                "{dim_red:?}"
            );
        }
        assert_eq!(colors.terminal_dim_foreground, colors.terminal_ansi_dim_red);
        assert_eq!(colors.editor_background, theme.colors().editor_background);
    }

    fn set_terminal_settings(selection: Option<&str>, red: &str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |content| {
                    let terminal = content.terminal.get_or_insert_default();
                    terminal.color_schemes.get_or_insert_default().insert(
                        "Test".to_string(),
                        TerminalColorScheme {
                            red: Some(red.to_string()),
                            ..Default::default()
                        },
                    );
                    let slots = terminal.color_scheme.get_or_insert_default();
                    slots.dark = selection.map(str::to_string);
                    slots.light = selection.map(str::to_string);
                });
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_theme_itself_is_drawn_with_until_a_scheme_is_selected(cx: &mut TestAppContext) {
        let theme = theme(cx);
        cx.update(init_color_schemes);
        cx.update(|cx| assert!(Arc::ptr_eq(&terminal_theme(cx), &theme)));

        set_terminal_settings(None, "#ff0000", cx);
        cx.update(|cx| assert!(Arc::ptr_eq(&terminal_theme(cx), cx.theme())));

        set_terminal_settings(Some("No such scheme"), "#ff0000", cx);
        cx.update(|cx| assert!(Arc::ptr_eq(&terminal_theme(cx), cx.theme())));
    }

    #[gpui::test]
    fn the_cached_theme_follows_the_settings_and_the_app_theme(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(init_color_schemes);

        set_terminal_settings(Some("Test"), "#ff0000", cx);
        cx.update(|cx| {
            let first = terminal_theme(cx);
            assert_eq!(first.colors().terminal_ansi_red, hsla(0xff0000));
            assert!(
                Arc::ptr_eq(&first, &terminal_theme(cx)),
                "kept between draws"
            );
        });

        set_terminal_settings(Some("Test"), "#00ff00", cx);
        cx.update(|cx| {
            assert_eq!(
                terminal_theme(cx).colors().terminal_ansi_red,
                hsla(0x00ff00)
            );
        });

        cx.update(|cx| {
            let mut other = (**cx.theme()).clone();
            other.styles.colors.terminal_ansi_blue = hsla(0x123456);
            theme::GlobalTheme::update_theme(cx, Arc::new(other));
            assert_eq!(
                terminal_theme(cx).colors().terminal_ansi_blue,
                hsla(0x123456)
            );
        });
    }

    struct DrawnRed {
        seen: Rc<Cell<Option<Hsla>>>,
    }

    impl Render for DrawnRed {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.seen
                .set(Some(terminal_theme(cx).colors().terminal_ansi_red));
            gpui::Empty
        }
    }

    #[gpui::test]
    fn an_open_window_is_drawn_again_when_the_scheme_changes(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(init_color_schemes);
        set_terminal_settings(Some("Test"), "#ff0000", cx);
        let seen = Rc::new(Cell::new(None));
        cx.add_window({
            let seen = seen.clone();
            |_, _| DrawnRed { seen }
        });
        cx.run_until_parked();
        assert_eq!(seen.get(), Some(hsla(0xff0000)));

        set_terminal_settings(Some("Test"), "#00ff00", cx);
        assert_eq!(seen.get(), Some(hsla(0x00ff00)));
    }

    #[gpui::test]
    fn a_program_asking_for_a_colour_is_told_the_scheme_one(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(init_color_schemes);
        set_terminal_settings(Some("Test"), "#123456", cx);
        let (commands, mut sent) = unbounded();
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                Default::default(),
                crate::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .expect("a remote-backed terminal")
            .subscribe(cx)
        });
        terminal.update(cx, |terminal, cx| {
            terminal.process_event(
                alacritty_terminal::event::Event::ColorRequest(
                    1,
                    Arc::new(|Rgb { r, g, b }| format!("{r},{g},{b}")),
                ),
                cx,
            );
        });
        let answer = std::iter::from_fn(|| sent.try_recv().ok())
            .find_map(|command| match command {
                RemoteTerminalCommand::Input(bytes) => Some(bytes),
                _ => None,
            })
            .expect("an answer to the colour request");
        let expected = to_alac_rgb(hsla(0x123456));
        assert_eq!(
            String::from_utf8_lossy(&answer),
            format!("{},{},{}", expected.r, expected.g, expected.b)
        );
    }
}
